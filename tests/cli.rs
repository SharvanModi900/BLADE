//! Milestone 1 integration: the command line exactly as a script, an editor or a CI job meets it.
//!
//! `tests/compile.rs` proves the front end answers correctly. This proves the *process* answers
//! correctly, which is a different surface with different promises:
//!
//! * the exit code alone says accepted / rejected / could-not-run, so `uar` is usable as a gate;
//! * in text mode stdout holds only the answer and stderr holds the diagnostics, so
//!   `uar dump app.uar > app.ir` cannot be polluted by a warning;
//! * in `--json` mode stdout holds **exactly one** document for every invocation, including for a
//!   command line that is itself wrong — a second document would turn stdout into a stream that no
//!   consumer can parse;
//! * option order changes nothing, and a dump is the same bytes in every process;
//! * for `run`, exit 1 and exit 2 are different claims — a command line the declaration shows to be wrong
//!   exits 2, and a call the engine refused while running exits 1.
//!
//! These are asserted against the real binary through `CARGO_BIN_EXE_uar`, not against `run()`
//! in-process: argument parsing, stream separation and exit codes only exist once a process is
//! involved.

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use uar::definition::ir::app_path;
use uar::execution::{Host, Runtime};
use uar::identity::fingerprint;
use uar::memory::{LOCK_FILE, Store, StoreHeader};
use uar::value::Value as Literal;

struct Run {
    code: i32,
    out: String,
    err: String,
}

impl Run {
    fn of(args: &[&str]) -> Run {
        let run = Command::new(env!("CARGO_BIN_EXE_uar"))
            .args(args)
            .output()
            .expect("cargo builds the `uar` binary before this test runs");
        Run {
            // A panic would surface as an abnormal status rather than a code, so asking for one is
            // itself the assertion that the CLI never dies on its own arguments.
            code: run.status.code().expect("the process exits with a code"),
            out: String::from_utf8_lossy(&run.stdout).into_owned(),
            err: String::from_utf8_lossy(&run.stderr).into_owned(),
        }
    }

    fn out_lines(&self) -> Vec<String> {
        self.out.lines().map(str::to_string).collect()
    }

    fn err_lines(&self) -> Vec<String> {
        self.err.lines().map(str::to_string).collect()
    }

    /// The one-document contract. `from_str` rejects trailing characters, so a stream of two
    /// documents, or a text verdict printed before the JSON, fails here rather than in the field
    /// assertions that follow it.
    fn document(&self) -> Value {
        assert!(
            self.err.is_empty(),
            "--json folds diagnostics into the document, but stderr held {:?}",
            self.err
        );
        let trimmed = self.out.trim();
        assert!(
            trimmed.starts_with('{') && trimmed.ends_with('}'),
            "stdout must be a single JSON object, got {trimmed:?}"
        );
        serde_json::from_str(trimmed).unwrap_or_else(|error| {
            panic!(
                "stdout is not exactly one JSON document: {error}\n{}",
                self.out
            )
        })
    }
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn path(file: &Path) -> String {
    file.to_str()
        .expect("fixture paths are unicode")
        .to_string()
}

fn shop() -> String {
    path(&Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/shop.uar"))
}

/// The same shop, one version later: `product.stock` renamed and the step declared. Used by the migration
/// rows, which need two definitions of one application rather than two applications.
fn shop_v2() -> String {
    path(&Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/shop_v2.uar"))
}

/// A second application, so a test can show that nothing about the shop is baked into the runtime.
fn ledger() -> String {
    path(&Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/ledger.uar"))
}

/// The identity a store's header carries for an application called `name`, minted the way the compiler mints it.
///
/// `erase` compares a typed name against the header through this path, so a test that hardcoded the fingerprint
/// would pass even if the command started minting names some other way.
fn app_fingerprint(name: &str) -> uar::identity::SymbolId {
    fingerprint(&app_path(name))
}

/// Verdict codes, as documented in `USAGE`.
const ACCEPTED: i32 = 0;
const REJECTED: i32 = 1;
const CANNOT_RUN: i32 = 2;

fn codes_of(document: &Value) -> Vec<String> {
    document["diagnostics"]
        .as_array()
        .expect("diagnostics is an array")
        .iter()
        .map(|item| {
            item["code"]
                .as_str()
                .expect("every diagnostic carries a code")
                .to_string()
        })
        .collect()
}

// --------------------------------------------------------------------------- text mode

#[test]
fn an_accepted_definition_exits_zero_with_one_verdict_line() {
    let valid = path(&fixture("valid.uar"));
    let run = Run::of(&["compile", &valid]);
    assert_eq!(run.code, ACCEPTED, "stderr said {}", run.err);
    assert_eq!(
        run.out,
        "accepted: cli (1 unit(s), 0 relation(s), 0 operation(s), 0 warning(s))\n"
    );
    assert!(
        run.err.is_empty(),
        "a clean definition must not print anything to stderr"
    );
}

#[test]
fn a_rejected_definition_exits_one_and_reports_the_problems_on_stderr() {
    let rejected = path(&fixture("rejected.uar"));
    let run = Run::of(&["compile", &rejected]);
    assert_eq!(run.code, REJECTED);
    assert_eq!(run.out, "rejected: 2 error(s), 0 warning(s)\n");
    let lines = run.err_lines();
    // Two problems, two lines. A third line would mean the checker is describing one mistake twice,
    // which is how a root cause gets buried.
    assert_eq!(lines.len(), 2, "diagnostics were {:?}", run.err);
    assert!(
        lines.iter().all(|line| line.starts_with("error[UAR")),
        "unexpected shape: {lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|line| line.contains("UAR200") && line.contains("phantom"))
    );
    assert!(
        lines
            .iter()
            .any(|line| line.contains("UAR201") && line.contains("ghost"))
    );
}

#[test]
fn a_document_that_cannot_be_lowered_still_answers_with_a_verdict() {
    let broken = path(&fixture("broken.uar"));
    let run = Run::of(&["compile", &broken]);
    assert_eq!(run.code, REJECTED);
    // No IR exists, so there is nothing to count; the verdict line still has to arrive, because a
    // script gating on the exit code needs the reason next to it.
    assert_eq!(run.out, "rejected: 1 error(s), 0 warning(s)\n");
    assert!(run.err.contains("error[UAR100]"), "got {:?}", run.err);
}

#[test]
fn a_warning_is_shown_without_changing_the_exit_code() {
    let shop = shop();
    let run = Run::of(&["compile", &shop]);
    assert_eq!(run.code, ACCEPTED, "a warning must not block activation");
    // One advisory survives the milestone-8 definition: `UAR401`, because the shop's wish-rank rule warns.
    // The four `UAR508`s this line used to carry are gone now that every writing operation states a body.
    assert_eq!(
        run.out,
        "accepted: shop (4 unit(s), 4 relation(s), 7 operation(s), 1 warning(s))\n"
    );
    assert!(run.err.starts_with("warning[UAR4"), "got {:?}", run.err);
}

#[test]
fn diagnostics_never_reach_stdout_in_text_mode() {
    let valid = path(&fixture("valid.uar"));
    let rejected = path(&fixture("rejected.uar"));
    let broken = path(&fixture("broken.uar"));
    for file in [&valid, &rejected, &broken] {
        for command in ["compile", "dump", "info"] {
            let run = Run::of(&[command, file]);
            assert!(
                !run.out.contains("error[") && !run.out.contains("warning["),
                "`{command}` leaked a diagnostic to stdout for {file}: {:?}",
                run.out
            );
        }
    }
}

#[test]
fn info_reports_the_app_then_the_counts_then_the_verdict() {
    let valid = path(&fixture("valid.uar"));
    let run = Run::of(&["info", &valid]);
    assert_eq!(run.code, ACCEPTED, "stderr said {}", run.err);
    let lines = run.out_lines();
    assert_eq!(lines.len(), 3, "got {:?}", run.out);
    assert_eq!(lines[0], "cli 0.1.0");
    assert!(lines[1].contains("unit"), "counts line was {:?}", lines[1]);
    assert_eq!(lines[2], "accepted: true");
}

// --------------------------------------------------------------------------- json mode

#[test]
fn json_mode_emits_exactly_one_document_for_every_invocation() {
    let valid = path(&fixture("valid.uar"));
    let rejected = path(&fixture("rejected.uar"));
    let broken = path(&fixture("broken.uar"));
    let shop = shop();
    let cases: Vec<Vec<&str>> = vec![
        vec!["compile", "--json", &valid],
        vec!["compile", "--json", &rejected],
        vec!["compile", "--json", &broken],
        vec!["compile", "--json", &shop],
        vec!["dump", "--json", &valid],
        vec!["dump", "--json", &rejected],
        vec!["dump", "--json", &broken],
        vec!["image", "--json", &valid],
        vec!["image", "--json", &rejected],
        vec!["image", "--json", &broken],
        vec!["image", "--json", &shop],
        vec!["info", "--json", &valid],
        vec!["info", "--json", &rejected],
        vec!["status", "--json"],
        vec!["help", "--json"],
        vec!["-h", "--json"],
        vec!["-V", "--json"],
        vec!["--version", "--json"],
        // Failures of the command line itself, which are the ones a tool would otherwise trip on.
        vec!["--json"],
        vec!["--json", "--json"],
        vec!["--nope", "--json"],
        vec!["bogus", "--json"],
        vec!["compile", "--json"],
        vec!["compile", "--json", &valid, &valid],
        vec!["compile", "--json", "absent.uar"],
        // `run` is the command with the most document shapes - executed, refused, not activated, and two
        // kinds of blame - so it is the one a consumer is most likely to meet mid-stream.
        vec!["run", "--json", &shop, "list_products", "--as", "shopper"],
        vec!["run", "--json", &shop, "list_products"],
        vec![
            "run",
            "--json",
            &shop,
            "price_product",
            "sku=MUG-1",
            "price=9.99",
            "--as",
            "clerk",
        ],
        vec![
            "run",
            "--json",
            &shop,
            "price_product",
            "sku=MUG-1",
            "price=9.999",
            "--as",
            "clerk",
        ],
        vec!["run", "--json", &shop, "no_such_operation"],
        vec!["run", "--json", &shop],
        vec!["run", "--json", &shop, "list_products", "--engine", "wasm"],
        vec!["run", "--json", &shop, "list_products", "--max-steps", "3"],
        vec!["run", "--json", &shop, "list_products", "--max-impact", "1"],
        vec!["run", "--json", &rejected, "list_products"],
        vec!["run", "--json", &broken, "list_products"],
    ];
    for args in cases {
        let run = Run::of(&args);
        let document = run.document();
        assert!(document.is_object(), "{args:?} produced {document}");
        // The two shapes a consumer can meet: a verdict about a definition, or a failure. A
        // document that blames the command line must never look like an accepted definition.
        if document.get("error").is_some() {
            assert_eq!(document["accepted"], Value::Bool(false), "{args:?}");
            assert!(
                document["error"]
                    .as_str()
                    .is_some_and(|text| !text.is_empty())
            );
        }
    }
}

#[test]
fn the_compile_document_answers_the_question_the_command_asks() {
    let valid = path(&fixture("valid.uar"));
    let run = Run::of(&["compile", "--json", &valid]);
    let document = run.document();
    let mut keys: Vec<&str> = document
        .as_object()
        .expect("object")
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "accepted",
            "app",
            "command",
            "diagnostics",
            "file",
            "operations",
            "relations",
            "units",
            "version"
        ]
    );
    assert_eq!(document["command"], "compile");
    assert_eq!(document["accepted"], Value::Bool(true));
    assert_eq!(document["app"], "cli");
    assert_eq!(document["version"], "0.1.0");
    assert_eq!(document["units"], Value::from(1));
    assert_eq!(document["relations"], Value::from(0));
    assert_eq!(document["operations"], Value::from(0));
    assert_eq!(document["diagnostics"], Value::Array(Vec::new()));
    assert!(
        path_suffix(&document["file"], "valid.uar"),
        "file was {}",
        document["file"]
    );
}

#[test]
fn a_rejected_document_names_the_rule_the_location_and_the_message() {
    let rejected = path(&fixture("rejected.uar"));
    let run = Run::of(&["compile", "--json", &rejected]);
    let document = run.document();
    assert_eq!(document["accepted"], Value::Bool(false));
    assert_eq!(codes_of(&document), vec!["UAR200", "UAR201"]);
    for item in document["diagnostics"].as_array().expect("array") {
        let mut keys: Vec<&str> = item
            .as_object()
            .expect("object")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort();
        assert_eq!(keys, ["code", "hint", "location", "message", "severity"]);
        assert_eq!(item["severity"], "error");
        assert!(!item["message"].as_str().expect("message").is_empty());
        // A location an author can navigate to is what makes a code actionable.
        assert!(
            item["location"]
                .as_str()
                .expect("location")
                .starts_with("units.thing.properties.")
        );
    }
}

#[test]
fn the_dump_document_holds_the_same_bytes_the_dump_command_prints() {
    let shop = shop();
    let text = Run::of(&["dump", &shop]);
    let json = Run::of(&["dump", "--json", &shop]);
    assert_eq!(text.code, ACCEPTED, "stderr said {}", text.err);
    let document = json.document();
    assert_eq!(document["dump"], Value::String(text.out.clone()));
    assert!(
        document["dump"]
            .as_str()
            .expect("dump")
            .starts_with(&format!("{} application app.shop", uar::IR_FORMAT))
    );
}

#[test]
fn a_rejected_dump_is_marked_and_still_shows_the_ir() {
    let rejected = path(&fixture("rejected.uar"));
    let text = Run::of(&["dump", &rejected]);
    assert_eq!(text.code, REJECTED);
    let mut lines = text.out_lines();
    assert_eq!(
        lines.remove(0),
        "# dump of a rejected definition (not activatable)"
    );
    // The marker is a line, not a replacement: an author sees what the compiler understood, and a
    // redirected file can never be mistaken for an activatable IR.
    let json = Run::of(&["dump", "--json", &rejected]);
    let document = json.document();
    assert_eq!(document["accepted"], Value::Bool(false));
    assert_eq!(document["dump"], Value::String(lines.join("\n") + "\n"));
}

#[test]
fn the_image_document_holds_the_same_bytes_the_image_command_prints() {
    let shop = shop();
    let text = Run::of(&["image", &shop]);
    let json = Run::of(&["image", "--json", &shop]);
    assert_eq!(text.code, ACCEPTED, "stderr said {}", text.err);
    assert!(json.err.is_empty(), "stderr said {}", json.err);
    let document = json.document();
    assert_eq!(document["dump"], Value::String(text.out.clone()));
    assert_eq!(document["format"], uar::compiler::image::IMAGE_FORMAT);
    assert_eq!(document["accepted"], Value::Bool(true));
    assert_eq!(document["entries"], Value::from(14));
    // One plan per operation, and the shop has seven since milestone 8A added `add_product`.
    assert_eq!(document["plans"], Value::from(7));
    assert_eq!(document["cycles"], Value::from(0));
    // The artifact prints the recompute sequence before the plans, because that order is the answer a
    // reviewer came for — and it prints it in the order the runtime will perform it, not the order the
    // declarations were written in.
    let dump = document["dump"].as_str().expect("dump");
    assert!(dump.starts_with(&format!(
        "{} application app.shop",
        uar::compiler::image::IMAGE_FORMAT
    )));
    assert!(dump.contains("# recomputation, in the order the runtime performs it"));
    assert!(dump.contains("# plans"));
    assert!(dump.contains("TX.RECOMPUTE     shop.prop.product.available"));
    assert!(dump.contains("CAP.CHECK        shop.cap.clerk"));
    // Text mode puts the artifact on stdout and the diagnostics on stderr, so a redirected image stays
    // parseable and a reviewer still sees every warning.
    let lines = text.out_lines();
    assert!(
        lines.iter().all(|line| !line.starts_with("warning[")),
        "{:?}",
        lines
    );
}

#[test]
fn an_image_of_a_rejected_definition_says_there_is_none_instead_of_printing_an_empty_one() {
    let rejected = path(&fixture("rejected.uar"));
    let text = Run::of(&["image", &rejected]);
    assert_eq!(text.code, REJECTED);
    assert_eq!(
        text.out, "# no execution image: the definition was not accepted\n",
        "an empty plan list would read as a compiled application that does nothing"
    );
    let json = Run::of(&["image", "--json", &rejected]);
    let document = json.document();
    assert_eq!(document["accepted"], Value::Bool(false));
    assert_eq!(document["image"], Value::Null);
    assert_eq!(codes_of(&document), vec!["UAR200", "UAR201"]);
}

#[test]
fn info_counts_declared_concepts_and_names_the_formats_it_emitted() {
    let valid = path(&fixture("valid.uar"));
    let run = Run::of(&["info", "--json", &valid]);
    let document = run.document();
    assert_eq!(document["command"], "info");
    assert_eq!(document["format"], uar::IR_FORMAT);
    // Scheme 1 is the content-addressed identity. If a rewrite ever changes how an id is derived,
    // this number changes with it and every stored reference is invalidated together.
    assert_eq!(document["identity_scheme"], Value::from(1));
    let declared = &document["declared"];
    assert_eq!(declared["units"], Value::from(1));
    assert_eq!(declared["properties"], Value::from(2));
    assert_eq!(declared["relations"], Value::from(0));
    assert_eq!(declared["symbols"], Value::from(4));
}

// --------------------------------------------------------------------------- contract details

#[test]
fn the_exit_code_alone_distinguishes_the_three_outcomes() {
    let valid = path(&fixture("valid.uar"));
    let rejected = path(&fixture("rejected.uar"));
    assert_eq!(Run::of(&["compile", &valid]).code, ACCEPTED);
    assert_eq!(Run::of(&["compile", &rejected]).code, REJECTED);
    assert_eq!(Run::of(&["compile", "absent.uar"]).code, CANNOT_RUN);
}

#[test]
fn a_command_line_that_cannot_run_says_so_and_writes_nothing_to_stdout() {
    let valid = path(&fixture("valid.uar"));
    let failures: Vec<(Vec<&str>, &str)> = vec![
        (vec!["--nope"], "unknown option '--nope'"),
        (vec!["bogus"], "unknown command 'bogus'"),
        (vec!["compile"], "needs a definition file"),
        (vec!["compile", &valid, &valid], "more than one input file"),
        (vec!["compile", "absent.uar"], "not found"),
    ];
    for (args, expected) in failures {
        let run = Run::of(&args);
        assert_eq!(run.code, CANNOT_RUN, "{args:?} said {:?}", run.err);
        assert!(
            run.out.is_empty(),
            "{args:?} wrote data to stdout: {:?}",
            run.out
        );
        assert!(run.err.starts_with("uar: "), "{args:?} said {:?}", run.err);
        assert!(run.err.contains(expected), "{args:?} said {:?}", run.err);
    }
}

#[test]
fn an_unknown_command_beats_a_missing_file_because_they_are_different_mistakes() {
    // Reporting `absent.uar: not found` first would tell the author about their file and hide the
    // fact that the command itself was never valid.
    let run = Run::of(&["buld", "absent.uar"]);
    assert_eq!(run.code, CANNOT_RUN);
    assert!(
        run.err.contains("unknown command 'buld'"),
        "got {:?}",
        run.err
    );
}

#[test]
fn a_bare_invocation_is_a_failure_and_its_usage_goes_to_stderr() {
    let run = Run::of(&[]);
    assert_eq!(run.code, CANNOT_RUN);
    assert!(run.out.is_empty(), "usage is not an answer: {:?}", run.out);
    assert!(run.err.contains("USAGE:"), "got {:?}", run.err);
}

#[test]
fn asking_for_help_succeeds_and_prints_on_stdout() {
    for args in [vec!["help"], vec!["-h"], vec!["--help"]] {
        let run = Run::of(&args);
        assert_eq!(run.code, ACCEPTED, "{args:?} said {:?}", run.err);
        assert!(run.out.contains("USAGE:"));
        assert!(run.err.is_empty());
    }
    let status = Run::of(&["status"]);
    assert_eq!(status.code, ACCEPTED);
    assert_eq!(status.out.trim(), uar::STATUS);
    let version = Run::of(&["-V"]);
    assert_eq!(version.code, ACCEPTED);
    assert_eq!(
        version.out_lines()[0],
        format!("uar {}", env!("CARGO_PKG_VERSION"))
    );
    // Every option the parser knows has to be advertised, or the text a caller reads to learn the tool's
    // contract is quietly smaller than the tool. `--max-impact` is the milestone-6 addition to that list,
    // `--view`, `--select`, `--width` and `--diff` are milestone 7's and `--key` is milestone 8's; a flag that
    // exists only in `uar help` is the same kind of lie as one that exists only in the parser.
    let help = Run::of(&["help"]).out;
    for option in [
        "--as",
        "--engine",
        "--max-steps",
        "--max-depth",
        "--max-rows",
        "--max-impact",
        "--key",
        "--state",
        "--view",
        "--select",
        "--width",
        "--diff",
    ] {
        assert!(
            help.contains(option),
            "`{option}` is accepted and not advertised: {help}"
        );
    }
    // The command in `help`, which is how a caller finds it, and the engine in `status`, which is how they learn
    // that a frame exists in this build rather than only in a plan.
    assert!(
        help.contains("ui <file> --state <dir> --view <name>"),
        "`ui` is accepted and not advertised: {help}"
    );
    assert!(
        uar::STATUS.contains("Experience Engine"),
        "the status line does not name the engine that paints: {}",
        uar::STATUS
    );
}

#[test]
fn options_do_not_depend_on_where_they_appear() {
    // `uar -V --json` has to mean `uar --json -V`. An option whose effect depended on position
    // would make build scripts order-sensitive for no reason, and the bug would appear only when
    // the flag arrived first.
    for (left, right) in [
        (vec!["-V", "--json"], vec!["--json", "-V"]),
        (vec!["help", "--json"], vec!["--json", "help"]),
        (vec!["status", "--json"], vec!["--json", "status"]),
    ] {
        let a = Run::of(&left);
        let b = Run::of(&right);
        assert_eq!(
            (a.code, &a.out),
            (b.code, &b.out),
            "{left:?} and {right:?} disagreed"
        );
    }
    let valid = path(&fixture("valid.uar"));
    let a = Run::of(&["compile", "--json", &valid]);
    let b = Run::of(&["--json", "compile", &valid]);
    assert_eq!(a.document(), b.document());
}

// --------------------------------------------------------------------------- run

#[test]
fn a_query_executes_and_answers_with_the_columns_the_operation_declares() {
    let shop = shop();
    let run = Run::of(&["run", &shop, "list_products", "--as", "shopper"]);
    assert_eq!(run.code, ACCEPTED, "stderr said {}", run.err);
    let lines = run.out_lines();
    assert_eq!(
        lines[0],
        "executed  list_products  on shop 0.1.0  via interpreter"
    );
    // The state is empty, so the honest answer is the declared columns and nothing in them. An empty
    // table is not a failure, and inventing a row to make the output look fuller would be.
    assert!(
        run.out
            .contains("  columns    sku, name, price, available - answered nothing"),
        "got {:?}",
        run.out
    );
    assert!(run.out.contains("  state      0 object(s), 0 link(s)"));
    assert!(
        run.out.contains("pass --state"),
        "the limitation of a transient run must travel with its answer: {:?}",
        run.out
    );
    // A run that named no directory says so in data too: `memory` is null rather than missing, and the note
    // is present. A consumer must not have to read English to learn that nothing was persisted.
    let document =
        Run::of(&["run", &shop, "list_products", "--as", "shopper", "--json"]).document();
    assert_eq!(
        document["memory"],
        Value::Null,
        "a transient run has no store to report"
    );
    assert!(
        document["note"]
            .as_str()
            .is_some_and(|note| note.contains("--state")),
        "the document lost its note: {document}"
    );
    assert_eq!(document["status"], "executed");
    assert_eq!(document["identity"], "shop.op.list_products");
    assert_eq!(
        document["value"],
        Value::Null,
        "a query answers columns, not a scalar"
    );
    let columns = document["columns"].as_array().unwrap();
    assert_eq!(columns.len(), 4);
    // Full identities, not labels: this is the half where a tool checks *what* was answered.
    assert_eq!(columns[0]["column"], "shop.prop.product.sku");
    assert_eq!(columns[0]["values"].as_array().unwrap().len(), 0);
    assert!(
        document["cost"]["steps"].as_u64().unwrap() > 0,
        "nothing retired"
    );
    // The milestone-6 column of the same line. A cold process has no answer on file, so the honest number is
    // zero — and it has to be *printed*, because `0 recompute, 0 verify, 0 answered` is the report that says the
    // cache was consulted and held nothing, where omitting the field would leave a caller guessing.
    let cost = run
        .out_lines()
        .into_iter()
        .find(|line| line.trim_start().starts_with("cost"))
        .expect("a run always costs something");
    assert!(cost.ends_with("0 answered"), "got {cost:?}");
    assert_eq!(
        document["cost"]["answered"], 0,
        "the same claim in data: {document}"
    );
}

#[test]
fn the_two_machines_answer_identically_through_a_process() {
    // `tests/execution.rs` compares outcomes inside one runtime. This compares what a *script* sees, so
    // that a field dropped from the report cannot hide a difference between the two dispatch loops.
    let shop = shop();
    let mut interpreter = Run::of(&[
        "run",
        &shop,
        "list_products",
        "--as",
        "shopper",
        "--engine",
        "interpreter",
        "--json",
    ])
    .document();
    let mut bytecode = Run::of(&[
        "run",
        &shop,
        "list_products",
        "--as",
        "shopper",
        "--engine",
        "bytecode",
        "--json",
    ])
    .document();
    interpreter.as_object_mut().unwrap().remove("engine");
    bytecode.as_object_mut().unwrap().remove("engine");
    assert_eq!(interpreter, bytecode, "the machines disagreed on an answer");
}

#[test]
fn the_same_call_through_the_two_builds_answers_the_same_report() {
    // §8B's claim where a script can check it. `tests/fixtures/fold.uar` is the one definition whose plans the
    // pass shortens, and the only report field allowed to move between its two builds is `cost`.
    let fold = path(&fixture("fold.uar"));
    // The accepted case: `new_bin` writes the row and answers its count, and the carton it filled the bin with
    // was `6 * 7` in the definition and is `42` in the plan.
    let mut built = Run::of(&[
        "run",
        &fold,
        "new_bin",
        "sku=BIN-1",
        "--as",
        "clerk",
        "--json",
    ])
    .document();
    let mut plain = Run::of(&[
        "run",
        &fold,
        "new_bin",
        "sku=BIN-1",
        "--as",
        "clerk",
        "--no-optimize",
        "--json",
    ])
    .document();
    assert_eq!(
        built["columns"], plain["columns"],
        "a folded literal is the same number the run would have computed"
    );
    let short = built.as_object_mut().unwrap().remove("cost").unwrap();
    let long = plain.as_object_mut().unwrap().remove("cost").unwrap();
    assert_eq!(
        built, plain,
        "the fold changed what the call cost, not what it did"
    );
    assert!(
        short["steps"].as_u64().unwrap() < long["steps"].as_u64().unwrap(),
        "{short} against {long}: the shorter plan must cost less"
    );
    assert_eq!(
        short["peak_depth"], long["peak_depth"],
        "folding operands cannot make reading go deeper"
    );
    assert_eq!(
        short["recomputed"], long["recomputed"],
        "the impact tail is not the pass's business"
    );

    // The refused case, which is the one an optimizer is feared to break: the guard's arithmetic is gone, and
    // with it, potentially, the refusal. Five is below ten either way, and the trap arrives at the same
    // instruction under the same code with the same reason.
    let built = Run::of(&[
        "run",
        &fold,
        "top_up",
        "sku=BIN-1",
        "quantity=5",
        "--as",
        "clerk",
        "--json",
    ]);
    let plain = Run::of(&[
        "run",
        &fold,
        "top_up",
        "sku=BIN-1",
        "quantity=5",
        "--as",
        "clerk",
        "--no-optimize",
        "--json",
    ]);
    assert_eq!(built.code, REJECTED, "{}", built.err);
    assert_eq!(plain.code, REJECTED, "{}", plain.err);
    let built = built.document();
    let plain = plain.document();
    assert_eq!(built["status"], "refused");
    assert_eq!(
        built["trap"], plain["trap"],
        "a folded guard refuses the call it always refused"
    );
    assert_eq!(built["trap"]["instruction"], "TX.GUARD");
    assert_eq!(built["state"], plain["state"], "neither build wrote a row");
}

#[test]
fn the_image_command_says_what_the_pass_retired() {
    // A pass that changed the artifact has to say so: `steps` is the number the runtime will execute, and a
    // reviewer comparing two builds of one definition needs to know which of them was optimized at all.
    let fold = path(&fixture("fold.uar"));
    let built = Run::of(&["image", "--json", &fold]).document();
    assert_eq!(built["optimize"]["ran"], Value::Bool(true));
    assert_eq!(built["optimize"]["removed"], Value::from(8));
    let plain = Run::of(&["image", "--no-optimize", "--json", &fold]).document();
    assert_eq!(plain["optimize"]["ran"], Value::Bool(false));
    assert_eq!(plain["optimize"]["removed"], Value::from(0));
    assert_eq!(
        built["steps"].as_u64().unwrap() + built["optimize"]["removed"].as_u64().unwrap(),
        plain["steps"].as_u64().unwrap(),
        "the count is the difference between the two dumps, not a claim beside them"
    );
    // Text mode states it in the header, where a person reading the artifact meets it first.
    assert!(
        built["dump"]
            .as_str()
            .unwrap()
            .contains("optimize: ran, 8 instructions retired"),
        "{}",
        Run::of(&["image", &fold]).out
    );
    assert!(
        plain["dump"]
            .as_str()
            .unwrap()
            .contains("optimize: skipped"),
        "the unoptimized dump hides the pass rather than reporting a zero"
    );
    // And a definition with nothing to fold reports that honestly, which is the expectation for every
    // definition this repository ships besides the fixture above.
    let shop = shop();
    let shop = Run::of(&["image", "--json", &shop]).document();
    assert_eq!(shop["optimize"]["ran"], Value::Bool(true));
    assert_eq!(
        shop["optimize"]["removed"],
        Value::from(0),
        "shop's expressions all reach live state"
    );
}

#[test]
fn the_optimizer_is_refused_where_there_is_no_artifact_to_shorten() {
    // `uar compile --no-optimize` would report on a definition the pass never built an image from. The option
    // is refused rather than ignored, because an ignored option is the one mistake a caller cannot see.
    let shop = shop();
    for command in ["compile", "dump", "info", "memory", "ui"] {
        let run = Run::of(&[command, "--no-optimize", &shop]);
        assert_eq!(run.code, CANNOT_RUN, "{command} accepted it: {:?}", run.err);
        assert!(
            run.err
                .contains("`--no-optimize` belongs to `uar run` and `uar image`"),
            "{command} said {:?}",
            run.err
        );
    }
    // `help` states it, so the refusal above is not the only way a caller learns the option exists.
    let help = Run::of(&["help"]);
    assert!(help.out.contains("--no-optimize"), "{}", help.out);
}

#[test]
fn an_unnamed_machine_is_refused_before_the_definition_is_even_read() {
    let shop = shop();
    let run = Run::of(&["run", &shop, "list_products", "--engine", "wasm"]);
    assert_eq!(run.code, CANNOT_RUN);
    assert!(run.out.is_empty(), "stdout held {:?}", run.out);
    assert!(
        run.err.contains("'wasm' is not a machine this build runs"),
        "got {:?}",
        run.err
    );
    assert!(
        run.err.contains("interpreter") && run.err.contains("bytecode"),
        "the refusal must say what is spellable: {:?}",
        run.err
    );
}

#[test]
fn a_caller_holding_nothing_is_refused_by_the_plan_and_that_exit_is_one() {
    // Exit 1 and not 2: the command line was fine, the application said no. That distinction is the whole
    // reason capability checking belongs to the plan rather than to the caller's argument parser.
    let shop = shop();
    let run = Run::of(&["run", &shop, "list_products"]);
    assert_eq!(run.code, REJECTED);
    assert_eq!(
        run.out_lines()[0],
        "refused  list_products  on shop 0.1.0  via interpreter"
    );
    assert!(
        run.out
            .contains("the call was rolled back whole: 0 object(s)"),
        "got {:?}",
        run.out
    );
    assert!(run.err.contains("error[UAR012]"), "got {:?}", run.err);
    assert!(run.err.contains("CAP.CHECK"), "got {:?}", run.err);

    let document = Run::of(&["run", &shop, "list_products", "--json"]).document();
    assert_eq!(document["status"], "refused");
    assert_eq!(document["trap"]["code"], "UAR012");
    assert_eq!(document["trap"]["instruction"], "CAP.CHECK");
    assert_eq!(document["trap"]["location"], "operations.list_products");
    assert_eq!(
        document["state"]["objects"], 0,
        "a refused call must not have stored anything"
    );
}

#[test]
fn a_capability_the_definition_does_not_declare_is_a_bad_command_line() {
    let shop = shop();
    let run = Run::of(&["run", &shop, "list_products", "--as", "nobody"]);
    assert_eq!(
        run.code, CANNOT_RUN,
        "the mistake is in the invocation, not in the call"
    );
    assert!(
        run.err.contains("declares no capability named 'nobody'"),
        "got {:?}",
        run.err
    );
}

#[test]
fn an_argument_is_read_at_its_declared_type_and_a_grammar_mistake_never_reaches_the_engine() {
    // `9.999` cannot fit a decimal(2). Holding it would mean rounding the caller's money, so the CLI says
    // what the declaration was and exits 2: no instruction retired, no state touched.
    let shop = shop();
    let run = Run::of(&[
        "run",
        &shop,
        "price_product",
        "sku=MUG-1",
        "price=9.999",
        "--as",
        "clerk",
    ]);
    assert_eq!(run.code, CANNOT_RUN);
    assert!(run.out.is_empty(), "stdout held {:?}", run.out);
    assert!(
        run.err.contains(
            "'price' of 'price_product' is a decimal(2): '9.999' has more fractional digits"
        ),
        "got {:?}",
        run.err
    );
    let run = Run::of(&[
        "run",
        &shop,
        "price_product",
        "sku=MUG-1",
        "price=free",
        "--as",
        "clerk",
    ]);
    assert_eq!(run.code, CANNOT_RUN);
    assert!(
        run.err.contains("is not a decimal number"),
        "got {:?}",
        run.err
    );
}

#[test]
fn an_argument_that_is_not_declared_lists_the_ones_that_are() {
    let shop = shop();
    let run = Run::of(&["run", &shop, "add_stock", "qty=2", "--as", "clerk"]);
    assert_eq!(run.code, CANNOT_RUN);
    assert!(
        run.err
            .contains("takes no argument named 'qty'; it declares sku: text<32>, quantity: int"),
        "got {:?}",
        run.err
    );
    // And a positional that is not an argument at all is refused rather than treated as a stray value.
    let run = Run::of(&["run", &shop, "add_stock", "MUG-1", "--as", "clerk"]);
    assert_eq!(run.code, CANNOT_RUN);
    assert!(
        run.err
            .contains("is not an argument; an argument is written name=value"),
        "got {:?}",
        run.err
    );
    // Two spellings of one name would silently bind one of them.
    let run = Run::of(&[
        "run",
        &shop,
        "add_stock",
        "sku=A",
        "sku=B",
        "quantity=2",
        "--as",
        "clerk",
    ]);
    assert_eq!(run.code, CANNOT_RUN);
    assert!(
        run.err.contains("'sku' was given more than once"),
        "got {:?}",
        run.err
    );
}

#[test]
fn a_missing_argument_is_the_engines_refusal_and_not_the_command_lines() {
    // The boundary in one pair of assertions: a name that is not declared is exit 2 (the invocation was
    // wrong), a declared argument that was not supplied is exit 1 (the call was refused by `SEM.DEMAND`,
    // which is the instruction the compiler put there because `required` said so).
    let shop = shop();
    let run = Run::of(&["run", &shop, "price_product", "sku=MUG-1", "--as", "clerk"]);
    assert_eq!(run.code, REJECTED);
    assert!(
        run.out.starts_with("refused  price_product"),
        "got {:?}",
        run.out
    );
    assert!(run.err.contains("error[UAR010]"), "got {:?}", run.err);
    assert!(run.err.contains("SEM.DEMAND"), "got {:?}", run.err);
}

#[test]
fn a_budget_given_on_the_command_line_bounds_the_real_call() {
    let shop = shop();
    let run = Run::of(&[
        "run",
        &shop,
        "list_products",
        "--as",
        "shopper",
        "--max-steps",
        "3",
    ]);
    assert_eq!(run.code, REJECTED);
    assert!(run.err.contains("error[UAR001]"), "got {:?}", run.err);
    assert!(
        run.err.contains("call exceeded 3 instructions"),
        "got {:?}",
        run.err
    );
    // A limit that does not parse is refused as a bad command line rather than replaced by the default,
    // which would run exactly the unbounded call the flag was typed to prevent.
    let run = Run::of(&["run", &shop, "list_products", "--max-steps", "ten"]);
    assert_eq!(run.code, CANNOT_RUN);
    assert!(
        run.err.contains("'ten' is not a valid --max-steps"),
        "got {:?}",
        run.err
    );
    // The impact budget behaves exactly like its siblings, which is the claim worth making rather than the
    // number: it reaches the runtime, it is reported back so a reader can tell the bound from the result, and a
    // value that does not parse stops the call before the definition is read. What it *trips* on is a write, and
    // no compiled plan writes yet — `tests/execution.rs` bounds a hand-built write set against the same field.
    let run = Run::of(&[
        "run",
        &shop,
        "list_products",
        "--as",
        "shopper",
        "--max-impact",
        "1",
        "--json",
    ]);
    assert_eq!(run.code, ACCEPTED, "stderr said {}", run.err);
    let bounded = run.document();
    assert_eq!(bounded["limits"]["max_impact"], 1, "{bounded}");
    assert_eq!(
        bounded["cost"]["answered"], 0,
        "a query that writes nothing is bounded by a budget on writes, and still answers"
    );
    let run = Run::of(&["run", &shop, "list_products", "--max-impact", "ten"]);
    assert_eq!(run.code, CANNOT_RUN);
    assert!(
        run.err.contains("'ten' is not a valid --max-impact"),
        "got {:?}",
        run.err
    );
}

#[test]
fn a_command_that_found_nothing_to_write_reports_that_it_changed_nothing() {
    // An empty state makes a bodiless plan's writes apply to zero instances. The call legitimately succeeds —
    // the engine must not invent a part to satisfy it — and the report has to say so instead of
    // printing a bare `executed` that reads like a change happened. `restock.uar`'s `arrange` is the subject
    // because it states no body: a command that does either writes the row it named or refuses.
    let restock = path(&fixture("restock.uar"));
    let run = Run::of(&["run", &restock, "arrange", "sku=MUG-1", "--as", "clerk"]);
    assert_eq!(run.code, ACCEPTED, "stderr said {}", run.err);
    assert!(
        run.out
            .contains("the plan writes part and this call found no instance to write to"),
        "got {:?}",
        run.out
    );
    assert_eq!(
        Run::of(&[
            "run",
            &restock,
            "arrange",
            "sku=MUG-1",
            "--as",
            "clerk",
            "--json",
        ])
        .document()["notice"],
        run.out_lines()
            .into_iter()
            .find(|line| line.contains("the plan writes"))
            .unwrap()
            .trim()
            .strip_prefix("notice     ")
            .unwrap()
    );
}

#[test]
fn run_options_are_refused_for_the_commands_that_only_report_on_a_definition() {
    // `uar compile --engine bytecode` would claim to have exercised the VM while compiling it. An option
    // accepted where it has no effect is a lie about what ran.
    let shop = shop();
    // `--as` states its refusal apart: since 8G a pressed button invokes an operation, so the flag belongs to
    // `uar run` *and* to `uar ui --press`. The others are one sentence about the six flags no reporting command
    // can honour.
    for (args, says) in [
        (
            vec!["compile", "--engine", "bytecode"],
            "belong to `uar run`",
        ),
        (
            vec!["compile", "--as", "clerk"],
            "belongs to `uar run` and to `uar ui --press`",
        ),
        (vec!["dump", "--max-rows", "5"], "belong to `uar run`"),
        (vec!["info", "--max-depth", "1"], "belong to `uar run`"),
        (vec!["image", "--max-steps", "10"], "belong to `uar run`"),
        (vec!["compile", "--max-impact", "4"], "belong to `uar run`"),
    ] {
        let mut argv = args.clone();
        argv.push(&shop);
        let run = Run::of(&argv);
        assert_eq!(run.code, CANNOT_RUN, "{argv:?} was accepted: {:?}", run.err);
        assert!(run.err.contains(says), "{argv:?} said {:?}", run.err);
    }
    // A value-taking option with nothing after it is a bad command line, not an empty positional.
    let run = Run::of(&["run", &shop, "list_products", "--as"]);
    assert_eq!(run.code, CANNOT_RUN);
    assert!(
        run.err.contains("'--as' was given without a value"),
        "got {:?}",
        run.err
    );
    let run = Run::of(&["run", &shop, "list_products", "--max-impact"]);
    assert_eq!(run.code, CANNOT_RUN);
    assert!(
        run.err.contains("'--max-impact' was given without a value"),
        "got {:?}",
        run.err
    );
}

#[test]
fn a_run_needs_an_operation_and_a_definition_the_compiler_accepted() {
    let shop = shop();
    let run = Run::of(&["run", &shop]);
    assert_eq!(run.code, CANNOT_RUN);
    assert!(
        run.err.contains("needs an operation to execute"),
        "got {:?}",
        run.err
    );

    // Nothing activates a definition that was not accepted, and saying only "rejected: 2 error(s)" would
    // leave a reader wondering whether the call went ahead anyway.
    let rejected = path(&fixture("rejected.uar"));
    let run = Run::of(&["run", &rejected, "list_products"]);
    assert_eq!(run.code, REJECTED);
    assert!(
        run.out
            .contains("# nothing was executed: the definition was not accepted"),
        "got {:?}",
        run.out
    );
    let document = Run::of(&["run", &rejected, "list_products", "--json"]).document();
    assert_eq!(document["status"], "not activated");
    assert_eq!(document["accepted"], false);
    assert_eq!(codes_of(&document), ["UAR200", "UAR201"]);
}

#[test]
fn a_run_over_the_same_file_twice_starts_from_an_empty_state_each_time() {
    // No journal exists, so nothing survives a process. The command now genuinely writes — a body mints the
    // row — which is what makes the equality worth asserting: a run that remembered the shop would report 2
    // objects, and an accidental cache would show up here instead of in a report nobody reads.
    let shop = shop();
    let arguments = [
        "run",
        &shop,
        "add_product",
        "sku=MUG-1",
        "name=Mug",
        "price=5",
        "--as",
        "owner",
    ];
    let first = Run::of(&arguments);
    let second = Run::of(&arguments);
    assert_eq!(first.code, second.code);
    assert_eq!(
        first.out, second.out,
        "the second run saw state the first left behind"
    );
    assert_eq!(
        second
            .out_lines()
            .into_iter()
            .filter(|line| line.starts_with("  state"))
            .collect::<Vec<_>>(),
        vec!["  state      1 object(s), 0 link(s)".to_string()],
        "got {:?}",
        second.out
    );
}

// --------------------------------------------------------------------------- determinism

#[test]
fn a_dump_is_the_same_bytes_in_two_processes() {
    let shop = shop();
    let first = Run::of(&["dump", &shop]);
    let second = Run::of(&["dump", &shop]);
    assert_eq!(first.out, second.out, "the dump is not canonical");
    let first = Run::of(&["dump", "--json", &shop]);
    let second = Run::of(&["dump", "--json", &shop]);
    assert_eq!(first.out, second.out, "the JSON document is not canonical");
    // Diagnostics are ordered too, so two runs over a warning-producing file agree completely.
    assert_eq!(
        first.document()["diagnostics"],
        second.document()["diagnostics"]
    );
}

#[test]
fn version_two_compiles_to_the_first_versions_image_except_for_the_name_that_moved() {
    // §4.5's risk, faced directly: if `shop_v2.uar` differed from `shop.uar` in behaviour as well as in the
    // one renamed property, the migration demo would prove a rename and a change of logic at once, and no
    // reader could tell which of the two had worked. The image is the whole compiled plan set — every
    // recomputation entry, every plan, every instruction with its operands spelled by canonical path — so
    // comparing the two images is comparing the programs rather than the documents.
    let first = Run::of(&["image", &shop()]);
    let second = Run::of(&["image", &shop_v2()]);
    assert_eq!((first.code, second.code), (ACCEPTED, ACCEPTED));
    assert_ne!(
        first.out, second.out,
        "the two examples are the same file, so nothing below is a claim about a rename"
    );
    // Two substitutions and no more: the version the image is stamped with, and the one property the
    // declared step moves. If a body had been edited, an instruction would disagree here.
    let renamed = second
        .out
        .replace("version 0.2.0", "version 0.1.0")
        .replace("shop.prop.product.stock_on_hand", "shop.prop.product.stock");
    assert_eq!(
        first.out, renamed,
        "`shop_v2.uar` compiled differently from `shop.uar` for a reason its migration does not state"
    );
    // The substitution did have something to do: the new name is really in the second image, so the equality
    // above is not two files that never mentioned the property agreeing by accident.
    assert!(second.out.contains("shop.prop.product.stock_on_hand"));
}

#[test]
fn the_file_path_never_reaches_the_ir_or_the_identities() {
    // Identity comes from the declared names, so the same definition must dump identically from two
    // different paths. If this ever fails, a location was used where a name should have been, and
    // moving a file would invalidate stored state.
    let source = fixture("valid.uar");
    let moved = std::env::temp_dir().join(format!("uar-cli-{}.uar", std::process::id()));
    std::fs::copy(&source, &moved).expect("the fixture can be copied");
    let here = Run::of(&["dump", &path(&source)]);
    let there = Run::of(&["dump", &path(&moved)]);
    let _ = std::fs::remove_file(&moved);
    assert_eq!(here.out, there.out);
    assert_eq!(here.code, there.code);
}

// --------------------------------------------------------------------------- a store across processes
//
// §5 steps 8 and 10 are claims about *processes*: a state has to outlive the one that made it, and a second
// one has to recover it exactly. `tests/memory.rs` proves the engine does that in one address space. This
// section proves the command line *reports* it truthfully across real process boundaries, which is what a
// person, a script or a supervisor will actually depend on.
//
// The state below is seeded through the library, because these tests need a store of a *known* shape — one whose
// journal they then truncate, corrupt and replay — and not because the command line cannot make one. As of 8A a
// bodied command writes through `uar run --state` from an empty directory, which
// `the_shop_story_runs_through_the_commands_a_person_would_type` drives command by command at the end of this
// file. Everything from the commit onward — the open, the replay, the index rebuild, the report — is the
// production path in a second process either way.

/// A directory holding a store. These tests write files on purpose, so the helper has to clean up.
struct Stock {
    dir: PathBuf,
}

impl Stock {
    fn new(tag: &str) -> Stock {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let nth = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("uar-cli-{}-{tag}-{nth}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Stock { dir }
    }

    fn path(&self) -> &Path {
        &self.dir
    }

    /// The directory as the command line takes it.
    fn text(&self) -> String {
        self.dir.display().to_string()
    }

    fn journal(&self) -> PathBuf {
        Store::journal_path(&self.dir)
    }

    fn bytes(&self) -> Vec<u8> {
        std::fs::read(self.journal()).expect("the store wrote its journal")
    }

    fn set_bytes(&self, bytes: &[u8]) {
        std::fs::write(self.journal(), bytes).expect("the journal is writable");
    }

    fn files(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&self.dir)
            .expect("the directory is readable")
            .map(|entry| {
                entry
                    .expect("one readable entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    }

    /// The directory's entries apart from the claim. See [`state_of`].
    fn state(&self) -> Vec<String> {
        state_of(&self.dir)
    }
}

/// The names a directory holds, sorted, without a store's claim file.
///
/// Whether `state.uaml` survives the process that released it is the platform's choice: a Windows claim is a
/// handle, so closing it leaves the file as a fixture, while the fallback's claim is the file and releasing
/// removes it. Either way the file holds no state, so an assertion about what a command *wrote* filters it out —
/// and `tests/lock.rs` is where the claim's own presence and absence are asserted.
fn state_of(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .expect("the directory is readable")
        .map(|entry| {
            entry
                .expect("one readable entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .filter(|name| name != LOCK_FILE)
        .collect();
    names.sort();
    names
}

impl Drop for Stock {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// shop, loaded as a library: the only honest source of the identities a store is written against.
fn runtime() -> Runtime {
    let source =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/shop.uar"))
            .expect("the shop example ships with the crate");
    let (artifact, diagnostics) = uar::build_verbose(&source);
    assert!(
        !diagnostics.has_errors(),
        "shop must build: {:?}",
        diagnostics.items()
    );
    Runtime::new(artifact.expect("an accepted definition produces an artifact")).expect("it loads")
}

fn header(rt: &Runtime) -> StoreHeader {
    StoreHeader::of(rt.ir.app.id, rt.ir.app.version)
}

/// A store in `dir`, initialized exactly as `uar run --state` would initialize one.
fn shelf(rt: &Runtime, dir: &Path) -> Store {
    Store::create(dir, &header(rt)).expect("a store can be initialized in an empty directory")
}

/// Two products, staged but not committed. `stock` is the mug's, which is the number the second transaction
/// of these tests moves.
fn shelve(rt: &Runtime, store: &mut Store, stock: i64) {
    let product = rt.unit("product").expect("shop declares a product unit");
    for (sku, name, held) in [("MUG-1", "Mug", stock), ("CUP-2", "Cup", 4)] {
        let row = store.create(product);
        store.write(
            row,
            rt.field("product.sku").expect("sku is declared"),
            Literal::text(sku),
        );
        store.write(
            row,
            rt.field("product.name").expect("name is declared"),
            Literal::text(name),
        );
        store.write(
            row,
            rt.field("product.price").expect("price is declared"),
            Literal::decimal(1250, 2),
        );
        store.write(
            row,
            rt.field("product.stock").expect("stock is declared"),
            Literal::Int(held),
        );
        store.write(
            row,
            rt.field("product.reserved").expect("reserved is declared"),
            Literal::Int(3),
        );
        store.write(
            row,
            rt.field("product.listed").expect("listed is declared"),
            Literal::Bool(true),
        );
    }
}

/// One transaction that puts the shelf up, committed before any `uar` process exists.
fn stocked(rt: &Runtime, stock: &Stock) -> Store {
    let mut store = shelf(rt, stock.path());
    shelve(rt, &mut store, 10);
    store.commit().expect("the shelf is one transaction");
    store
}

/// The `--state` run every test in this section makes, in JSON mode.
fn read(dir: &str) -> Run {
    let shop = shop();
    Run::of(&[
        "run",
        &shop,
        "list_products",
        "--as",
        "shopper",
        "--state",
        dir,
        "--json",
    ])
}

/// One column of a run's answer, as rendered strings.
fn answers(document: &Value, column: usize) -> Vec<String> {
    document["columns"][column]["values"]
        .as_array()
        .unwrap_or_else(|| panic!("column {column} of {document}"))
        .iter()
        .map(|value| {
            value
                .as_str()
                .expect("values are rendered as strings")
                .to_string()
        })
        .collect()
}

#[test]
fn a_store_written_by_one_process_is_read_by_the_next_two() {
    let rt = runtime();
    let stock = Stock::new("two-processes");
    let store = stocked(&rt, &stock);
    let honest = stock.bytes();
    assert_eq!(store.version(), 1);
    let dir = stock.text();
    // The writer goes before the readers come, because the test's name is a promise about processes: the claim
    // lives as long as this handle does, so a `store` still open here would have the next two refused `UAR047`
    // instead of handed the state. Being refused while held is what `tests/lock.rs` exists to prove.
    drop(store);

    let first = read(&dir);
    assert_eq!(first.code, ACCEPTED, "stderr said {}", first.err);
    let seen = first.document();
    assert_eq!(seen["status"], "executed");
    assert_eq!(seen["memory"]["version"], 1);
    assert_eq!(seen["memory"]["commits"], 1);
    assert_eq!(
        seen["memory"]["written"]["outcome"], "nothing to write",
        "a query read the store and must not claim a transaction"
    );
    // Milestone 5 runs the query inside a transaction window, and the read set it built is part of the report:
    // this is the evidence that the engine's transcript reaches the coordinator rather than stopping inside the
    // runtime. The exact count belongs to the plan, so the claim is that there is one.
    assert!(
        seen["memory"]["written"]["reads"]
            .as_u64()
            .is_some_and(|reads| reads > 0),
        "a call that answered something read something: {:?}",
        seen["memory"]["written"]
    );
    assert_eq!(
        seen["memory"]["recovered"]["replayed"], 1,
        "there is no checkpoint yet, so the whole history came off the log"
    );
    assert_eq!(seen["memory"]["recovered"]["checkpoint"], Value::Null);
    assert_eq!(seen["state"]["objects"], 2);
    assert_eq!(
        seen["note"],
        Value::Null,
        "a run against a store has nothing to apologize for: {seen}"
    );
    assert_eq!(
        answers(&seen, 0),
        ["MUG-1", "CUP-2"],
        "the rows came from the file"
    );
    // available is derived. Getting it right here means the second process rebuilt the indexes rather than
    // read them out of somewhere — which is the §E promise, checked from outside.
    assert_eq!(answers(&seen, 3), ["7", "1"], "stock minus reserved");
    // The Reactive region owes a report only to a call that made a fact. This one read the store and wrote
    // nothing, so there is no change set, nothing reached and nothing dropped — and the section is absent rather
    // than full of zeroes, because a `0` next to a query reads as an invalidation that was measured.
    assert_eq!(
        seen["memory"]["reactive"],
        Value::Null,
        "a call that wrote nothing has no reactive report: {seen}"
    );
    assert_eq!(
        seen["cost"]["answered"], 0,
        "and one cold process cannot have served an answer from another's cache"
    );

    let second = read(&dir);
    assert_eq!(
        second.out, first.out,
        "two cold processes read one directory differently"
    );
    assert_eq!(
        stock.bytes(),
        honest,
        "reading a store must not write to it"
    );
    // Reopened rather than remembered: the claim was released by the drop above, so this is the next process
    // asking the file what it holds, which is the only answer that could have changed.
    let settled = Store::open_shared(stock.path(), &header(&rt))
        .expect("a store the writer left behind opens for the reader that follows");
    assert_eq!(
        settled.commits(),
        1,
        "and the log gained nothing while they read"
    );
    // And it leaves, because the run below is the third cold process rather than a second handle on this one.
    drop(settled);

    let said = Run::of(&[
        "run",
        &shop(),
        "list_products",
        "--as",
        "shopper",
        "--state",
        &dir,
    ]);
    assert!(
        said.out
            .contains("  memory     version 1, 1 transaction(s)"),
        "got {:?}",
        said.out
    );
    assert!(
        said.out
            .contains("  recovered  the beginning of the log, then 1 transaction(s)"),
        "got {:?}",
        said.out
    );
    assert!(
        !said.out.contains("pass --state"),
        "a durable run must not repeat the transient run's note: {:?}",
        said.out
    );
    assert!(
        !said.out.contains("  reactive"),
        "and a query's text report says nothing about invalidation: {:?}",
        said.out
    );
}

#[test]
fn a_committed_transaction_is_the_next_process_present() {
    // §5 step 8 then step 10, in the order a person would live them: the state is made, the process ends, a
    // new one finds the change rather than the old value.
    let rt = runtime();
    let stock = Stock::new("restart");
    let store = stocked(&rt, &stock);
    // The order the comment describes, now enforced by the kernel rather than by intention: the state is made,
    // the process holding it ends, and only then does a new one find the change.
    drop(store);
    let before = read(&stock.text()).document();
    assert_eq!(answers(&before, 3), ["7", "1"]);

    // The second transaction, by a process that found the store rather than made it: the mug's stock moves,
    // and only the mug's.
    let product = rt.unit("product").expect("shop declares a product unit");
    let mut store = Store::open(stock.path(), &header(&rt))
        .expect("releasing the claim lets the next writer in");
    let rows = store.members(product);
    let mug = rows.first().expect("the shelf holds two products");
    store.write(
        *mug,
        rt.field("product.stock").expect("stock is declared"),
        Literal::Int(20),
    );
    assert_eq!(
        store.commit().expect("the change is one transaction"),
        2,
        "a commit takes the version the log gives it"
    );
    assert_eq!(store.abort(), 0, "and nothing is left staged behind it");
    drop(store);

    let after = read(&stock.text()).document();
    assert_eq!(after["memory"]["version"], 2);
    assert_eq!(after["memory"]["commits"], 2);
    assert_eq!(after["memory"]["recovered"]["replayed"], 2);
    assert_eq!(
        answers(&after, 3),
        ["17", "1"],
        "the restarted process sees the committed change"
    );
    assert_eq!(
        before["memory"]["version"], 1,
        "the first read happened before the second transaction existed"
    );
    assert_eq!(
        answers(&after, 0),
        answers(&before, 0),
        "and nobody gained a product"
    );
    assert_eq!(
        after["state"]["objects"], before["state"]["objects"],
        "a value moved, so the object count must not have"
    );
    assert!(
        after["memory"]["journal_bytes"].as_u64() > before["memory"]["journal_bytes"].as_u64(),
        "the second transaction took no room in the log"
    );

    // The store itself agrees with the report about how big the history is.
    let verified = Run::of(&["memory", &shop(), "--state", &stock.text(), "--json"]).document();
    assert_eq!(verified["status"], "verified");
    assert_eq!(verified["journal"]["version"], 2);
    assert_eq!(verified["journal"]["commits"], 2);
    assert_eq!(
        verified["state"]["objects"], after["state"]["objects"],
        "the audit counted a different state than the run read"
    );
    assert_eq!(
        verified["journal"]["bytes"], after["memory"]["journal_bytes"],
        "the audit and the run are not looking at the same file"
    );

    // Milestone 5's evidence, from a process that watched neither commit happen: the log does not merely hold
    // two frames that each checksum correctly, it holds a *chain* — the second transaction read from the
    // version the first produced. That is what makes a later conflict decidable, and `uar memory` is where a
    // person can see it without a test binary.
    assert_eq!(verified["journal"]["sequence"], "unbroken");
    let history = verified["history"].as_array().expect("history");
    assert_eq!(
        history.len(),
        2,
        "the store committed exactly two transactions"
    );
    assert_eq!(history[0]["version"], 1);
    assert_eq!(
        history[0]["expected"], 0,
        "the first transaction built on an empty state"
    );
    assert_eq!(history[1]["version"], 2);
    assert_eq!(
        history[1]["expected"], 1,
        "the second built on the first, which is the whole protocol"
    );
    let said = Run::of(&["memory", &shop(), "--state", &stock.text()]);
    assert!(
        said.out.contains("  isolation  2 transaction(s)"),
        "got {:?}",
        said.out
    );
    // The chain is columns rather than a repeated sentence, so the assertion is about the columns: a version sits
    // directly above the one it claims it read from, which is the arithmetic the block exists to make visible.
    assert!(
        said.out.contains("    version  read  record"),
        "got {:?}",
        said.out
    );
    assert!(
        said.out.contains("         v2    v1  "),
        "got {:?}",
        said.out
    );
}

#[test]
fn a_run_initializes_a_store_that_a_second_process_then_recovers() {
    // A directory that does not exist yet, reached through `--state`: step 5 of the plan, and the reason
    // `run` uses open-or-create instead of refusing to start.
    let stock = Stock::new("initialize");
    let dir = stock.path().join("state");
    let text = dir.display().to_string();
    assert!(
        !dir.exists(),
        "the test is about a directory that is not there"
    );

    let first = read(&text);
    assert_eq!(first.code, ACCEPTED, "stderr said {}", first.err);
    let seen = first.document();
    // Milestone 8's lifecycle word for a directory this definition had to create: the report says so before it
    // says anything about the file's numbers.
    assert_eq!(seen["lifecycle"]["verdict"], "fresh");
    assert_eq!(seen["memory"]["version"], 0);
    assert_eq!(seen["memory"]["commits"], 0);
    assert_eq!(seen["state"]["objects"], 0, "a new store holds nothing");
    assert_eq!(seen["memory"]["recovered"]["replayed"], 0);
    assert!(
        Store::journal_path(&dir).exists(),
        "the run initialized a journal where there was no directory"
    );
    assert_eq!(
        state_of(&dir),
        ["state.uamj"],
        "and exactly one state file: {:?}",
        std::fs::read_dir(&dir).expect("made").count()
    );

    // A second cold process finds the journal, and `uar memory` is willing to certify an empty store.
    let second = read(&text);
    // This is the one pair of runs that may not print byte-identical reports, and the difference is the whole
    // point of the verdict: the first process found nothing to open and the second found a store. Everything
    // else the same call answers about the same bytes still agrees.
    assert_eq!(second.document()["lifecycle"]["verdict"], "current");
    let mut alike = second.document();
    alike["lifecycle"]["verdict"] = Value::from("fresh");
    assert_eq!(
        alike, seen,
        "only the verdict moved between the two processes"
    );
    let verified = Run::of(&["memory", &shop(), "--state", &text, "--json"]).document();
    assert_eq!(verified["status"], "verified");
    assert_eq!(verified["journal"]["version"], 0);
    assert_eq!(verified["state"]["objects"], 0);
    assert_eq!(
        verified["derived"]["written"], false,
        "an index would be a fact, and this build writes none"
    );
    let said = Run::of(&["memory", &shop(), "--state", &text]);
    assert!(
        said.out.contains("the store has committed nothing"),
        "got {:?}",
        said.out
    );
}

#[test]
fn a_checkpoint_is_believed_by_a_process_that_never_wrote_it() {
    // The other half of recovery: a directory holding two files. The run must start from the checkpoint and
    // replay nothing, and the audit must independently replay the log and find the same state.
    let rt = runtime();
    let stock = Stock::new("checkpoint");
    let mut store = stocked(&rt, &stock);
    let product = rt.unit("product").expect("shop declares a product unit");
    for row in store.members(product) {
        store.write(
            row,
            rt.field("product.name").expect("name is declared"),
            Literal::text("Renamed"),
        );
    }
    assert_eq!(store.commit().expect("a second transaction"), 2);
    let snapshot = store
        .checkpoint()
        .expect("a checkpoint of the committed half");
    drop(store);

    let seen = read(&stock.text()).document();
    assert_eq!(seen["memory"]["version"], 2);
    assert!(
        path_suffix(
            &seen["memory"]["recovered"]["checkpoint"],
            "snapshot-000000000002.uam"
        ),
        "the run recovered from somewhere else: {:?}",
        seen["memory"]["recovered"]
    );
    assert_eq!(
        seen["memory"]["recovered"]["replayed"], 0,
        "and needed no transactions"
    );
    assert_eq!(answers(&seen, 1), ["Renamed", "Renamed"]);

    let verified = Run::of(&["memory", &shop(), "--state", &stock.text(), "--json"]).document();
    assert_eq!(verified["status"], "verified");
    assert_eq!(
        verified["derived"]["agrees_with_full_replay"], true,
        "the checkpoint and the whole log disagree: {:?}",
        verified["derived"]
    );
    assert_eq!(verified["history"].as_array().expect("history").len(), 2);
    assert!(
        verified["history"][0]["records"]
            .as_array()
            .expect("records")
            .iter()
            .any(|record| record
                .as_str()
                .is_some_and(|text| text.starts_with("create product-"))),
        "the report describes records by name, not by fingerprint: {:?}",
        verified["history"]
    );
    assert!(
        stock.files().iter().any(|name| name == "state.uamj")
            && stock
                .files()
                .iter()
                .any(|name| name.starts_with("snapshot-")),
        "{:?}",
        stock.files()
    );
    assert!(
        snapshot.exists(),
        "the checkpoint the report names is not the one on disk"
    );
}

#[test]
fn a_torn_tail_costs_one_transaction_across_a_restart() {
    // The interrupted-write case, at process scale: the last commit never finished, so the next process
    // recovers the one before it, says which bytes it dropped, and never re-reports the accident.
    let rt = runtime();
    let stock = Stock::new("torn");
    let mut store = stocked(&rt, &stock);
    let product = rt.unit("product").expect("shop declares a product unit");
    let mug = store.members(product)[0];
    store.write(
        mug,
        rt.field("product.stock").expect("stock is declared"),
        Literal::Int(20),
    );
    store.commit().expect("a second transaction");
    // The torn file is examined by processes that come after this one, so this one's claim has to be gone
    // before they ask — otherwise the recovery being tested never gets to start.
    drop(store);
    let bytes = stock.bytes();
    // Cut through the last frame's checksum, which is what a write that stopped mid-frame leaves.
    stock.set_bytes(&bytes[..bytes.len() - 6]);

    let first = read(&stock.text()).document();
    assert_eq!(
        first["memory"]["version"], 1,
        "the unfinished commit took no version"
    );
    assert_eq!(first["memory"]["commits"], 1);
    assert_eq!(
        answers(&first, 3),
        ["7", "1"],
        "and its value is nowhere in the state"
    );
    let torn = first["memory"]["recovered"]["torn"]
        .as_str()
        .expect("the report says what it dropped");
    assert!(torn.contains("remains of a transaction"), "{torn}");
    assert!(
        stock.bytes().len() < bytes.len(),
        "the damaged tail is still there to be read again"
    );

    let second = read(&stock.text()).document();
    assert_eq!(second["memory"]["version"], 1);
    assert_eq!(
        second["memory"]["recovered"]["torn"],
        Value::Null,
        "one accident, reported once"
    );
    assert_eq!(
        second["state"], first["state"],
        "the repair changed what the next process sees"
    );
}

#[test]
fn a_report_about_a_torn_tail_reads_the_bytes_and_leaves_them() {
    // The curious process must not be able to destroy what it came to describe. `uar memory` touches the journal
    // twice — the shared open that recovers the store, and the offline replay that tests the checkpoint's claim
    // against the whole log — and both are allowed to *find* an unfinished transaction and neither is allowed to
    // settle it. A writer is, which is the second half of the test: the same bytes, decided over by the open that
    // holds the store exclusively.
    let rt = runtime();
    let stock = Stock::new("torn_reporting");
    let mut store = stocked(&rt, &stock);
    let product = rt.unit("product").expect("shop declares a product unit");
    let mug = store.members(product)[0];
    store.write(
        mug,
        rt.field("product.stock").expect("stock is declared"),
        Literal::Int(20),
    );
    store.commit().expect("a second transaction");
    drop(store);
    let honest = stock.bytes();
    // Cut through the last frame's checksum, which is what a write that stopped mid-frame leaves.
    stock.set_bytes(&honest[..honest.len() - 6]);
    let damaged = stock.bytes();
    let dir = stock.text();

    let report = Run::of(&["memory", &shop(), "--state", &dir, "--json"]).document();
    let said = report["recovery"]["torn"]
        .as_str()
        .expect("a report that found the tail has to say so");
    assert!(said.contains("remains of a transaction"), "{said}");
    assert!(
        said.contains("left in place"),
        "a report has to say it left the tail standing, since shortening a history is not a report's to do: {said}"
    );
    assert_eq!(stock.bytes(), damaged, "no byte of it moved");

    // Twice, because a repair that happened on the way through would show as a different answer rather than as a
    // changed file.
    let again = Run::of(&["memory", &shop(), "--state", &dir, "--json"]).document();
    assert_eq!(again["recovery"]["torn"], report["recovery"]["torn"]);
    assert_eq!(stock.bytes(), damaged, "and still nothing was written");

    // The writer's opening is the one that may decide over the tail, and it says so without the reader's clause.
    let opened = read(&dir).document();
    assert_eq!(
        opened["memory"]["version"], 1,
        "the unfinished commit still takes no version"
    );
    let settled = opened["memory"]["recovered"]["torn"]
        .as_str()
        .expect("the writer reports the tail it is settling");
    assert!(settled.contains("remains of a transaction"), "{settled}");
    assert!(
        !settled.contains("left in place"),
        "an exclusive opening settled the tail it reported: {settled}"
    );
    let repaired = stock.bytes();
    assert!(
        damaged.starts_with(&repaired) && repaired.len() < damaged.len(),
        "the writer's repair is a truncation of the tail and nothing else: {} byte(s) became {}",
        damaged.len(),
        repaired.len()
    );

    // The reporter, back for a third time, has nothing left to say — which is the proof that the earlier reports
    // were about the file and not about their own memory of it.
    let after = Run::of(&["memory", &shop(), "--state", &dir, "--json"]).document();
    assert_eq!(
        after["recovery"]["torn"],
        Value::Null,
        "one accident, decided over once"
    );
    assert_eq!(stock.bytes(), repaired);
}

#[test]
fn a_store_from_another_application_is_refused_by_both_commands() {
    // Same definition, different store. `run` exits 2 because the command named a directory it cannot use,
    // and `memory` exits 1 because it read the directory and reached a verdict about it.
    let rt = runtime();
    let stock = Stock::new("foreign");
    let foreign = StoreHeader {
        app: uar::identity::SymbolId(header(&rt).app.0 ^ 0x01),
        ..header(&rt)
    };
    let mut store =
        Store::create(stock.path(), &foreign).expect("another application can own a directory");
    shelve(&rt, &mut store, 10);
    store.commit().expect("and commit to it");
    drop(store);
    let dir = stock.text();

    let run = read(&dir);
    assert_eq!(
        run.code, CANNOT_RUN,
        "nothing executed, so the command is at fault"
    );
    let document = run.document();
    assert_eq!(document["accepted"], false);
    assert!(
        document["error"]
            .as_str()
            .is_some_and(|text| text.contains("holds no usable store")),
        "{document}"
    );

    let verified = Run::of(&["memory", &shop(), "--state", &dir, "--json"]);
    assert_eq!(
        verified.code, REJECTED,
        "the verdict is about the file, not the command"
    );
    let document = verified.document();
    assert_eq!(document["status"], "not believed");
    assert_eq!(document["failure"]["code"], "UAR034");
    assert!(
        document["note"]
            .as_str()
            .is_some_and(|text| text.contains("nothing was repaired")),
        "{document}"
    );
    // And the directory is untouched by being refused: no repair, no second opinion.
    let again = Run::of(&["memory", &shop(), "--state", &dir, "--json"]).document();
    assert_eq!(again["failure"], document["failure"]);
}

#[test]
fn a_store_option_is_refused_where_it_means_nothing() {
    // The option contract: `--state` belongs to the three commands that touch a store, and `memory` and `ui`
    // cannot do their job without one. Both are command-line mistakes, so both exit 2.
    let valid = path(&fixture("valid.uar"));
    let stock = Stock::new("option");
    let dir = stock.text();
    let run = Run::of(&["compile", &valid, "--state", &dir]);
    assert_eq!(run.code, CANNOT_RUN);
    assert!(
        run.err.contains("`--state` belongs to"),
        "got {:?}",
        run.err
    );
    let run = Run::of(&["memory", &shop()]);
    assert_eq!(run.code, CANNOT_RUN);
    assert!(run.err.contains("needs a store"), "got {:?}", run.err);
    // `ui` owns `--state` too, so the ownership refusal must not reach it: the complaint a caller hears is about
    // the next thing the command needs, and a frame of a store nobody named would be an invention.
    let run = Run::of(&["ui", &shop(), "--state", &dir, "--view", "basket"]);
    assert_eq!(run.code, CANNOT_RUN);
    assert!(
        !run.err.contains("`--state` belongs to"),
        "`ui` was refused its own store option: {:?}",
        run.err
    );
    let run = Run::of(&["ui", &shop(), "--view", "counter"]);
    assert_eq!(run.code, CANNOT_RUN);
    assert!(run.err.contains("needs a store"), "got {:?}", run.err);
    // A store directory is not a state the tool's own commands need either. `USAGE` says a run option is
    // refused for any other command, and an option that is accepted and then ignored is worse than one that
    // is refused, because the caller believes it took effect.
    let run = Run::of(&["status", "--state", &dir]);
    assert_eq!(run.code, CANNOT_RUN);
    assert!(
        run.err.contains("`--state` belongs to"),
        "got {:?}",
        run.err
    );
    let run = Run::of(&["help", "--as", "shopper"]);
    assert_eq!(run.code, CANNOT_RUN);
    assert!(
        !stock.path().exists(),
        "a refused command must not have made a store"
    );
}

fn path_suffix(value: &Value, suffix: &str) -> bool {
    value
        .as_str()
        .is_some_and(|text| text.replace('\\', "/").ends_with(suffix))
}

#[test]
fn a_run_reports_the_rows_each_repaint_covers() {
    // `rendered` is the field milestone 7 changed shape: a repaint used to be a sentence the execution engine
    // formatted for itself, and it is now an answer `experience` lays out. The report keeps the sentence under
    // `shows` — byte-identical, which is the whole point of the move — and adds `rows`, the machine's own claim
    // about which rows that sentence stands for. A whole-table answer covers no rows and says so with an empty
    // list rather than a missing key, because a caller that has to test for null learns nothing from it.
    let rt = runtime();
    let shop = shop();
    let stock = Stock::new("repaint-rows");
    let store = stocked(&rt, &stock);
    let rows = shelves(&rt, &store);
    drop(store);
    let dir = stock.text();
    let call: Vec<&str> = vec![
        "run",
        &shop,
        "add_stock",
        "--as",
        "clerk",
        "sku=MUG-1",
        "quantity=5",
        "--state",
        &dir,
    ];

    let text = Run::of(&call);
    assert_eq!(text.code, ACCEPTED, "stderr said {}", text.err);
    assert!(
        text.out_lines()
            .iter()
            .any(|line| line.starts_with("  repaint")),
        "a call whose plan renders bindings says so on stdout: {:?}",
        text.out_lines()
    );

    let mut asked = call;
    asked.push("--json");
    let document = Run::of(&asked).document();
    let rendered = document["rendered"]
        .as_array()
        .expect("one entry per repaint");
    assert_eq!(rendered.len(), 5, "{document}");
    let named = |binding: &str| -> &Value {
        rendered
            .iter()
            .find(|entry| entry["binding"] == binding)
            .unwrap_or_else(|| panic!("'{binding}' was not repainted: {rendered:?}"))
    };
    let covered = |binding: &str| -> Vec<(String, String)> {
        named(binding)["rows"]
            .as_array()
            .unwrap_or_else(|| panic!("'rows' is an array: {}", named(binding)))
            .iter()
            .map(|entry| {
                (
                    entry["row"].as_str().unwrap_or_default().to_string(),
                    entry["shows"].as_str().unwrap_or_default().to_string(),
                )
            })
            .collect()
    };

    // The sentence is the one the execution engine printed before the engine that lays it out existed, save for
    // the number: the body added five twice — once for the text run, once for the JSON one — so ten held plus
    // ten, less three reserved, is what the counter now says.
    assert_eq!(named("shop.element.counter.grid")["shows"], "2 row(s)");
    assert_eq!(named("shop.element.counter.availability")["shows"], "17");
    assert_eq!(
        covered("shop.element.counter.grid"),
        Vec::<(String, String)>::new(),
        "a table bound to the unit answers one fact about the table, so no row is its own"
    );
    assert_eq!(
        covered("shop.element.counter.availability"),
        vec![(rows[0].clone(), "17".to_string())],
        "only the product whose stock moved is this write's, and it names itself"
    );
    // The other half of a value-aware narrowing: a body that wrote one row's stock repaints the row whose
    // answer changed and nothing else, which is the difference between a frame and a table dump. Before 8A
    // this plan wrote nothing, so every repaint covered the whole unit.
    assert_eq!(
        named("shop.element.price_tag.sku")["rows"]
            .as_array()
            .expect("rows is an array")
            .len(),
        0,
        "{document}"
    );
}

// --------------------------------------------------------------------------- a frame of one view

/// The two product rows, in the order a frame draws them, so an expected line can name them.
fn shelves(rt: &Runtime, store: &Store) -> Vec<String> {
    let unit = rt.unit("product").expect("shop declares a product unit");
    store
        .state()
        .members(unit)
        .iter()
        .map(ToString::to_string)
        .collect()
}

#[test]
fn a_list_frame_is_painted_from_a_store_that_the_command_never_writes_to() {
    let rt = runtime();
    let shop = shop();
    let stock = Stock::new("frame-list");
    let store = stocked(&rt, &stock);
    let dir = stock.text();
    let honest = stock.bytes();
    let rows = shelves(&rt, &store);
    drop(store);

    let run = Run::of(&["ui", &shop, "--state", &dir, "--view", "counter"]);
    assert_eq!(run.code, ACCEPTED, "stderr said {}", run.err);
    assert!(
        !run.err.contains("error["),
        "only the definition's own warning belongs on stderr: {:?}",
        run.err
    );
    // The frame, not a report about it: the view's kind decided the shape, so the table is a header line and one
    // line per row, the heading and the buttons are their declarations, and the note closes the frame.
    assert_eq!(
        run.out_lines(),
        vec![
            "view counter (list) of shop.unit.product".to_string(),
            "  Stock on hand".to_string(),
            "  grid  2 row(s)".to_string(),
            "   row                  availability".to_string(),
            format!("   {}             7", rows[0]),
            format!("   {}             1", rows[1]),
            "  [Add stock]".to_string(),
            "  [Record purchase]".to_string(),
            "  2 row(s)".to_string(),
        ]
    );
    // The whole point of a paint program: the store it read is the store it left. `--state` is the directory,
    // `uar ui` is allowed to look at it and nothing else.
    assert_eq!(
        stock.bytes(),
        honest,
        "a frame wrote to the state it was showing"
    );
}

#[test]
fn a_form_frame_shows_one_row_and_marks_the_field_the_caller_may_edit() {
    // The same unit, the same state, a different declared kind: `ViewKind` is load-bearing from here on, where
    // milestone 6 had a `Form` that printed the same comma-separated sentence a `List` did.
    let rt = runtime();
    let shop = shop();
    let stock = Stock::new("frame-form");
    let store = stocked(&rt, &stock);
    let dir = stock.text();
    let rows = shelves(&rt, &store);
    drop(store);

    let run = Run::of(&["ui", &shop, "--state", &dir, "--view", "price_tag"]);
    assert_eq!(run.code, ACCEPTED, "stderr said {}", run.err);
    assert_eq!(
        run.out_lines(),
        vec![
            "view price_tag (form) of shop.unit.product".to_string(),
            format!("  row {}", rows[0]),
            "  sku        MUG-1".to_string(),
            "  price*     12.50".to_string(),
            "  available  7".to_string(),
            "  [Set price]".to_string(),
            "  * the caller may edit this field".to_string(),
            "  2 row(s)".to_string(),
        ]
    );
    // One row is drawn, but the frame covers the whole unit: `shown` counts the rows the paint reached, which a
    // card narrows by choice of what to draw and not by what the write moved. The note says the same thing.
    let document = Run::of(&[
        "ui",
        &shop,
        "--state",
        &dir,
        "--view",
        "price_tag",
        "--json",
    ])
    .document();
    assert_eq!(document["view"]["kind"], "form");
    assert_eq!(
        document["frame"]["columns"].as_array().unwrap().len(),
        0,
        "a card has fields, not columns: {document}"
    );
    assert_eq!(
        (
            document["frame"]["shown"].as_u64(),
            document["frame"]["total"].as_u64()
        ),
        (Some(2), Some(2)),
        "{document}"
    );
    // Asking for a row the card cannot show is still refused, because the ask is about the frame and not about
    // how many lines the renderer chose to print.
    let beyond = Run::of(&[
        "ui",
        &shop,
        "--state",
        &dir,
        "--view",
        "price_tag",
        "--select",
        "2",
    ]);
    assert_eq!(beyond.code, REJECTED, "stderr said {}", beyond.err);
    assert!(beyond.err.contains("UAR071"), "got {:?}", beyond.err);
}

#[test]
fn a_frame_is_one_document_whose_lines_keep_their_shape() {
    let shop = shop();
    let stock = Stock::new("frame-json");
    let rt = runtime();
    let store = stocked(&rt, &stock);
    let dir = stock.text();
    let rows = shelves(&rt, &store);
    drop(store);

    let run = Run::of(&["ui", &shop, "--state", &dir, "--view", "counter", "--json"]);
    assert_eq!(run.code, ACCEPTED, "stderr said {}", run.err);
    let document = run.document();
    assert_eq!(document["command"], "ui");
    assert_eq!(document["status"], "framed");
    assert_eq!(document["view"]["identity"], "shop.view.counter");
    assert_eq!(document["view"]["unit"], "shop.unit.product");
    assert_eq!(document["state"]["objects"], 2);
    assert_eq!(document["state"]["version"], 1);
    assert_eq!(document["refusal"], Value::Null);
    assert_eq!(document["diff"], Value::Null, "no second store was named");
    // The frame as parts, so a consumer never re-parses English it was handed as data. The row-identity column
    // belongs to the frame and not to the view, so it is in the table's cells and not in `columns`.
    let frame = &document["frame"];
    assert_eq!(
        frame["columns"],
        serde_json::json!([{"label": "availability", "width": 12}])
    );
    let lines = frame["lines"].as_array().unwrap();
    assert_eq!(
        lines[0],
        serde_json::json!({"kind": "heading", "text": "  Stock on hand"})
    );
    assert_eq!(
        lines[1],
        serde_json::json!({"kind": "note", "text": "  grid  2 row(s)"})
    );
    assert_eq!(
        lines[2]["headers"].as_array().unwrap().len(),
        lines[2]["rows"].as_array().unwrap()[0]
            .as_array()
            .unwrap()
            .len(),
        "a table's cells answer its headers: {document}"
    );
    assert_eq!(lines[2]["rows"][0][1], rows[0]);
    assert_eq!(lines[2]["rows"][0][2], "           7");
    assert_eq!(lines[3]["kind"], "action");
}

#[test]
fn a_selection_marks_a_row_and_a_row_that_is_not_shown_is_refused() {
    let shop = shop();
    let stock = Stock::new("frame-select");
    let rt = runtime();
    let store = stocked(&rt, &stock);
    let dir = stock.text();
    drop(store);

    // Nothing selected is not the same frame as the first row selected: the marker column says which.
    let plain = Run::of(&["ui", &shop, "--state", &dir, "--view", "counter"]);
    let chosen = Run::of(&[
        "ui", &shop, "--state", &dir, "--view", "counter", "--select", "0",
    ]);
    assert_eq!(chosen.code, ACCEPTED, "stderr said {}", chosen.err);
    assert_eq!(plain.out_lines()[4][..2], "  ".to_string(), "{}", plain.out);
    assert_eq!(
        chosen.out_lines()[4][..2],
        "> ".to_string(),
        "{}",
        chosen.out
    );

    let stale = Run::of(&[
        "ui", &shop, "--state", &dir, "--view", "counter", "--select", "5", "--json",
    ]);
    assert_eq!(
        stale.code, REJECTED,
        "a refused frame is a verdict, not a bad command"
    );
    let document = stale.document();
    assert_eq!(document["status"], "refused");
    assert_eq!(document["frame"], Value::Null);
    assert_eq!(document["refusal"]["code"], "UAR071");
    assert_eq!(document["refusal"]["band"], "experience");
    assert_eq!(document["refusal"]["location"], "views.counter");
    assert!(
        document["refusal"]["message"]
            .as_str()
            .is_some_and(|text| text.contains("this frame shows 2 row(s)")),
        "{document}"
    );

    let text = Run::of(&[
        "ui", &shop, "--state", &dir, "--view", "counter", "--select", "5",
    ]);
    assert_eq!(text.code, REJECTED);
    assert_eq!(text.out, "no frame  counter  on shop 0.1.0\n");
    assert!(text.err.contains("error[UAR071]"), "got {:?}", text.err);
}

#[test]
fn a_frame_is_cut_before_it_is_refused() {
    let shop = shop();
    let stock = Stock::new("frame-width");
    let rt = runtime();
    let store = stocked(&rt, &stock);
    let dir = stock.text();
    drop(store);

    // Narrow, but legal: the widest column pays, and a cell that no longer fits says so with `~`.
    let cut = Run::of(&[
        "ui", &shop, "--state", &dir, "--view", "counter", "--width", "30",
    ]);
    assert_eq!(cut.code, ACCEPTED, "stderr said {}", cut.err);
    assert_eq!(cut.out_lines()[3], "   row                  avail~");
    for line in cut.out_lines().iter().skip(4).take(2) {
        assert!(
            line.chars().count() <= 30,
            "{line:?} is wider than it was asked"
        );
    }

    // And past the floor there is nothing left to give up: the frame is refused rather than printed unreadable.
    let refused = Run::of(&[
        "ui", &shop, "--state", &dir, "--view", "counter", "--width", "14", "--json",
    ]);
    assert_eq!(refused.code, REJECTED);
    let document = refused.document();
    assert_eq!(document["refusal"]["code"], "UAR070");
    assert_eq!(document["refusal"]["band"], "experience");
    // The number has to be the whole line, marker and identity columns included, or the message reports a frame
    // that would have fitted.
    assert!(
        document["refusal"]["message"]
            .as_str()
            .is_some_and(|text| text.contains("need 28 characters") && text.contains("only 14")),
        "{document}"
    );
}

#[test]
fn a_frame_option_that_is_not_a_number_is_a_bad_command_line() {
    let shop = shop();
    let stock = Stock::new("frame-args");
    let rt = runtime();
    let store = stocked(&rt, &stock);
    let dir = stock.text();
    drop(store);

    for (flag, value, expected) in [
        ("--select", "ten", "'ten' is not a valid --select"),
        ("--width", "wide", "'wide' is not a valid --width"),
    ] {
        let run = Run::of(&[
            "ui", &shop, "--state", &dir, "--view", "counter", flag, value,
        ]);
        assert_eq!(run.code, CANNOT_RUN, "{flag} {value} was accepted");
        assert!(run.out.is_empty(), "stdout held {:?}", run.out);
        assert!(run.err.contains(expected), "got {:?}", run.err);
    }
    let run = Run::of(&[
        "ui", &shop, "--state", &dir, "--view", "counter", "--select",
    ]);
    assert_eq!(run.code, CANNOT_RUN);
    assert!(
        run.err.contains("'--select' was given without a value"),
        "got {:?}",
        run.err
    );
    let run = Run::of(&["ui", &shop, "--state", &dir, "--cart"]);
    assert_eq!(run.code, CANNOT_RUN);
    assert!(
        run.err.contains("unknown option '--cart'"),
        "got {:?}",
        run.err
    );
}

#[test]
fn a_view_that_is_not_declared_names_the_ones_that_are() {
    let shop = shop();
    let stock = Stock::new("frame-view");
    let rt = runtime();
    let store = stocked(&rt, &stock);
    let dir = stock.text();
    drop(store);

    let run = Run::of(&["ui", &shop, "--state", &dir, "--view", "basket"]);
    assert_eq!(run.code, CANNOT_RUN, "got {:?}", run.err);
    assert!(
        run.err
            .contains("'basket' names no view in shop; it declares counter, price_tag"),
        "got {:?}",
        run.err
    );
    // Both halves of the question are required, and neither is guessed at: an empty in-process state would
    // answer `no row to show` and look like the application's verdict about a store that is not there.
    let run = Run::of(&["ui", &shop, "--view", "counter"]);
    assert_eq!(run.code, CANNOT_RUN);
    assert!(
        run.err.contains("`ui` needs a store and a view"),
        "got {:?}",
        run.err
    );
    let run = Run::of(&["ui", &shop, "--state", &dir]);
    assert_eq!(run.code, CANNOT_RUN);
    assert!(
        run.err.contains("`ui` needs a store and a view"),
        "got {:?}",
        run.err
    );
    let run = Run::of(&["ui", &shop, &shop, "--state", &dir, "--view", "counter"]);
    assert_eq!(run.code, CANNOT_RUN);
    assert!(
        run.err.contains("more than one input file"),
        "got {:?}",
        run.err
    );
}

#[test]
fn a_directory_that_holds_no_store_is_refused_before_anything_is_painted() {
    let shop = shop();
    let absent = Stock::new("frame-absent");
    let dir = absent.text();
    let run = Run::of(&["ui", &shop, "--state", &dir, "--view", "counter", "--json"]);
    assert_eq!(run.code, CANNOT_RUN, "got {:?}", run.out);
    let document = run.document();
    assert!(
        document["error"]
            .as_str()
            .is_some_and(|text| text.contains("holds no usable store")),
        "{document}"
    );
    assert!(
        !absent.path().exists(),
        "`ui` reports a store and must never make one"
    );

    // The second store failing is the same mistake, and it is caught before the first frame is printed: half a
    // diff would read as a frame that happens to be empty.
    let stock = Stock::new("frame-diff-absent");
    let rt = runtime();
    let store = stocked(&rt, &stock);
    let good = stock.text();
    drop(store);
    let run = Run::of(&[
        "ui", &shop, "--state", &good, "--view", "counter", "--diff", &dir,
    ]);
    assert_eq!(run.code, CANNOT_RUN, "got {:?}", run.out);
    assert!(run.out.is_empty(), "a refused diff printed {:?}", run.out);
    assert!(
        run.err.contains("holds no usable store"),
        "got {:?}",
        run.err
    );
}

#[test]
fn a_second_store_says_what_the_frame_became() {
    let rt = runtime();
    let shop = shop();
    let here = Stock::new("frame-diff-here");
    let there = Stock::new("frame-diff-there");
    let mut before = crate::shelf(&rt, here.path());
    crate::shelve(&rt, &mut before, 10);
    before.commit().expect("one transaction stocks the shelf");
    let mut after = crate::shelf(&rt, there.path());
    crate::shelve(&rt, &mut after, 5);
    after
        .commit()
        .expect("the same shelf, restocked differently");
    drop(before);
    drop(after);
    let left = here.text();
    let right = there.text();

    let same = Run::of(&[
        "ui", &shop, "--state", &left, "--view", "counter", "--diff", &left,
    ]);
    assert_eq!(same.code, ACCEPTED, "stderr said {}", same.err);
    let frame = Run::of(&["ui", &shop, "--state", &left, "--view", "counter"]).out_lines();
    let lines = same.out_lines();
    assert_eq!(
        &lines[..frame.len()],
        &frame[..],
        "the frame itself is printed"
    );
    assert_eq!(
        lines.last().expect("the unchanged count"),
        &format!("  {} line(s) unchanged", frame.len()),
        "{}",
        same.out
    );
    assert!(
        !lines
            .iter()
            .any(|line| line.starts_with('-') || line.starts_with('+')),
        "two paints of one store moved nothing: {:?}",
        lines
    );

    let moved = Run::of(&[
        "ui", &shop, "--state", &left, "--view", "counter", "--diff", &right, "--json",
    ]);
    assert_eq!(
        moved.code, REJECTED,
        "a frame that differs is a verdict of its own"
    );
    let document = moved.document();
    assert_eq!(document["diff"]["identical"], false);
    assert_eq!(document["diff"]["added"].as_array().unwrap().len(), 0);
    assert_eq!(document["diff"]["removed"].as_array().unwrap().len(), 0);
    // One line changed, and it is the availability cell the other store's stock implies: 10 held minus 3
    // reserved is 7, and 5 minus 3 is 2. Nothing else in the frame moved, because nothing else was asked.
    let changed = document["diff"]["changed"].as_array().unwrap();
    assert_eq!(changed.len(), 1, "{document}");
    assert!(
        changed[0]["before"]
            .as_str()
            .is_some_and(|text| text.ends_with('7')),
        "{changed:?}"
    );
    assert!(
        changed[0]["after"]
            .as_str()
            .is_some_and(|text| text.ends_with('2')),
        "{changed:?}"
    );
}

#[test]
fn frame_options_are_refused_where_they_mean_nothing() {
    // The same argument the run options are refused on, and it belongs to `ui` now that `ui` exists: an option
    // accepted where it cannot have any effect lets a caller believe a view was chosen, a row selected or a
    // width honoured when the command never looked at it.
    let shop = shop();
    let valid = path(&fixture("valid.uar"));
    let stock = Stock::new("frame-ownership");
    let rt = runtime();
    let store = stocked(&rt, &stock);
    let dir = stock.text();
    drop(store);

    for args in [
        vec!["run", &shop, "list_products", "--view", "counter"],
        vec!["compile", &valid, "--width", "40"],
        vec!["memory", &shop, "--state", &dir, "--select", "1"],
        vec!["dump", &shop, "--diff", &dir],
        vec!["help", "--view", "counter"],
        vec!["status", "--select", "0"],
    ] {
        let run = Run::of(&args);
        assert_eq!(run.code, CANNOT_RUN, "{args:?} was accepted: {:?}", run.err);
        assert!(
            run.err.contains("belong to `uar ui`"),
            "{args:?} said {:?}",
            run.err
        );
    }
    // And `ui` does not get to run a call, so the run options are refused back.
    let run = Run::of(&[
        "ui", &shop, "--state", &dir, "--view", "counter", "--engine", "bytecode",
    ]);
    assert_eq!(run.code, CANNOT_RUN);
    assert!(run.err.contains("belong to `uar run`"), "got {:?}", run.err);
    // A definition the checker refused has no view to lay out, and says so rather than painting a frame of
    // concepts that do not exist.
    let honest = stock.bytes();
    let rejected = path(&fixture("rejected.uar"));
    let run = Run::of(&["ui", &rejected, "--state", &dir, "--view", "counter"]);
    assert_eq!(run.code, REJECTED, "got {:?}", run.err);
    assert_eq!(run.out, "# no frame: the definition was not accepted\n");
    assert_eq!(
        stock.bytes(),
        honest,
        "a definition with no artifact must not have touched the store it was named against"
    );
}

// --------------------------------------------------------------------------- a press of one button
//
// 8G's exception, and the tests are §4.7's three. A frame still cannot write: the only route from a view to a
// changed row is the operation the button declares, run through a transaction, and what proves it is the journal.
// An accepted press has a version and a row to show, a refused one has a store that did not move by a byte, and a
// word that names no button is settled before the directory is opened at all.

#[test]
fn a_press_writes_only_through_a_commit() {
    let shop = shop();
    let stock = Stock::new("press-commit");
    let rt = runtime();
    let store = stocked(&rt, &stock);
    let dir = stock.text();
    let rows = shelves(&rt, &store);
    drop(store);
    let before = stock.bytes();

    // The mug holds ten and three are reserved, so the frame's `availability` starts at seven.
    let seeded = Run::of(&["memory", &shop, "--state", &dir, "--json"]);
    assert_eq!(seeded.code, ACCEPTED, "stderr said {}", seeded.err);
    let first = seeded.document();
    assert_eq!(first["journal"]["version"], 1, "{first}");
    assert_eq!(first["journal"]["commits"], 1, "{first}");
    let seeded_digest = first["state"]["digest"].clone();

    let run = Run::of(&[
        "ui",
        &shop,
        "--state",
        &dir,
        "--view",
        "counter",
        "--press",
        "restock",
        "--arg",
        "sku=MUG-1",
        "--arg",
        "quantity=5",
        "--as",
        "clerk",
        "--json",
    ]);
    assert_eq!(run.code, ACCEPTED, "stderr said {}", run.err);
    let document = run.document();
    let press = &document["press"];
    assert_eq!(
        press["element"], "shop.element.counter.restock",
        "{document}"
    );
    assert_eq!(press["operation"], "shop.op.add_stock", "{document}");
    assert_eq!(press["status"], "committed", "{document}");
    assert_eq!(press["from"], 1, "{press}");
    assert_eq!(press["to"], 2, "one commit, one version: {press}");
    // One record for one cell: the button wrote the row's stock and nothing else, which is the same footprint
    // `uar run add_stock` would have staged.
    assert_eq!(press["records"], 1, "{press}");
    assert!(
        press["frame_bytes"].as_u64().is_some_and(|bytes| bytes > 0),
        "a commit appends a frame: {press}"
    );
    assert!(
        press["reached"]
            .as_u64()
            .is_some_and(|reached| reached >= 1),
        "the write has to reach the answer the frame shows: {press}"
    );
    // The frame painted from the committed version, in the same process: seven became twelve.
    let lines = document["frame"]["lines"].as_array().unwrap();
    assert_eq!(lines[2]["rows"][0][1], rows[0], "{document}");
    assert_eq!(lines[2]["rows"][0][2], "          12", "{document}");
    assert_eq!(document["state"]["version"], 2, "{document}");
    let pressed_digest = press["state"]["digest"].clone();
    assert_ne!(
        pressed_digest, seeded_digest,
        "an accepted press left the store's bytes where they were"
    );
    // And the store agrees with the report: the log grew, and it grew by appending — the bytes that were there
    // before the press are still there, in the same order. A press that rewrote history would be a `ui` writing
    // state by some route of its own, which is the thing this command may not do.
    let after = stock.bytes();
    assert!(after.len() > before.len(), "a commit wrote no frame");
    assert_eq!(
        &after[..before.len()],
        &before[..],
        "a press rewrote the log"
    );

    // Then the session closed, which is what makes a press the caller `lifecycle::shutdown` names: one directory
    // held across two activations, the write and then the frame read back from it. Every number in the block is
    // the log's, so each one is checked against the file rather than against the report's own arithmetic.
    let closed = &press["closed"];
    assert_eq!(closed["version"], 2, "{press}");
    assert_eq!(
        closed["commits"], 2,
        "the close reports the transactions the log acknowledges: {closed}"
    );
    assert_eq!(
        closed["discarded"], 0,
        "the commit decided every record, so nothing was left awaiting a decision: {closed}"
    );
    assert_eq!(
        closed["digest"], pressed_digest,
        "a close and the press beside it disagree about the same state: {closed}"
    );
    assert_eq!(
        closed["journal_bytes"].as_u64(),
        Some(after.len() as u64),
        "the report states the size of the log the file holds: {closed}"
    );
    let checkpoint = closed["checkpoint"]
        .as_str()
        .expect("an orderly close names its recovery point");
    assert!(
        Path::new(checkpoint).exists(),
        "the checkpoint the report names is not on disk: {checkpoint}"
    );
    // The policy travels with the numbers, including the field this milestone exists to keep false: nothing about
    // being closed politely is a condition of being reopened.
    assert_eq!(closed["policy"]["on_abort"], "clone", "{closed}");
    assert_eq!(
        closed["policy"]["shutdown_required"],
        Value::Bool(false),
        "{closed}"
    );
    let shelved = stock.files();
    assert!(
        shelved.iter().any(|name| name.starts_with("snapshot-")),
        "a closed press leaves a recovery point beside its journal: {shelved:?}"
    );

    // The next process sees the same number, which is what makes the write durable rather than painted.
    let seen = Run::of(&["ui", &shop, "--state", &dir, "--view", "counter", "--json"]);
    assert_eq!(seen.code, ACCEPTED, "stderr said {}", seen.err);
    let document = seen.document();
    // And seeing is not closing: a paint runs one read-only activation, so it writes no checkpoint of its own.
    // The press's files are the whole directory before and after, which is the promise `uar ui` makes without
    // `--press` stated as a test instead of a sentence.
    assert_eq!(
        stock.files(),
        shelved,
        "a paint wrote a file into a store it only read"
    );
    assert_eq!(document["press"], Value::Null, "a paint invokes nothing");
    assert_eq!(document["state"]["version"], 2, "{document}");
    assert_eq!(
        document["frame"]["lines"].as_array().unwrap()[2]["rows"][0][2],
        "          12",
        "{document}"
    );

    // `memory` reports the version, the commits and the digest the press left, and agrees with the press's own
    // numbers about the directory it changed.
    let checked = Run::of(&["memory", &shop, "--state", &dir, "--json"]);
    assert_eq!(checked.code, ACCEPTED, "stderr said {}", checked.err);
    let report = checked.document();
    assert_eq!(report["status"], "verified", "{report}");
    assert_eq!(report["journal"]["version"], 2, "{report}");
    assert_eq!(report["journal"]["commits"], 2, "{report}");
    assert_eq!(
        report["state"]["digest"], pressed_digest,
        "the press and the command that verifies a store disagree about the same bytes"
    );
    // The close is worth what it cost only if the next process uses it: `memory` recovers from the checkpoint the
    // press wrote and replays nothing, which is the whole of what an orderly end buys.
    assert_eq!(
        report["recovery"]["checkpoint"],
        Value::String(checkpoint.to_string()),
        "the checkpoint the press reported is not the one the next open chose: {}",
        report["recovery"]
    );
    assert_eq!(
        report["recovery"]["replayed"], 0,
        "a closed store replayed transactions it had already checkpointed: {}",
        report["recovery"]
    );
}

#[test]
fn a_press_without_the_capability_refuses() {
    let shop = shop();
    let stock = Stock::new("press-capability");
    let rt = runtime();
    let store = stocked(&rt, &stock);
    let dir = stock.text();
    let rows = shelves(&rt, &store);
    drop(store);
    let honest = stock.bytes();

    let run = Run::of(&[
        "ui",
        &shop,
        "--state",
        &dir,
        "--view",
        "counter",
        "--press",
        "restock",
        "--arg",
        "sku=MUG-1",
        "--arg",
        "quantity=5",
        "--json",
    ]);
    // A refusal is a verdict about the application, not a bad command line: the frame it painted is the whole
    // answer, and the exit code says the write the caller asked for did not happen.
    assert_eq!(run.code, REJECTED, "stderr said {}", run.err);
    let document = run.document();
    let press = &document["press"];
    assert_eq!(press["status"], "refused", "{document}");
    assert_eq!(press["stage"], "activation", "{press}");
    assert_eq!(press["refusal"]["code"], "UAR012", "{press}");
    assert_eq!(press["refusal"]["band"], "execution", "{press}");
    assert_eq!(
        press["refusal"]["location"], "operations.add_stock",
        "{press}"
    );
    // Granting a capability is not something asking again achieves, and nothing was staged to discard.
    assert_eq!(press["retry"], Value::Bool(false), "{press}");
    assert_eq!(press["records"], 0, "{press}");
    assert_eq!(press["undo"], Value::Null, "{press}");
    // The store did not move: not the version, not the commit count, not the digest.
    assert_eq!(press["state"]["version"], 1, "{press}");
    assert_eq!(press["state"]["commits"], 1, "{press}");
    assert_eq!(stock.bytes(), honest, "a refused press wrote to the store");
    // The same bytes, as the command that verifies a store reports them: the digest a refused press printed is
    // the digest the directory still holds.
    let checked = Run::of(&["memory", &shop, "--state", &dir, "--json"]);
    assert_eq!(checked.code, ACCEPTED, "stderr said {}", checked.err);
    assert_eq!(
        checked.document()["state"]["digest"],
        press["state"]["digest"],
        "a refused press changed the store it reported untouched"
    );
    // The frame is the unchanged state, seven rather than twelve.
    let lines = document["frame"]["lines"].as_array().unwrap();
    assert_eq!(lines[2]["rows"][0][1], rows[0], "{document}");
    assert_eq!(lines[2]["rows"][0][2], "           7", "{document}");

    // Text mode keeps its promise: stdout holds the frame alone, and the press's news is stderr's.
    let text = Run::of(&[
        "ui",
        &shop,
        "--state",
        &dir,
        "--view",
        "counter",
        "--press",
        "restock",
        "--arg",
        "sku=MUG-1",
        "--arg",
        "quantity=5",
    ]);
    assert_eq!(text.code, REJECTED, "stderr said {}", text.err);
    assert_eq!(
        text.out_lines()[0],
        "view counter (list) of shop.unit.product",
        "{}",
        text.out
    );
    assert!(
        !text
            .out_lines()
            .iter()
            .any(|line| line.starts_with("press ")),
        "a press is not part of a frame: {:?}",
        text.out_lines()
    );
    assert!(
        text.err
            .contains("press  'restock' → shop.op.add_stock  refused at activation  UAR012"),
        "got {:?}",
        text.err
    );
    // A refusal ends a session too. The write never happened, so the close has nothing to discard and reports the
    // version the store already held — which is the point of the line: it describes the file, not the ask.
    assert!(
        text.err
            .contains("closed     version 1 (1 transaction(s), 0 record(s) staged-and-discarded"),
        "a refused press closed nothing: {:?}",
        text.err
    );
    assert_eq!(stock.bytes(), honest, "the text form wrote to the store");
}

#[test]
fn a_press_refuses_a_word_that_is_not_a_button_before_the_store_is_opened() {
    // `Opening::ACT` initializes an empty directory, so a mistake in the command has to be settled first —
    // otherwise a typo would leave a store behind. The directory below is one no command has ever written, and
    // every case ends with it still absent.
    let shop = shop();
    let absent = Stock::new("press-named");
    let dir = absent.text();
    let cases: Vec<(&str, &str)> = vec![
        (
            "title",
            "'title' is a heading of 'counter' and not a button; press restock or sell instead",
        ),
        (
            "shop.element.counter.grid",
            "'shop.element.counter.grid' is a table of 'counter' and not a button",
        ),
        (
            "nosuch",
            "'nosuch' names no element of 'counter'; it declares title, grid, availability, restock, sell",
        ),
    ];
    for (element, expected) in cases {
        // A heading, a table named by its whole identity path and a word that names nothing: all three are
        // refused before the store, in the command's own words rather than as a painted frame.
        let run = Run::of(&[
            "ui", &shop, "--state", &dir, "--view", "counter", "--press", element, "--json",
        ]);
        assert_eq!(
            run.code, CANNOT_RUN,
            "{element} was not refused by name: {:?}",
            run.out
        );
        let document = run.document();
        assert_eq!(document["accepted"], Value::Bool(false), "{document}");
        assert!(
            document["error"]
                .as_str()
                .is_some_and(|text| text.contains(expected)),
            "{element} said {document}"
        );
    }
    // A press reaches elements of the view being painted and no other: `price` is a field there, and the button
    // this view does declare is not an element of that one.
    for (view, element, expected) in [
        (
            "price_tag",
            "price",
            "'price' is a field of 'price_tag' and not a button; press save instead",
        ),
        (
            "price_tag",
            "restock",
            "'restock' names no element of 'price_tag'",
        ),
    ] {
        let run = Run::of(&[
            "ui", &shop, "--state", &dir, "--view", view, "--press", element,
        ]);
        assert_eq!(run.code, CANNOT_RUN, "got {:?}", run.out);
        assert!(run.err.contains(expected), "got {:?}", run.err);
    }
    assert!(
        !absent.path().exists(),
        "a press refused by name still opened the directory"
    );

    // The options that only mean something beside a press are refused as the mistakes in the command they are.
    let stock = Stock::new("press-options");
    let rt = runtime();
    let store = stocked(&rt, &stock);
    let dir = stock.text();
    drop(store);
    let cases: Vec<(Vec<&str>, &str)> = vec![
        (
            vec![
                "ui", &shop, "--state", &dir, "--view", "counter", "--as", "clerk",
            ],
            "`--as` and `--arg` need `--press`",
        ),
        (
            vec![
                "ui",
                &shop,
                "--state",
                &dir,
                "--view",
                "counter",
                "--arg",
                "sku=MUG-1",
            ],
            "`--as` and `--arg` need `--press`",
        ),
        (
            vec![
                "ui", &shop, "--state", &dir, "--view", "counter", "--press", "restock", "--diff",
                &dir,
            ],
            "`--press` changes `--state`",
        ),
        (
            vec![
                "run",
                &shop,
                "list_products",
                "--state",
                &dir,
                "--press",
                "restock",
            ],
            "belong to `uar ui`",
        ),
        (
            vec!["ui", &shop, "--state", &dir, "--view", "counter", "--press"],
            "'--press' was given without a value",
        ),
    ];
    for (args, expected) in cases {
        let run = Run::of(&args);
        assert_eq!(run.code, CANNOT_RUN, "{args:?} was accepted: {:?}", run.err);
        assert!(run.out.is_empty(), "{args:?} wrote {:?}", run.out);
        assert!(run.err.contains(expected), "{args:?} said {:?}", run.err);
    }
    // A mis-bound argument is the same kind of mistake and is caught the same way: the operation was found, the
    // literal was not, and the store was never asked.
    let run = Run::of(&[
        "ui",
        &shop,
        "--state",
        &dir,
        "--view",
        "counter",
        "--press",
        "restock",
        "--arg",
        "sku=MUG-1",
        "--arg",
        "quantity=zero",
        "--as",
        "clerk",
    ]);
    assert_eq!(run.code, CANNOT_RUN, "got {:?}", run.err);
    assert!(
        run.err.contains("is a int: 'zero' is not a whole number"),
        "got {:?}",
        run.err
    );
}

// --------------------------------------------------------------------------- the shop story, command by command
//
// §8A.6's acceptance sequence, run as the commands a person would type, over one directory nothing seeded. Before
// milestone 8A this was not possible from the command line at all: no compiled plan emitted a write, so a store's
// first transaction had to come from a library caller. Every number below is the CLI's own, in `--json` mode, in
// the order the story happens.

#[test]
fn the_shop_story_runs_through_the_commands_a_person_would_type() {
    let shop = shop();
    let stock = Stock::new("story");
    let dir = stock.text();

    // 1 — create the product. The body mints the row, fills it and hands back the sku, so the store reaches
    // version 1 with five records and no help from this test.
    let created = Run::of(&[
        "run",
        &shop,
        "add_product",
        "sku=MUG-1",
        "name=Mug",
        "price=5",
        "--as",
        "owner",
        "--state",
        &dir,
        "--json",
    ]);
    assert_eq!(created.code, ACCEPTED, "stderr said {}", created.err);
    let mug = created.document();
    assert_eq!(mug["status"], "executed");
    assert_eq!(
        mug["columns"][0]["column"],
        "shop.field.add_product.out0.sku"
    );
    assert_eq!(answers(&mug, 0), ["MUG-1"], "the body's `return` answered");
    assert_eq!(
        (
            mug["state"]["objects"].as_i64(),
            mug["state"]["links"].as_i64()
        ),
        (Some(1), Some(0))
    );
    assert_eq!(
        (
            mug["memory"]["version"].as_i64(),
            mug["memory"]["commits"].as_i64()
        ),
        (Some(1), Some(1)),
        "the first transaction is the call's own: {mug}"
    );
    assert_eq!(mug["memory"]["written"]["outcome"], "committed");
    assert_eq!(
        mug["memory"]["written"]["records"], 5,
        "one create, four sets"
    );

    // 2 — deliver twenty. The body wrote one cell, so one record is journalled, and the derived `available`
    // moved because the dependency engine said so rather than because a statement stored it.
    let delivered = Run::of(&[
        "run",
        &shop,
        "add_stock",
        "sku=MUG-1",
        "quantity=20",
        "--as",
        "clerk",
        "--state",
        &dir,
        "--json",
    ]);
    assert_eq!(delivered.code, ACCEPTED, "stderr said {}", delivered.err);
    let twenty = delivered.document();
    assert_eq!(
        answers(&twenty, 0),
        ["20"],
        "`row.stock + quantity`, read back off the row"
    );
    assert_eq!(twenty["memory"]["version"], 2);
    assert_eq!(twenty["memory"]["written"]["records"], 1);
    assert_eq!(
        twenty["memory"]["reactive"]["reached"], 1,
        "the availability answer moved with it"
    );

    // 3 — a new process sees the twenty it was never handed, which is the half the seeded tests above could
    // not claim: the state was made by a command line and is read by a different one.
    let shelf = Run::of(&[
        "run",
        &shop,
        "list_products",
        "--as",
        "shopper",
        "--state",
        &dir,
        "--json",
    ])
    .document();
    assert_eq!(
        answers(&shelf, 3),
        ["20"],
        "stock less the default zero reserved"
    );
    assert_eq!(shelf["memory"]["version"], 2, "a query takes no version");
    assert_eq!(shelf["memory"]["written"]["records"], 0);

    // 4 — sell seven. The row the body found is the row it sold from: the price it captured, the link it
    // made and the stock it deducted are one activation's whole write set.
    let sold = Run::of(&[
        "run",
        &shop,
        "record_purchase",
        "reference=ORD-1",
        "sku=MUG-1",
        "quantity=7",
        "placed_at=2026-12-17T10:00:00Z",
        "--as",
        "clerk",
        "--state",
        &dir,
        "--json",
    ]);
    assert_eq!(sold.code, ACCEPTED, "stderr said {}", sold.err);
    let sale = sold.document();
    assert_eq!(
        answers(&sale, 0),
        ["35.00"],
        "`sale.total` is derived along the link the body just made"
    );
    assert_eq!(
        (
            sale["state"]["objects"].as_i64(),
            sale["state"]["links"].as_i64()
        ),
        (Some(3), Some(2))
    );
    assert_eq!(sale["memory"]["version"], 3);
    assert_eq!(sale["memory"]["written"]["records"], 11, "{sale}");

    // 5 — the oversell is refused by the author's own statement, before anything is minted.
    let honest = stock.bytes();
    let over = Run::of(&[
        "run",
        &shop,
        "record_purchase",
        "reference=ORD-2",
        "sku=MUG-1",
        "quantity=99",
        "placed_at=2026-12-17T11:00:00Z",
        "--as",
        "clerk",
        "--state",
        &dir,
        "--json",
    ]);
    // A refusal is the engine saying no (1), not the command line being wrong (2).
    assert_eq!(over.code, REJECTED, "stderr said {}", over.err);
    let refused = over.document();
    assert_eq!(refused["status"], "refused");
    assert_eq!(refused["trap"]["code"], "UAR013");
    assert_eq!(refused["trap"]["instruction"], "LOG.REFUSE");
    assert_eq!(
        refused["trap"]["location"], "operations.record_purchase.body[1]",
        "the refusal names the statement the author wrote"
    );
    assert_eq!(
        refused["trap"]["detail"],
        "the shop does not hold that many"
    );
    assert_eq!(
        refused["memory"]["version"], 3,
        "a refusal takes no version"
    );
    assert_eq!(refused["memory"]["written"]["outcome"], "discarded");
    assert_eq!(refused["memory"]["written"]["undo_proved"], true);
    assert_eq!(
        stock.bytes(),
        honest,
        "the log is byte-identical after a refusal"
    );

    // 6 — thirteen. A fourth process reads the inventory the sale left.
    let detail = Run::of(&[
        "run",
        &shop,
        "product_detail",
        "sku=MUG-1",
        "--as",
        "shopper",
        "--state",
        &dir,
        "--json",
    ])
    .document();
    assert_eq!(
        answers(&detail, 1),
        ["13"],
        "twenty less seven, in a new process"
    );

    // 7 — the store reports the three transactions it holds, and the history is the story.
    let remembered = Run::of(&["memory", &shop, "--state", &dir, "--json"]).document();
    assert_eq!(remembered["status"], "verified");
    assert_eq!(
        (
            remembered["journal"]["version"].as_i64(),
            remembered["journal"]["commits"].as_i64(),
            remembered["journal"]["records"].as_i64()
        ),
        (Some(3), Some(3), Some(17)),
        "{remembered}"
    );
    let last = remembered["history"][2]["records"]
        .as_array()
        .expect("the third transaction is the sale");
    for wanted in [
        "create purchase-1",
        "link line-1-line_product->product-1",
        "set product-1.stock = 13",
    ] {
        assert!(last.contains(&serde_json::json!(wanted)), "{last:?}");
    }
    assert_eq!(remembered["journal"]["sequence"], "unbroken");

    // 8 — and the counter paints it. A frame is a read: the bytes are the ones step 7 reported on.
    let frame = Run::of(&["ui", &shop, "--state", &dir, "--view", "counter"]);
    assert_eq!(frame.code, ACCEPTED, "stderr said {}", frame.err);
    let lines = frame.out_lines();
    assert_eq!(
        &lines[..4],
        [
            "view counter (list) of shop.unit.product",
            "  Stock on hand",
            "  grid  1 row(s)",
            "   row                  availability",
        ]
    );
    // The row's identity is content-addressed and not this step's subject; the number it carries is.
    assert!(lines[4].ends_with("13"), "got {:?}", lines);
    assert_eq!(
        &lines[5..],
        ["  [Add stock]", "  [Record purchase]", "  1 row(s)"]
    );
    assert_eq!(stock.bytes(), honest, "showing a state does not change it");

    // The two refusals the sequence does not contain, on the same store: a caller who was never granted the
    // command, and a call missing an argument the signature requires. Neither is a write that half happened.
    for (arguments, code, instruction) in [
        (
            vec!["add_stock", "sku=MUG-1", "quantity=5", "--as", "shopper"],
            "UAR012",
            "CAP.CHECK",
        ),
        (
            vec!["add_stock", "sku=MUG-1", "--as", "clerk"],
            "UAR010",
            "SEM.DEMAND",
        ),
    ] {
        let mut argv = vec!["run", &shop];
        argv.extend(arguments);
        argv.extend(["--state", &dir, "--json"]);
        let run = Run::of(&argv);
        assert_eq!(run.code, REJECTED, "{argv:?} was accepted: {:?}", run.out);
        let document = run.document();
        assert_eq!(document["trap"]["code"], code, "{document}");
        assert_eq!(document["trap"]["instruction"], instruction, "{document}");
        assert_eq!(document["memory"]["version"], 3, "{document}");
        assert_eq!(stock.bytes(), honest, "{argv:?} wrote to the log");
    }
}

// --------------------------------------------------------------------------- the walkthrough a reader follows
//
// README §1.3 is a claim about this binary: nine commands, each with its numbers written beside it. Those numbers
// are the only reason the section is worth reading — a walkthrough that has drifted from the build teaches a
// person to distrust the build — so the sequence is asserted whole rather than sampled. `examples/ledger.uar` is
// the document the README prints, checked in so a reader runs the walkthrough instead of retyping it.

#[test]
fn the_readme_walkthrough_runs_command_by_command() {
    let book = ledger();
    let stock = Stock::new("walkthrough");
    let dir = stock.text();

    // 1 — open an account. The body mints the row, fills its name and returns it; nothing here seeds the store.
    let opened = Run::of(&[
        "run",
        &book,
        "open_account",
        "name=Rent",
        "--as",
        "keeper",
        "--state",
        &dir,
        "--json",
    ]);
    assert_eq!(opened.code, ACCEPTED, "stderr said {}", opened.err);
    let rent = opened.document();
    assert_eq!(rent["lifecycle"]["verdict"], "fresh", "{rent}");
    assert_eq!(
        rent["columns"][0]["column"],
        "ledger.field.open_account.out0.name"
    );
    assert_eq!(answers(&rent, 0), ["Rent"], "the body's `return` answered");
    assert_eq!(
        (
            rent["state"]["objects"].as_i64(),
            rent["state"]["links"].as_i64()
        ),
        (Some(1), Some(0))
    );
    assert_eq!(rent["memory"]["version"], 1);
    assert_eq!(
        rent["memory"]["written"]["records"], 2,
        "one create, one set"
    );
    assert_eq!(rent["memory"]["written"]["frame_bytes"], 89, "{rent}");

    // 2 — post an entry. Two records for the row, two for the link, and the account's total moves because the
    // Dependency Engine decided it did — the `because` line the README quotes is the engine's own sentence.
    let posted = Run::of(&[
        "run",
        &book,
        "post_entry",
        "account_name=Rent",
        "memo=flat",
        "amount=1200",
        "--as",
        "keeper",
        "--state",
        &dir,
        "--json",
    ]);
    assert_eq!(posted.code, ACCEPTED, "stderr said {}", posted.err);
    let credit = posted.document();
    assert_eq!(
        answers(&credit, 0),
        ["1200"],
        "`sum(holds.amount)`, read back"
    );
    assert_eq!(credit["memory"]["version"], 2);
    assert_eq!(credit["memory"]["written"]["records"], 4, "{credit}");
    assert_eq!(
        credit["memory"]["written"]["derived"], 1,
        "a derived answer is journalled as a fact about the write, never as a stored cell"
    );
    assert_eq!(credit["memory"]["reactive"]["reached"], 1);
    assert!(
        credit["memory"]["reactive"]["why"][0]
            .as_str()
            .is_some_and(|why| why.starts_with("derived 'ledger.prop.account.balance'")),
        "{}",
        credit["memory"]["reactive"]["why"]
    );
    let log = stock.bytes();

    // 3 — a frame paints the number a different process wrote, and costs the log nothing.
    let painted = Run::of(&["ui", &book, "--state", &dir, "--view", "book"]);
    assert_eq!(painted.code, ACCEPTED, "stderr said {}", painted.err);
    let lines = painted.out_lines();
    assert_eq!(
        &lines[..4],
        [
            "view book (list) of ledger.unit.account",
            "  Accounts",
            "  grid  1 row(s)",
            "   row                  total",
        ]
    );
    // The row's identity is content-addressed and not this step's subject; the total it carries is.
    assert!(lines[4].ends_with("1200"), "got {lines:?}");
    assert_eq!(&lines[5..], ["  [Post entry]", "  1 row(s)"]);
    assert_eq!(stock.bytes(), log, "showing a state does not change it");

    // 4 — the two refusals the README prints. One is the application's rule, one is the caller's standing; both
    // are exit 1, both append nothing, and both leave the state exactly as the frame had painted it.
    for (arguments, code, instruction) in [
        (
            vec![
                "post_entry",
                "account_name=Rent",
                "memo=oops",
                "amount=9999999",
                "--as",
                "keeper",
            ],
            "UAR018",
            "TX.VERIFY",
        ),
        (
            vec![
                "post_entry",
                "account_name=Rent",
                "memo=caps",
                "amount=5",
                "--as",
                "reader",
            ],
            "UAR012",
            "CAP.CHECK",
        ),
    ] {
        let mut argv = vec!["run", &book];
        argv.extend(arguments);
        argv.extend(["--state", &dir, "--json"]);
        let run = Run::of(&argv);
        assert_eq!(run.code, REJECTED, "{argv:?} was accepted: {}", run.out);
        let document = run.document();
        assert_eq!(document["status"], "refused", "{document}");
        assert_eq!(document["trap"]["code"], code, "{document}");
        assert_eq!(document["trap"]["instruction"], instruction, "{document}");
        assert_eq!(
            document["trap"]["location"], "operations.post_entry",
            "{document}"
        );
        assert_eq!(
            document["memory"]["version"], 2,
            "a refusal takes no version: {document}"
        );
        assert_eq!(document["memory"]["written"]["outcome"], "discarded");
        assert_eq!(document["memory"]["written"]["undo_proved"], true);
        assert_eq!(stock.bytes(), log, "{argv:?} wrote to the log");
    }

    // 5 — press the button, which is one session holding the directory across two activations: the operation's
    // write, then the frame painted from the version that commit reached. 1200 less 80 is 1120.
    let pressed = Run::of(&[
        "ui",
        &book,
        "--state",
        &dir,
        "--view",
        "book",
        "--press",
        "post",
        "--arg",
        "account_name=Rent",
        "--arg",
        "memo=power",
        "--arg",
        "amount=-80",
        "--as",
        "keeper",
        "--json",
    ]);
    assert_eq!(pressed.code, ACCEPTED, "stderr said {}", pressed.err);
    let document = pressed.document();
    let press = &document["press"];
    assert_eq!(press["element"], "ledger.element.book.post", "{document}");
    assert_eq!(press["operation"], "ledger.op.post_entry", "{document}");
    assert_eq!(press["status"], "committed", "{press}");
    assert_eq!(
        (press["from"].as_i64(), press["to"].as_i64()),
        (Some(2), Some(3)),
        "one commit, one version: {press}"
    );
    assert_eq!(
        press["records"], 4,
        "the footprint `run` staged above: {press}"
    );
    assert_eq!(press["frame_bytes"], 166, "{press}");
    assert_eq!(
        press["reached"], 1,
        "and it reached the row the frame shows"
    );
    assert_eq!(
        press["invalidated"], 0,
        "a cold process had no cached answer to drop"
    );
    assert_eq!(
        document["frame"]["lines"][2]["rows"][0][2], " 1120",
        "{document}"
    );

    // 6 — the session closed. Every number in the block is the log's, so each is checked against the file, and
    // the file is checked to have grown by appending — a press that rewrote history would be `ui` reaching
    // state by a route of its own.
    let closed = &press["closed"];
    assert_eq!(closed["version"], 3, "{closed}");
    assert_eq!(closed["commits"], 3, "{closed}");
    assert_eq!(
        closed["discarded"], 0,
        "the commit decided every record: {closed}"
    );
    let after = stock.bytes();
    assert_eq!(
        closed["journal_bytes"].as_u64(),
        Some(after.len() as u64),
        "the report states the size of the log the file holds: {closed}"
    );
    assert_eq!(
        &after[..log.len()],
        &log[..],
        "a press appended; it did not rewrite"
    );
    let checkpoint = closed["checkpoint"]
        .as_str()
        .expect("an orderly close names its recovery point");
    assert!(
        Path::new(checkpoint).exists(),
        "the checkpoint the report names is not on disk: {checkpoint}"
    );
    assert_eq!(closed["policy"]["on_abort"], "clone", "{closed}");
    assert_eq!(closed["policy"]["shutdown_required"], Value::Bool(false));
    assert_eq!(
        press["state"]["digest"], closed["digest"],
        "a close and the press beside it disagree about the same state: {closed}"
    );

    // 7 — the next process takes that checkpoint and replays nothing, which is the whole of what closing buys.
    let remembered = Run::of(&["memory", &book, "--state", &dir, "--json"]).document();
    assert_eq!(remembered["status"], "verified", "{remembered}");
    assert_eq!(remembered["lifecycle"]["verdict"], "current");
    assert_eq!(
        (
            remembered["journal"]["version"].as_i64(),
            remembered["journal"]["commits"].as_i64(),
            remembered["journal"]["records"].as_i64(),
            remembered["journal"]["bytes"].as_i64()
        ),
        (Some(3), Some(3), Some(10), Some(469)),
        "{remembered}"
    );
    assert_eq!(remembered["journal"]["sequence"], "unbroken");
    assert_eq!(remembered["recovery"]["checkpoint"], checkpoint);
    assert_eq!(remembered["recovery"]["replayed"], 0, "{remembered}");
    assert_eq!(remembered["state"]["digest"], closed["digest"]);
    let last = remembered["history"][2]["records"]
        .as_array()
        .expect("the third transaction is the press");
    for wanted in [
        "create entry-2",
        "set entry-2.amount = -80",
        "link account-1-holds->entry-2",
    ] {
        assert!(last.contains(&serde_json::json!(wanted)), "{last:?}");
    }

    // 8 — and the store yields only to a confirmation naming its own application. The README's numbers are the
    // same ones: 469 bytes of journal and the one checkpoint the press wrote.
    let misnamed = Run::of(&["erase", "--state", &dir, "--confirm", "shop", "--json"]);
    assert_eq!(misnamed.code, REJECTED, "stderr said {}", misnamed.err);
    let refused = misnamed.document();
    assert_eq!(refused["status"], "not erased", "{refused}");
    assert_eq!(refused["failure"]["code"], "UAR034", "{refused}");
    assert_eq!(
        stock.bytes(),
        after,
        "a name the header contradicts costs no byte"
    );
    let gone = Run::of(&["erase", "--state", &dir, "--confirm", "ledger", "--json"]);
    assert_eq!(gone.code, ACCEPTED, "stderr said {}", gone.err);
    let erased = gone.document();
    assert_eq!(erased["status"], "erased");
    assert_eq!(
        erased["erased"]["app"],
        format!("{:#018x}", app_fingerprint("ledger")),
        "{erased}"
    );
    assert_eq!(erased["erased"]["journal_bytes"].as_u64(), Some(469));
    assert_eq!(erased["erased"]["checkpoints"], 1, "{erased}");
    assert!(!stock.journal().exists(), "the journal is gone");
    assert!(stock.files().is_empty(), "{:?}", stock.files());
}

// --------------------------------------------------------------------------- a key the log remembers
//
// §8C's five idempotency cases live in `tests/transaction.rs`, where a torn tail and two handles on one
// directory are easy to build. What belongs here is the caller's side of the same promise, because a person
// retrying a sale judges replay by what the command prints: the same receipt, a version that did not move, a
// journal of the same bytes, and `uar memory` showing one transaction for the request. The refusals are here
// too, since `--key` is the first flag whose *uselessness* is a command-line mistake rather than an engine
// verdict — a key over a state that dies with the process is a name nobody can look up again.

/// The two commands that put a sellable product on disk: one Mug at 5.00 with twenty of them.
fn shelved(shop: &str, dir: &str) {
    for command in [
        vec![
            "add_product",
            "sku=MUG-1",
            "name=Mug",
            "price=5",
            "--as",
            "owner",
        ],
        vec!["add_stock", "sku=MUG-1", "quantity=20", "--as", "clerk"],
    ] {
        let mut argv = vec!["run", shop];
        argv.extend(command);
        argv.extend(["--state", dir, "--json"]);
        let run = Run::of(&argv);
        assert_eq!(run.code, ACCEPTED, "{argv:?} said {}", run.err);
    }
}

/// `record_purchase` under a key, in JSON mode. The quantity is a parameter because one key given two of them
/// is the collision this build refuses with `UAR055`.
fn sell(shop: &str, dir: &str, key: &str, quantity: i64) -> Run {
    Run::of(&[
        "run",
        shop,
        "record_purchase",
        "reference=ORD-1",
        "sku=MUG-1",
        &format!("quantity={quantity}"),
        "placed_at=2026-12-17T10:00:00Z",
        "--as",
        "clerk",
        "--key",
        key,
        "--state",
        dir,
        "--json",
    ])
}

#[test]
fn a_keyed_request_is_written_once_and_answered_from_the_log_after() {
    let shop = shop();
    let stock = Stock::new("key");
    let dir = stock.text();
    shelved(&shop, &dir);

    // 1 — the call happens. Its key is the frame's first record, so the file says which request made these
    // facts: eleven records of sale, plus the one that names the request.
    let first = sell(&shop, &dir, "R-7", 5);
    assert_eq!(first.code, ACCEPTED, "stderr said {}", first.err);
    let made = first.document();
    assert_eq!(made["status"], "executed");
    assert_eq!(made["replayed"], false);
    assert_eq!(made["key"], "R-7");
    assert_eq!(made["key_journaled"], true, "{made}");
    assert_eq!(answers(&made, 0), ["25.00"]);
    assert_eq!(made["memory"]["version"], 3);
    assert_eq!(made["memory"]["written"]["outcome"], "committed");
    assert_eq!(made["memory"]["written"]["records"], 12, "{made}");
    let after = stock.bytes();

    // 2 — the same request again, and nothing happens. That is the whole point: no activation, so no cost, so
    // no version taken, so the journal is byte-for-byte the file the first call left.
    let repeat = sell(&shop, &dir, "R-7", 5);
    assert_eq!(
        repeat.code, ACCEPTED,
        "an answered request is not a failure"
    );
    let again = repeat.document();
    assert_eq!(again["status"], "replayed", "{again}");
    assert_eq!(again["replayed"], true);
    assert_eq!(again["key"], "R-7");
    assert_eq!(
        again["key_journaled"], true,
        "the key is in the file; this call simply added nothing to it"
    );
    assert_eq!(
        answers(&again, 0),
        answers(&made, 0),
        "the second caller gets the first call's answer"
    );
    assert_eq!(
        again["identity"], made["identity"],
        "and gets it under the same column identity, not as a message about a key"
    );
    assert_eq!(again["cost"]["steps"], 0, "nothing retired: {again}");
    assert_eq!(again["rendered"].as_array().expect("a list").len(), 0);
    assert_eq!(again["memory"]["version"], 3, "a replay takes no version");
    assert_eq!(again["memory"]["commits"], 3);
    assert_eq!(again["memory"]["written"]["outcome"], "replayed");
    assert_eq!(again["memory"]["written"]["key"], "R-7");
    assert_eq!(again["memory"]["written"]["records"], 0);
    assert_eq!(again["memory"]["written"]["reads"], 0);
    assert!(
        again["memory"]["reactive"].is_null(),
        "a call that changed no fact invalidated no derived answer: {again}"
    );
    assert!(
        again["notice"]
            .as_str()
            .is_some_and(|note| note.contains("only its outputs were journaled")),
        "the omission of the repaints is stated: {again}"
    );
    assert_eq!(stock.bytes(), after, "the replay wrote no byte");

    // 3 — text mode says the same thing in the lines a person reads, including the one that admits the receipt
    // is not the whole first report.
    let told = Run::of(&[
        "run",
        &shop,
        "record_purchase",
        "reference=ORD-1",
        "sku=MUG-1",
        "quantity=5",
        "placed_at=2026-12-17T10:00:00Z",
        "--as",
        "clerk",
        "--key",
        "R-7",
        "--state",
        &dir,
    ]);
    assert_eq!(told.code, ACCEPTED, "stderr said {}", told.err);
    let lines = told.out_lines();
    assert!(
        lines[0].starts_with("replayed  record_purchase  on shop"),
        "got {lines:?}"
    );
    assert!(
        lines.iter().any(|line| {
            line == "  key        'R-7' was answered before: the log holds that answer and this call added no byte"
        }),
        "got {lines:?}"
    );
    assert!(
        lines.iter().any(|line| {
            line.starts_with("  written    nothing: the log had already answered 'R-7'")
        }),
        "got {lines:?}"
    );
    assert_eq!(stock.bytes(), after, "and again the file did not move");

    // 4 — `uar memory` confirms the promise from the other side: three transactions, and the keyed request is
    // one of them rather than two. The key is a fact in the log, which is why a cold process can see it.
    let remembered = Run::of(&["memory", &shop, "--state", &dir, "--json"]).document();
    assert_eq!(remembered["status"], "verified");
    assert_eq!(
        remembered["warning"],
        serde_json::Value::Null,
        "{remembered}"
    );
    assert_eq!(
        (
            remembered["journal"]["version"].as_i64(),
            remembered["journal"]["commits"].as_i64(),
            remembered["journal"]["records"].as_i64()
        ),
        (Some(3), Some(3), Some(18)),
        "five records to make the product, one to move its stock, twelve for the sale: {remembered}"
    );
    let sale = remembered["history"][2]["records"]
        .as_array()
        .expect("the sale is the third transaction");
    assert_eq!(
        sale[0], "executed record_purchase as \"R-7\" -> total=25.00",
        "the key leads the frame it stands for: {sale:?}"
    );
    assert!(
        sale.contains(&serde_json::json!("set product-1.stock = 15")),
        "{sale:?}"
    );
}

#[test]
fn one_key_handed_two_requests_is_refused_before_anything_runs() {
    let shop = shop();
    let stock = Stock::new("key-collide");
    let dir = stock.text();
    shelved(&shop, &dir);
    let sold = sell(&shop, &dir, "R-7", 5).document();
    assert_eq!(sold["replayed"], false);
    let after = stock.bytes();

    // The same key, a different quantity. The engine refuses rather than answer a request with another one's
    // receipt, and the report is a refusal — exit 1, the band's own code, no activation and so no cost, no
    // columns and no version taken.
    let twice = sell(&shop, &dir, "R-7", 3);
    assert_eq!(twice.code, REJECTED, "stderr said {}", twice.err);
    let clash = twice.document();
    assert_eq!(clash["status"], "refused");
    assert_eq!(clash["replayed"], false);
    assert_eq!(clash["key_journaled"], false);
    assert_eq!(clash["conflict"]["code"], "UAR055", "{clash}");
    assert_eq!(
        clash["conflict"]["retry"], true,
        "the remedy is a different key"
    );
    assert!(
        clash.get("cost").is_none() && clash.get("columns").is_none(),
        "nothing ran, so there is no call to measure: {clash}"
    );
    assert_eq!(clash["memory"]["version"], 3);
    assert_eq!(clash["memory"]["written"]["outcome"], "refused");
    assert_eq!(clash["memory"]["written"]["records"], 0);
    assert_eq!(stock.bytes(), after, "a refusal is not a partial write");

    // The first request still answers, unchanged, which is the half that makes the refusal safe: the caller
    // who collides keys destroys nothing.
    let stands = sell(&shop, &dir, "R-7", 5).document();
    assert_eq!(stands["replayed"], true);
    assert_eq!(answers(&stands, 0), answers(&sold, 0));
    assert_eq!(stock.bytes(), after);
}

#[test]
fn a_key_is_refused_where_it_could_not_be_kept() {
    let shop = shop();
    let stock = Stock::new("key-refused");
    let dir = stock.text();
    shelved(&shop, &dir);

    // A key is a promise about the *log*, so a run with no directory cannot make it: this is exit 2 rather
    // than a silently unfilled promise, and rather than a durable run the caller did not ask for.
    let ephemeral = Run::of(&[
        "run",
        &shop,
        "record_purchase",
        "reference=ORD-1",
        "sku=MUG-1",
        "quantity=5",
        "placed_at=2026-12-17T10:00:00Z",
        "--as",
        "clerk",
        "--key",
        "R-7",
    ]);
    assert_eq!(ephemeral.code, CANNOT_RUN, "{:?}", ephemeral.out);
    assert!(ephemeral.out.is_empty());
    assert!(
        ephemeral.err.contains(
            "`--key` needs `--state`: only a journaled store can remember that a request was answered"
        ),
        "got {:?}",
        ephemeral.err
    );

    // Whether repeating an effect is one fact or two is the definition's decision, so a key on a command that
    // says twice is two facts is refused instead of honoured.
    let twice = Run::of(&[
        "run",
        &shop,
        "add_stock",
        "sku=MUG-1",
        "quantity=20",
        "--as",
        "clerk",
        "--key",
        "R-1",
        "--state",
        &dir,
    ]);
    assert_eq!(twice.code, CANNOT_RUN, "stderr said {}", twice.err);
    assert!(
        twice
            .err
            .contains("'add_stock' does not declare itself idempotent, so '--key R-1' is refused"),
        "got {:?}",
        twice.err
    );

    // A query has no effect to keep from happening twice, so a key would be a name on nothing.
    let asked = Run::of(&[
        "run",
        &shop,
        "list_products",
        "--as",
        "shopper",
        "--key",
        "R-2",
        "--state",
        &dir,
    ]);
    assert_eq!(asked.code, CANNOT_RUN, "stderr said {}", asked.err);
    assert!(
        asked.err.contains(
            "'list_products' is a query, so '--key R-2' has no effect to keep from happening twice"
        ),
        "got {:?}",
        asked.err
    );

    // And the flag belongs to `run` alone: no other command activates anything, so none can be told to do it
    // once. The refusal is the same sentence shape `--engine` already uses — `--as` has left that list, because a
    // pressed button runs a plan under a capability and so answers to `uar ui --press` as well.
    let memory = Run::of(&["memory", &shop, "--state", &dir, "--key", "R-3"]);
    assert_eq!(memory.code, CANNOT_RUN, "stderr said {}", memory.err);
    assert!(
        memory.err.contains(
            "`--engine`, `--max-steps`, `--max-depth`, `--max-rows`, `--max-impact` and `--key` belong to `uar \
             run`"
        ),
        "got {:?}",
        memory.err
    );

    // None of the four got as far as the log.
    let remembered = Run::of(&["memory", &shop, "--state", &dir, "--json"]).document();
    assert_eq!(remembered["journal"]["commits"], 2, "{remembered}");
}

/// A one-transaction store whose header claims `definition` as the fingerprint of the behaviour that made it.
///
/// The CLI always writes its own fingerprint, so the only way to meet a store that disagrees is to build it the
/// way `uar run --state` would and lie about that one field — which is exactly the situation the warning exists
/// for: an edited operation body, and a directory that remembers the body from before the edit.
fn stamped(rt: &Runtime, stock: &Stock, definition: u64) {
    let mut store = Store::create(
        stock.path(),
        &StoreHeader {
            definition,
            ..header(rt)
        },
    )
    .expect("a store can be initialized under any fingerprint");
    shelve(rt, &mut store, 10);
    store.commit().expect("the shelf is one transaction");
}

#[test]
fn a_store_whose_definition_moved_warns_and_still_answers() {
    let rt = runtime();
    let told = Stock::new("fingerprint-told");
    let quiet = Stock::new("fingerprint-quiet");

    // A store written by a build whose compiled behaviour differs: same application, same schema, same
    // identity scheme — only the definition fingerprint disagrees. `UAR046` is the band's one warning, so the
    // state has to stay open and the report has to say what changed about it.
    stamped(&rt, &told, 0x0f_e5_d1_a2_c3_b4_98_76);
    stamped(&rt, &quiet, 0);

    let warned = Run::of(&[
        "run",
        &shop(),
        "list_products",
        "--as",
        "shopper",
        "--state",
        &told.text(),
        "--json",
    ])
    .document();
    assert_eq!(warned["status"], "executed", "a warning is not a refusal");
    assert_eq!(warned["memory"]["logic_changed"], true, "{warned}");
    let read = Run::of(&["memory", &shop(), "--state", &told.text(), "--json"]).document();
    assert_eq!(read["status"], "verified", "{read}");
    assert_eq!(read["header"]["logic_changed"], true);
    assert_eq!(read["header"]["definition"], "0fe5d1a2c3b49876");
    assert_eq!(read["warning"]["code"], "UAR046");
    assert_eq!(read["warning"]["severity"], "warning");
    assert!(
        read["warning"]["message"]
            .as_str()
            .is_some_and(|said| said.contains("same application, same schema, different behaviour")),
        "{read}"
    );
    // The same sentence in both commands, since a caller who sees it twice must not wonder whether it is the
    // same finding.
    let said = Run::of(&["memory", &shop(), "--state", &told.text()]);
    assert_eq!(said.code, ACCEPTED, "stderr said {}", said.err);
    assert!(
        said.out_lines().iter().any(|line| {
            line.starts_with("  warning    [UAR046] the state was written by a definition")
        }),
        "got {:?}",
        said.out_lines()
    );

    // A store that was never told, and a definition that says nothing about its own fingerprint, agree by
    // silence: warning there would make the field a trap for anyone who has not opted into it.
    let kept = Run::of(&["memory", &shop(), "--state", &quiet.text(), "--json"]).document();
    assert_eq!(kept["status"], "verified", "{kept}");
    assert_eq!(kept["header"]["logic_changed"], false);
    assert_eq!(kept["header"]["definition"], "0000000000000000");
    assert_eq!(kept["warning"], serde_json::Value::Null);
    assert!(
        !Run::of(&["memory", &shop(), "--state", &quiet.text()])
            .out
            .contains("UAR046"),
        "two silences are not a finding"
    );
}

// --------------------------------------------------------------------------- 8F: the one command that destroys

#[test]
fn a_store_yields_only_to_a_confirmation_naming_its_own_application() {
    // §4.6's destructive contract, in three exits: a missing `--confirm` is a mistake in the command (2), a name
    // the header contradicts is the engine refusing (1) and costing no byte, and the right name is the store
    // gone. Built the way a person builds one: two `run`s over a directory, plus a file of their own in it.
    let shop = shop();
    let stock = Stock::new("erase");
    let dir = stock.text();
    for (name, sku) in [("Mug", "M-1"), ("Pot", "P-1")] {
        let made = Run::of(&[
            "run",
            &shop,
            "add_product",
            &format!("name={name}"),
            "price=9.99",
            &format!("sku={sku}"),
            "--as",
            "owner",
            "--state",
            &dir,
            "--json",
        ]);
        assert_eq!(made.code, ACCEPTED, "stderr said {}", made.err);
    }
    let kept = stock.path().join("notes.txt");
    std::fs::write(&kept, b"mine").expect("the directory can hold a person's own file");
    let journal = stock.journal();
    let before = std::fs::read(&journal).expect("and a store this build wrote");

    // A directory this command was not pointed at, and one that does not exist: both refused, neither created.
    let nowhere = stock.path().join("typo");
    let absent = Run::of(&[
        "erase",
        "--state",
        &nowhere.display().to_string(),
        "--confirm",
        "shop",
        "--json",
    ]);
    assert_eq!(
        absent.code, REJECTED,
        "an absent store is not an erased one"
    );
    assert_eq!(absent.document()["failure"]["code"], "UAR030");
    assert!(
        !nowhere.exists(),
        "a command that destroys nothing must not create a directory either"
    );

    // 2 — the confirmation is the command's whole authority, so without it nothing is even attempted.
    let bare = Run::of(&["erase", "--state", &dir]);
    assert_eq!(bare.code, CANNOT_RUN);
    assert!(bare.out.is_empty(), "stdout held {:?}", bare.out);
    assert!(
        bare.err.contains(
            "`erase` needs a store and a confirmation: uar erase --state <dir> --confirm <app>"
        ),
        "got {:?}",
        bare.err
    );
    // A definition file beside it is the same kind of mistake: `erase` reads no document, and the shape of the
    // other commands has no business being accepted here.
    let fussed = Run::of(&["erase", &shop, "--state", &dir, "--confirm", "shop"]);
    assert_eq!(fussed.code, CANNOT_RUN);
    assert!(
        fussed.err.contains("`erase` reads no definition"),
        "got {:?}",
        fussed.err
    );
    // And both refusals cost the store nothing, which is the point of checking the command line first.
    assert_eq!(std::fs::read(&journal).expect("still there"), before);

    // 1 — the command ran and the header said no. The refusal names both sides of the comparison, because the
    // only useful next move is knowing which of the two arguments was wrong.
    let wrong = Run::of(&["erase", "--state", &dir, "--confirm", "crm", "--json"]);
    assert_eq!(wrong.code, REJECTED, "stderr said {}", wrong.err);
    let refused = wrong.document();
    assert_eq!(refused["status"], "not erased");
    assert_eq!(refused["accepted"], false);
    assert_eq!(refused["confirmed"], "crm");
    assert_eq!(refused["failure"]["code"], "UAR034");
    assert!(
        refused["failure"]["message"]
            .as_str()
            .is_some_and(|said| said.contains("crm")),
        "{refused}"
    );
    assert!(
        refused["note"]
            .as_str()
            .is_some_and(|said| said.contains("nothing was deleted")),
        "{refused}"
    );
    assert_eq!(
        std::fs::read(&journal).expect("still there"),
        before,
        "a refused erase left no byte different"
    );
    assert_eq!(
        stock.state(),
        ["notes.txt", "state.uamj"],
        "{:?}",
        stock.files()
    );

    // 0 — the right name, and the store's own files go while the directory and everything else in it stay.
    let gone = Run::of(&["erase", "--state", &dir, "--confirm", "shop", "--json"]);
    assert_eq!(gone.code, ACCEPTED, "stderr said {}", gone.err);
    let erased = gone.document();
    assert_eq!(erased["status"], "erased");
    assert_eq!(erased["accepted"], true);
    assert_eq!(erased["store"], dir);
    // The identity, not a name: this is the comparison the engine actually made, with no definition compiled to
    // supply a string to compare. Minting it the same way here is what proves the path is the canonical one.
    assert_eq!(
        erased["erased"]["app"],
        format!("{:#018x}", app_fingerprint("shop"))
    );
    assert_eq!(erased["erased"]["version"], "0.1.0");
    assert_eq!(
        erased["erased"]["journal_bytes"].as_u64(),
        Some(before.len() as u64),
        "the report states the size of the log it removed"
    );
    assert_eq!(erased["erased"]["checkpoints"], 0, "{erased}");
    assert!(!journal.exists(), "the journal is gone");
    assert_eq!(stock.files(), ["notes.txt"], "{:?}", stock.files());
    assert_eq!(
        std::fs::read_to_string(&kept).expect("and the person's file is where they left it"),
        "mine"
    );

    // `uar memory` then reports no store, from the same directory and the same definition.
    let after = Run::of(&["memory", &shop, "--state", &dir, "--json"]);
    assert_eq!(after.code, REJECTED, "stderr said {}", after.err);
    let empty = after.document();
    assert_eq!(empty["status"], "not believed");
    assert_eq!(empty["failure"]["code"], "UAR030");
    assert_eq!(empty["lifecycle"]["verdict"], "refused");
    // And erasing the same directory twice is a refusal rather than a success reported twice, in text mode as
    // well: a destructive command that says `done` when there was nothing to do is how a person stops reading.
    let twice = Run::of(&["erase", "--state", &dir, "--confirm", "shop"]);
    assert_eq!(twice.code, REJECTED);
    let headline = format!("not erased  '{dir}'");
    assert_eq!(
        twice.out_lines().first().map(String::as_str),
        Some(headline.as_str()),
        "got {:?}",
        twice.out_lines()
    );
    assert!(
        twice.out.contains("holds no store to erase"),
        "got {:?}",
        twice.out_lines()
    );
}

#[test]
fn retention_is_reported_by_the_command_that_applies_it() {
    // `--keep` is `memory`'s one maintenance act, so the report has to show the floor it applied rather than only
    // the files that went. A CLI-built store holds no checkpoints, which is the least flattering case for the
    // report and still has to say something true.
    let shop = shop();
    let stock = Stock::new("keep");
    let dir = stock.text();
    let made = Run::of(&[
        "run",
        &shop,
        "add_product",
        "name=Mug",
        "price=9.99",
        "sku=M-1",
        "--as",
        "owner",
        "--state",
        &dir,
        "--json",
    ]);
    assert_eq!(made.code, ACCEPTED, "stderr said {}", made.err);
    let bytes = stock.bytes().len();

    let told = Run::of(&["memory", &shop, "--state", &dir, "--keep", "0", "--json"]);
    assert_eq!(
        told.code, ACCEPTED,
        "a clamp is not a refusal: {}",
        told.err
    );
    let report = told.document();
    assert_eq!(report["status"], "verified");
    assert_eq!(report["retention"]["status"], "pruned");
    assert_eq!(report["retention"]["asked"], 0);
    assert_eq!(report["retention"]["floor"], 2);
    assert_eq!(report["retention"]["clamped"], true);
    assert_eq!(report["retention"]["kept"], 0);
    assert_eq!(report["retention"]["removed"], 0);
    assert_eq!(
        report["retention"]["believed"],
        serde_json::Value::Null,
        "no checkpoint survives, because the store never had one to keep"
    );
    assert_eq!(
        report["retention"]["journal_bytes"].as_u64(),
        Some(bytes as u64),
        "retention took no byte of the log, which is what makes pruning safe to ask for"
    );
    assert_eq!(report["retention"]["version"], report["journal"]["version"]);

    let said = Run::of(&["memory", &shop, "--state", &dir, "--keep", "0"]);
    assert!(
        said.out
            .contains("  retention  kept 0 checkpoint(s), removed 0 (asked 0; floor 2)"),
        "got {:?}",
        said.out_lines()
    );
    // Asked for nothing, said nothing: the key is present and null, so one document shape covers both.
    let plain = Run::of(&["memory", &shop, "--state", &dir, "--json"]).document();
    assert_eq!(plain["retention"], serde_json::Value::Null);
    assert_eq!(
        stock.bytes().len(),
        bytes,
        "a report that pruned nothing also did not rewrite anything"
    );
}

#[test]
fn the_destructive_options_are_refused_where_they_mean_nothing() {
    // `--confirm` and `--keep` are the two flags that may change a directory, so each belongs to exactly one
    // command and is refused for every other one — an accepted-and-ignored flag at a destructive command is the
    // one mistake a caller cannot see in the report.
    let shop = shop();
    let stock = Stock::new("option-ownership");
    let dir = stock.text();
    let honest = Run::of(&[
        "run",
        &shop,
        "add_product",
        "name=Mug",
        "price=9.99",
        "sku=M-1",
        "--as",
        "owner",
        "--state",
        &dir,
        "--json",
    ]);
    assert_eq!(honest.code, ACCEPTED, "stderr said {}", honest.err);
    let before = stock.bytes();

    for (command, extra) in [
        ("compile", Vec::new()),
        ("dump", Vec::new()),
        ("info", Vec::new()),
        ("image", Vec::new()),
        // The two commands that need a store get one, so that the refusal a caller hears is about the flag and
        // not about the flag this command is missing first.
        ("memory", vec!["--state", &dir]),
        ("ui", vec!["--state", &dir, "--view", "counter"]),
    ] {
        for (flag, value, owner) in [
            ("--confirm", "shop", "`--confirm` belongs to `uar erase`"),
            ("--keep", "3", "`--keep` belongs to `uar memory`"),
        ] {
            // The one command a flag belongs to is the only one that may be given it, which is the whole of the
            // rule: an option accepted and then ignored is the mistake a caller cannot see in the report.
            let belongs = (flag == "--confirm" && command == "erase")
                || (flag == "--keep" && command == "memory");
            if belongs {
                continue;
            }
            let mut args = vec![command, &shop];
            args.extend(extra.iter().copied());
            args.push(flag);
            args.push(value);
            let run = Run::of(&args);
            assert_eq!(
                run.code, CANNOT_RUN,
                "{command} accepted {flag}: {:?}",
                run.err
            );
            assert!(run.out.is_empty(), "{command} printed {:?}", run.out);
            assert!(
                run.err.contains(owner),
                "{command} with {flag} said {:?}",
                run.err
            );
        }
    }
    // `run` may hold neither: no activation destroys a store or prunes a directory.
    let run = Run::of(&[
        "run",
        &shop,
        "list_products",
        "--state",
        &dir,
        "--confirm",
        "shop",
    ]);
    assert_eq!(run.code, CANNOT_RUN);
    assert!(run.err.contains("`--confirm` belongs to `uar erase`"));
    let run = Run::of(&[
        "run",
        &shop,
        "list_products",
        "--state",
        &dir,
        "--keep",
        "3",
    ]);
    assert_eq!(run.code, CANNOT_RUN);
    assert!(run.err.contains("`--keep` belongs to `uar memory`"));
    // `memory` is refused the confirmation and `erase` the retention ask, since neither command does the other's
    // act — and both refusals happen before a byte is touched.
    let run = Run::of(&["memory", &shop, "--state", &dir, "--confirm", "shop"]);
    assert_eq!(run.code, CANNOT_RUN);
    let run = Run::of(&["erase", "--state", &dir, "--confirm", "shop", "--keep", "3"]);
    assert_eq!(run.code, CANNOT_RUN);
    assert_eq!(stock.bytes(), before, "a refused command wrote to the log");

    // A number is a number: `--keep two` is refused for quoting what the caller typed rather than being read as
    // zero, which would have taken every checkpoint it could reach. A leading dash is the other mistake — it is
    // not swallowed as a value at all, so it comes back as an unknown option rather than as a negative count.
    let run = Run::of(&["memory", &shop, "--state", &dir, "--keep", "two"]);
    assert_eq!(run.code, CANNOT_RUN);
    assert!(
        run.err
            .contains("'--keep two' is not a number of checkpoints to keep"),
        "got {:?}",
        run.err
    );
    let run = Run::of(&["memory", &shop, "--state", &dir, "--keep", "-1"]);
    assert_eq!(run.code, CANNOT_RUN);
    assert!(run.err.contains("unknown option '-1'"), "got {:?}", run.err);
    // And a value-taking option with no value at all.
    let run = Run::of(&["erase", "--state", &dir, "--confirm"]);
    assert_eq!(run.code, CANNOT_RUN);
    assert!(
        run.err.contains("'--confirm' was given without a value"),
        "got {:?}",
        run.err
    );
    assert_eq!(
        stock.bytes(),
        before,
        "and the log still holds exactly what it held"
    );
    // A definition the checker refused stops the maintenance as well as the report: `--keep` cannot act on a
    // store whose identities this build is not able to name.
    let rejected = path(&fixture("rejected.uar"));
    let run = Run::of(&[
        "memory", &rejected, "--state", &dir, "--keep", "0", "--json",
    ]);
    assert_eq!(run.code, REJECTED, "stderr said {}", run.err);
    let document = run.document();
    assert_eq!(document["status"], "not audited");
    assert!(
        document.get("retention").is_none(),
        "a store that was never audited reports no pruning: {document}"
    );
    assert_eq!(stock.bytes(), before);
}
