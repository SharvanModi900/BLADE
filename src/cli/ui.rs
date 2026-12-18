//! `uar ui` — one frame of one view, painted from a directory that already holds a state.
//!
//! # Why a command and not a flag on `run`
//!
//! `run` answers what an activation did, and the `repaint` lines in its report are that call's own news: they say
//! which rows *its* writes reached. This answers the question a person asks instead — what does this view look
//! like now — of a store this process has no intention of changing. Folding the two together would give a call
//! that wrote nothing two meanings and leave the report unable to say which one was asked for. `memory` is the
//! precedent: a second process, reading rather than deciding.
//!
//! # One frame, one process, no keyboard
//!
//! There is no event loop here, no raw mode and no focus that outlives the invocation. The frame is composed once
//! from the definition, the store and the [`Ask`], which makes it deterministic in a way an interactive renderer
//! cannot be: the same three inputs produce the same characters, so a test can assert a whole frame and a script
//! can diff two of them. That is not a shorter route to a real terminal UI, it is the same answer without a
//! second one waiting for input — and [`Region::Experience`](crate::memory::Region::Experience) being `Rebuilt`
//! is the design that promised exactly this, since a selection that survived the process would be derived state
//! on disk.
//!
//! # The frame is painted, never evaluated
//!
//! The activation this command runs is the one the plan already knows how to do: `UI.RENDER` for every element of
//! the view, in declared order, with no write set and no effects, so no `TX.BEGIN` and no `TX.COMMIT`. What comes
//! back is [`Repaint`](crate::execution::Repaint)s, and everything after that belongs to
//! [`experience`](crate::experience): text, widths, the marker column. This file evaluates no expression, formats
//! no cell and lays out no line — it opens a store, asks once, hands the answer to the engine that owns it, and
//! prints what that engine decided.
//!
//! # Two refusals, and where the exit-code line falls
//!
//! Exit `2` is a mistake in the command: a view the definition does not declare, a `--select` that is not a
//! number, a directory holding no store this definition may read. Those are all decidable before anything is
//! painted, and they are answered by [`CliError`] so that stdout stays empty.
//!
//! Exit `1` is a verdict about the application, and it covers two different engines saying no. A binding the
//! machine refused to answer arrives as a [`Trap`](crate::execution::Trap) — possibly carrying a dependency code,
//! because a repaint whose schedule the plan never listed is the Dependency Engine's complaint and not the
//! renderer's. A frame that cannot honour the ask arrives as an
//! [`experience::Error`](crate::experience::Error): `UAR070` when the columns will not fit, `UAR071` when the
//! selected row is not among the rows shown. Both reach the report as one `refusal` object, because a consumer
//! branches on the code and the band and should not have to know which file caught it. Inventing a fifth durability
//! outcome for a layout refusal would undo milestone 6, and inventing a second key for it would undo this one.
//!
//! # Pressing a button
//!
//! `--press <element>` is the one way this command changes a state, and it changes it through a transaction and
//! nothing else: the element is resolved to the command its declaration names, the store is brought up with
//! [`Opening::ACT`](crate::lifecycle::Opening::ACT), and the operation runs inside
//! [`Opened::activate`](crate::lifecycle::Opened::activate) using the same binders `uar run` uses — the same
//! caller, the same argument rules, the same invalidation sweep after a commit. So the chain a press walks
//! (operation → capability → execution → transaction → commit → dependency → experience) is the only chain there
//! is, and a press cannot reach a row except past a guard, a footprint and a journal frame.
//!
//! The frame is then painted from that same store, in this same process, which is what makes the repaint honest:
//! the rows show the version the commit reached, and the derived answers behind them were settled first — a frame
//! painted before the sweep could still show the number the press made untrue. A press whose frame then failed to
//! lay out still reports the press, because the write is durable and a `no frame` must not read as though nothing
//! had happened.
//!
//! A press is also the only session this command holds across more than one activation — the write, then the frame
//! painted from it — so it is the one that ends with
//! [`shutdown`](crate::lifecycle::shutdown::shutdown): what no commit decided discarded, the log verified, and a
//! checkpoint written from the state that verification just proved. It is reported beside the press (`closed …` on
//! stderr, `press.closed` in JSON) and is only ever a *short cut* for the next process: a store nobody closed
//! reopens to the same version as one everybody did, which is the invariant
//! [`lifecycle::shutdown`](mod@crate::lifecycle::shutdown) exists not to disturb. A command that failed to lay its
//! frame out stops there rather than closing — the write is already durable, and a session that ended in the middle
//! is what a crash is, tested from both sides.
//!
//! Three things are refused by name before the store is opened, because they are mistakes in the command and
//! `Opening::ACT` would otherwise initialize a directory for a typo: an element the view does not declare, a word
//! that names a heading or a field rather than a button, and an unknown `--as` or a malformed `--arg`. A button
//! naming a query never reaches this file — the checker refuses such a definition outright
//! ([`OPERATION_OUTPUT_QUERY`](crate::diagnostic::code::OPERATION_OUTPUT_QUERY)), and `ui` paints nothing it
//! refused — so no second refusal is stated here for one, and `--diff` is refused beside `--press` because the
//! diff's promise is that `--state` holds the *earlier* frame.
//!
//! # What it never does
//!
//! Without `--press` it never creates a store, never repairs one and never writes to one. Since milestone 8's 8D
//! phase it never decides what a directory *is* either: the frame comes from
//! [`startup`](crate::lifecycle::startup::startup) asked with
//! [`Opening::READ`](crate::lifecycle::Opening::READ), which is the read-only half of the pairing `uar run
//! --state` uses to initialize and the same decision `uar memory` reaches for the same bytes. A directory with no
//! journal is therefore refused rather than painted as an empty answer, and the verdict — `current`, or the code
//! that refused it — travels in the report beside the frame.
//!
//! The text form prints the frame and nothing else, which is a promise rather than an omission and survives
//! `--press` for exactly that reason: `uar ui … > frame` either holds a frame or holds nothing and a reason beside
//! it. A press's own news goes to stderr in text mode, and into the document's `press` block in JSON, where a
//! consumer that wants the counts, the verdict or the vocabulary is the one asking.

use std::io::Write;
use std::path::Path;

use crate::Artifact;
use crate::cli::run::{Args, bind_caller, bind_inputs, count, settle};
use crate::cli::{CliError, Code, emit, lifecycle_json, snapshot_json, unusable};
use crate::compiler::image::{Instr, Op};
use crate::definition::ir::{ApplicationIr, ViewIr};
use crate::dependency::Observer;
use crate::diagnostic::code;
use crate::diagnostic::{Diagnostic, Loc};
use crate::execution::{Caller, Focus, Host, Request, Runtime};
use crate::experience::{Ask, Diff, Frame, Line, Tree};
use crate::identity::SymbolId;
use crate::lifecycle::{Opened, Opening, shutdown, startup};

/// The frame as the command line spelled it.
///
/// `--select` and `--width` stay text until this file wants them, for the same reason the run budgets do: the
/// message that refuses `--select ten` names the flag the caller typed, and parsing early would lose it.
pub(super) struct View<'a> {
    /// The directory whose committed state the frame is painted from. Required: a frame has no answer without
    /// rows, and an empty in-process state would report `0 row(s)` as the application's.
    pub(super) state: &'a Path,
    /// The view's declared name.
    pub(super) name: &'a str,
    pub(super) select: Option<&'a str>,
    pub(super) width: Option<&'a str>,
    /// A second directory to paint and compare against.
    pub(super) against: Option<&'a Path>,
    /// The element the caller pressed, as typed. `None` paints a state this command will not change, which is
    /// still the ordinary case and the one every milestone-7 assertion is about.
    pub(super) press: Option<&'a str>,
    /// `name=value` for the pressed button's operation, in the order typed. Rejected for a paint: an argument
    /// that binds nothing would be an argument silently dropped.
    pub(super) arguments: Vec<&'a str>,
    /// The capabilities a press runs under. Same rule — meaningful with `press`, a mistake without it.
    pub(super) capabilities: Vec<&'a str>,
}

/// One directory's frame, and what the directory was when it was painted.
///
/// The counts travel with the frame because the report has to say where the rows came from: a frame reading `2
/// row(s)` means something different in a version-9 store and a version-1 one, which is the same distinction
/// `run` draws between a heap and a file.
struct Painted {
    frame: Frame,
    store: String,
    version: u64,
    objects: usize,
    links: usize,
    /// What the Lifecycle Engine decided about the directory this frame came from, in the one block shape every
    /// state-touching command prints. A frame is painted from a store that already exists, so this is a report
    /// and never a decision this file gets to make.
    lifecycle: serde_json::Value,
}

/// Why a directory produced no frame.
enum Stopped {
    /// The command named a directory this definition cannot use — a mistake in the invocation, so it carries the
    /// [`CliError`] rather than a verdict to report.
    Unusable(CliError),
    /// Something with a code and a band refused the paint or the layout. Both engines already render themselves
    /// as a `Diagnostic`, so this file does not restate either one's sentence.
    Refused(Diagnostic),
}

pub(super) fn show(
    json: bool,
    file: &str,
    artifact: Artifact,
    wanted: View<'_>,
    compiled: &[serde_json::Value],
) -> Result<Code, CliError> {
    let runtime = match Runtime::new(artifact) {
        Ok(runtime) => runtime,
        // The image does not match the definition it came from, so no binding can be asked and no frame can be
        // laid out. Nothing was painted, which is the report rather than a refusal of one.
        Err(trap) => {
            if json {
                emit(serde_json::json!({
                    "command": "ui",
                    "file": file,
                    "status": "not painted",
                    "refusal": refusal(&trap.diagnostic()),
                    "diagnostics": compiled,
                }));
            } else {
                let _ = writeln!(std::io::stderr(), "{trap}");
                println!(
                    "no frame  {}  of a definition that will not load",
                    wanted.name
                );
            }
            return Ok(Code::Rejected);
        }
    };
    let ir = &runtime.ir;
    let view = named(json, ir, wanted.name)?;
    // Unreachable in the ordinary sense: the id came out of `ir.views`, which is what `Tree::build` reads.
    let tree =
        Tree::build(ir, view.id).expect("a view the definition declares builds its own tree");

    // Both asks are validated here rather than by the layout because the message belongs to the flag: a frame
    // that defaulted `--select ten` would be showing a row nobody chose.
    let mut ask = Ask::default();
    if let Some(text) = wanted.select {
        ask.select = Some(count(json, "--select", text)?);
    }
    if let Some(text) = wanted.width {
        ask.width = count(json, "--width", text)?;
    }

    // One instruction per declared element, in the order the view declares them, which is the order the frame
    // paints them in. Nothing else: no read of the unit, no recompute, no commit. The elements that bind nothing
    // answer their labels, and the ones that bind a collection answer once for the table.
    let code: Vec<Instr> = tree
        .nodes()
        .iter()
        .map(|node| Instr {
            op: Op::Render(Observer::Element(node.element)),
            at: Loc::Whole,
        })
        .collect();

    // A press answers from a store it changed, so it takes its own path and returns from here: everything below
    // paints a directory this process only reads.
    if let Some(named) = wanted.press {
        let button = resolve(json, ir, &tree, named)?;
        // Bound before the store is opened. `Opening::ACT` initializes an empty directory, and a store created on
        // the way to a mistake in the command is a side effect no caller asked for.
        let caller = bind_caller(json, &runtime, &wanted.capabilities)?;
        let arguments = bind_inputs(
            json,
            &runtime,
            button.plan,
            button.operation,
            &wanted.arguments,
        )?;
        let mut opened = startup(ir, wanted.state, Opening::ACT)
            .map_err(|failure| unusable(json, wanted.state, &failure))?;
        let mut pressed = press(&runtime, button, &caller, &arguments, &mut opened);
        // Text mode keeps its promise: the press is news about the store, so it goes beside the frame rather
        // than into it.
        if !json {
            let _ = writeln!(std::io::stderr(), "{}", pressed.line());
            if let Became::Refused { problem, .. } = &pressed.became {
                let _ = writeln!(std::io::stderr(), "{problem}");
            }
        }
        let painted = match paint_from(&runtime, &tree, &code, &ask, &mut opened) {
            Ok(painted) => painted,
            Err(Stopped::Refused(problem)) => {
                // The write happened whatever the layout decided, and the document says so: a frame that will not
                // fit is not evidence that nothing was written.
                return Ok(no_frame(
                    json,
                    file,
                    &runtime,
                    &tree,
                    Some(&pressed),
                    &problem,
                    compiled,
                ));
            }
            Err(Stopped::Unusable(error)) => return Err(error),
        };
        // The session ends the way the Lifecycle Engine ends one, and only a press has a session to end: this is the
        // command's one directory held across two activations, the write and then the frame read back from it.
        pressed.close(&mut opened);
        if !json {
            // The close is news about the store, like the press line above it, and belongs to neither the frame nor
            // the JSON document's stdout half — text mode prints the frame alone.
            if let Some(line) = pressed.closed() {
                let _ = writeln!(std::io::stderr(), "{line}");
            }
        }
        return Ok(shown(&Report {
            json,
            file,
            runtime: &runtime,
            tree: &tree,
            painted: &painted,
            against: None,
            press: Some(&pressed),
            compiled,
        }));
    }

    let painted = match paint(json, &runtime, &tree, &code, &ask, wanted.state) {
        Ok(painted) => painted,
        Err(Stopped::Unusable(error)) => return Err(error),
        Err(Stopped::Refused(problem)) => {
            return Ok(no_frame(
                json, file, &runtime, &tree, None, &problem, compiled,
            ));
        }
    };
    let against = match wanted.against {
        None => None,
        Some(dir) => {
            let other = match paint(json, &runtime, &tree, &code, &ask, dir) {
                Ok(other) => other,
                Err(Stopped::Unusable(error)) => return Err(error),
                // The second store failing is reported exactly as the first one's would be: the diff is one
                // answer, and half of it is not an answer.
                Err(Stopped::Refused(problem)) => {
                    return Ok(no_frame(
                        json, file, &runtime, &tree, None, &problem, compiled,
                    ));
                }
            };
            // `--state` is the earlier side and `--diff <dir>` the later one, so `+` reads as "what this view
            // became over there" rather than as a second opinion that has to be re-read backwards.
            let diff = painted.frame.diff(&other.frame);
            Some((other, diff))
        }
    };
    Ok(shown(&Report {
        json,
        file,
        runtime: &runtime,
        tree: &tree,
        painted: &painted,
        // Borrowed rather than moved: the diff belongs to this command's answer and the frames to the report,
        // and `shown` reads all three without taking any of them.
        against: against.as_ref().map(|(other, diff)| (other, diff)),
        press: None,
        compiled,
    }))
}

/// What `--press` resolved to: one button of this view, and the command it names.
struct Button<'a> {
    /// Exactly what the caller typed, so every refusal can quote it back rather than a name it never used.
    named: &'a str,
    /// The element's identity path, `view.counter.sell` — the shape the frame's own report uses for an element,
    /// and the reason no separate [`SymbolId`] is carried: a press reports where it came from by path.
    path: &'a str,
    /// The operation the button declares. A press has no other way to reach state.
    plan: SymbolId,
    /// That operation's declared name, which is what the runtime is asked for — the same entry point `uar run`
    /// uses, so a press cannot run a plan the command line could not have named.
    operation: &'a str,
    /// And its identity path, `op.record_purchase`.
    operation_path: &'a str,
}

/// What became of the one write set a press staged.
///
/// Four cases, mirroring the four a commit really has: work reached the log, the operation decided to change
/// nothing, the activation refused, or the log refused a write set the activation had already decided. The last
/// two are reported apart because only one of them ever staged records the store had accepted as true.
enum Became {
    /// The records reached the log as one transaction, under a belief the log agreed it held.
    Committed {
        from: u64,
        to: u64,
        records: usize,
        bytes: usize,
        /// Derived answers the write reached, and how many cached ones the sweep dropped. Reported apart because
        /// the second is the smaller number whenever nothing was cached yet.
        reached: usize,
        invalidated: usize,
        /// One line per scheduled entry, in the Dependency Engine's own words.
        why: Vec<String>,
    },
    /// The command ran and staged nothing. A legitimate outcome — setting a price to the price it already held —
    /// and the reason a press cannot be reported as a commit whenever it did not trap.
    Idle { reads: usize },
    /// The activation decided nothing, or the log refused what it decided. `stage` says which, and `retry` is the
    /// transaction engine's own answer rather than a guess made from its code.
    Refused {
        problem: Diagnostic,
        stage: &'static str,
        retry: bool,
        records: usize,
        /// Set when discarding the staged records could not be proved: the same case `uar run` names on its
        /// `undo` line, and named here for the same reason — a discard nobody proved must not be reported as a
        /// clean one.
        undo: Option<String>,
    },
}

/// What became of the directory once the press had decided and the frame had been read back.
///
/// Two arms and not one, because a close can be refused: a store whose own halves disagree will not be promoted to
/// a checkpoint, and the honest report is *the recovery point you did not get* beside a press whose write is
/// already durable. The commit happened before either arm was reachable, so the close changes no part of the
/// press's own verdict — no exit code rides on it — and a caller who wants to know whether the next process will
/// replay reads this block instead of guessing from a version number.
enum Ended {
    /// Verified, checkpointed, and pruned to the policy the report prints.
    Closed(shutdown::Report),
    /// The close was refused. Reported with the code that refused it, in the same `refusal` shape every other
    /// engine's no uses, because it is that kind of answer and not a mistake in the command.
    Refused(Diagnostic),
}

/// A press, and the directory as the press left it.
struct Pressed<'a> {
    button: Button<'a>,
    became: Became,
    /// Read after the decision, which is what makes a refusal's evidence evidence: the version, the bytes and the
    /// digest a refused press left behind are the ones it found.
    at: At,
    /// How the session ended, once it got that far. `None` is the path that stopped at a frame it could not lay
    /// out, which is the case a checkpoint would have been invented for.
    ended: Option<Ended>,
}

/// The durable facts a press could point at, whatever it decided.
struct At {
    version: u64,
    commits: usize,
    journal_bytes: u64,
    /// `None` when the store cannot produce one, which is reported as an absent digest rather than as a zero that
    /// would look identical to a digest of nothing.
    digest: Option<u64>,
}

impl Pressed<'_> {
    /// The press as one line, in the column layout every state-touching command's detail lines use.
    fn line(&self) -> String {
        let Pressed { button, became, .. } = self;
        let what = match became {
            Became::Committed {
                from,
                to,
                records,
                bytes,
                reached,
                invalidated,
                ..
            } => format!(
                "committed  v{from} → v{to}  {records} record(s), {bytes} byte(s)  {reached} answer(s) reached, \
                 {invalidated} dropped"
            ),
            Became::Idle { reads } => {
                format!("changed nothing  {reads} fact(s) read, no write set")
            }
            Became::Refused {
                problem,
                stage,
                records,
                undo,
                ..
            } => {
                let mut line = format!("refused at {stage}  {}  {problem}", problem.code);
                if *records > 0 {
                    line.push_str(&format!(", {records} record(s) discarded"));
                }
                if let Some(why) = undo {
                    line.push_str(&format!(", unproved: {why}"));
                }
                line
            }
        };
        format!(
            "press  '{}' → {}  {what}",
            button.named, button.operation_path
        )
    }

    /// End the session the way the Lifecycle Engine ends one: drop what no commit decided, verify what the log did
    /// decide, then make the next process's open cheaper.
    ///
    /// Only a press calls this. A paint is one read-only activation and the caller
    /// [`shutdown`](crate::lifecycle::shutdown::shutdown) names as not needing it, so `uar ui` without `--press`
    /// still writes no file at all — and a refused press closes anyway, because the session is the session and the
    /// state a refused write left behind is exactly the one worth a recovery point.
    fn close(&mut self, opened: &mut Opened) {
        self.ended = Some(match shutdown::shutdown(opened.store_mut()) {
            Ok(report) => Ended::Closed(report),
            Err(failure) => Ended::Refused(failure.diagnostic()),
        });
    }

    /// The close as the one line the engine that owns it says it in, or `None` when no session ended here.
    fn closed(&self) -> Option<String> {
        match self.ended.as_ref()? {
            Ended::Closed(report) => Some(report.line()),
            // Named rather than smoothed over: `no checkpoint` is the sentence a reader needs, and the code beside
            // it is the engine's own reason for withholding one.
            Ended::Refused(problem) => Some(format!("not closed   {}  {problem}", problem.code)),
        }
    }

    /// Whether the press ended in a refusal, which is the one outcome that makes this command answer `1`.
    ///
    /// A frame was painted either way — a refusal changes nothing, so the old state is still there to show — and
    /// the exit code is about the ask the caller made, not about the picture.
    fn refused(&self) -> bool {
        matches!(self.became, Became::Refused { .. })
    }

    /// The JSON block. One key for every state-touching command's news about a directory, and the refusal in the
    /// same `refusal` shape a frame failure uses, so a consumer branches on `code` and `band` once.
    fn json(&self) -> serde_json::Value {
        let Pressed {
            button,
            became,
            at,
            ended,
        } = self;
        let state = serde_json::json!({
            "version": at.version,
            "commits": at.commits,
            "journal_bytes": at.journal_bytes,
            "digest": at.digest.map(|digest| format!("{digest:016x}")),
        });
        let closed = match ended.as_ref() {
            None => serde_json::Value::Null,
            Some(Ended::Closed(report)) => serde_json::json!({
                "version": report.version,
                "commits": report.commits,
                "journal_bytes": report.journal_bytes,
                "digest": format!("{:016x}", report.digest),
                "checkpoint": report.checkpoint.as_ref().map(|path| path.display().to_string()),
                "pruned": report.pruned,
                "discarded": report.discarded,
                "policy": snapshot_json(report.policy),
            }),
            Some(Ended::Refused(problem)) => serde_json::json!({ "refusal": refusal(problem) }),
        };
        match became {
            Became::Committed {
                from,
                to,
                records,
                bytes,
                reached,
                invalidated,
                why,
            } => serde_json::json!({
                "element": button.path,
                "operation": button.operation_path,
                "status": "committed",
                "from": from,
                "to": to,
                "records": records,
                "frame_bytes": bytes,
                "reached": reached,
                "invalidated": invalidated,
                "why": why,
                "state": state,
                "closed": closed,
            }),
            Became::Idle { reads } => serde_json::json!({
                "element": button.path,
                "operation": button.operation_path,
                "status": "idle",
                "reads": reads,
                "state": state,
                "closed": closed,
            }),
            Became::Refused {
                problem,
                stage,
                retry,
                records,
                undo,
            } => serde_json::json!({
                "element": button.path,
                "operation": button.operation_path,
                "status": "refused",
                "stage": stage,
                "retry": retry,
                "records": records,
                "undo": undo,
                "refusal": refusal(problem),
                "state": state,
                "closed": closed,
            }),
        }
    }
}

/// The view the caller named, or the ones the definition actually declares.
///
/// Reported here rather than by the tree because only this file knows the name was typed: `no view named 'cart'`
/// is worth answering with the list a caller can pick from, which a `Tree::build` returning `None` cannot say.
fn named<'a>(json: bool, ir: &'a ApplicationIr, name: &str) -> Result<&'a ViewIr, CliError> {
    ir.view_by_name(name).ok_or_else(|| {
        let declared = ir
            .views
            .iter()
            .map(|view| &*view.name)
            .collect::<Vec<_>>()
            .join(", ");
        CliError::new(
            json,
            format!(
                "'{name}' names no view in {}; it declares {declared}",
                ir.app.name
            ),
        )
    })
}

/// No frame, and the one engine that said why.
///
/// The verdict goes on stdout and the problem on stderr, exactly as a refused call does, so that
/// `uar ui … > frame` either holds a frame or holds nothing and a reason beside it.
///
/// A press is reported even here, because a write that reached the log did so before the layout failed: dropping
/// the block would let a refused frame read as though the directory had not been touched.
fn no_frame(
    json: bool,
    file: &str,
    runtime: &Runtime,
    tree: &Tree,
    press: Option<&Pressed<'_>>,
    problem: &Diagnostic,
    compiled: &[serde_json::Value],
) -> Code {
    let ir = &runtime.ir;
    if json {
        emit(serde_json::json!({
            "command": "ui",
            "file": file,
            "app": ir.app.name,
            "version": ir.app.version.to_string(),
            "status": "refused",
            "view": {
                "identity": ir.symbol_path(tree.view),
                "name": tree.name,
                "kind": tree.kind.as_str(),
                "unit": ir.symbol_path(tree.unit),
            },
            "frame": serde_json::Value::Null,
            "press": press.map(Pressed::json),
            "diff": serde_json::Value::Null,
            // The store came up: whatever refused this frame refused the paint or the layout, and saying so with
            // a `null` keeps a consumer from reading every `no frame` as a directory problem.
            "lifecycle": serde_json::Value::Null,
            "refusal": refusal(problem),
            "diagnostics": compiled,
        }));
        return Code::Rejected;
    }
    let _ = writeln!(std::io::stderr(), "{problem}");
    println!(
        "no frame  {}  on {} {}",
        tree.name, ir.app.name, ir.app.version
    );
    Code::Rejected
}

/// Paint one directory: bring it up read-only, ask the machine once, lay the answer out.
fn paint(
    json: bool,
    runtime: &Runtime,
    tree: &Tree,
    code: &[Instr],
    ask: &Ask,
    dir: &Path,
) -> Result<Painted, Stopped> {
    // `Opening::READ` and not `Opening::ACT`: this command reports a state and has no business making one. The
    // verdict, the header check and the schema authorisation are the Lifecycle Engine's, in the one order `run`
    // and `memory` use — a frame of a store `memory` would refuse is the disagreement this engine exists to
    // prevent, and it is now structurally unavailable from here.
    let mut opened = startup(&runtime.ir, dir, Opening::READ)
        .map_err(|failure| Stopped::Unusable(unusable(json, dir, &failure)))?;
    paint_from(runtime, tree, code, ask, &mut opened)
}

/// Ask the machine once and lay the answer out, over whatever this handle's store currently holds.
///
/// Split from [`paint`] because a press paints from the store it just committed to rather than from a second
/// handle on the same directory: one process, one view of the log, and no frame that could have read a version
/// the press did not write.
fn paint_from(
    runtime: &Runtime,
    tree: &Tree,
    code: &[Instr],
    ask: &Ask,
    opened: &mut Opened,
) -> Result<Painted, Stopped> {
    let ir = &runtime.ir;
    let request = Request {
        operation: None,
        code,
        program: None,
        focus: Focus::Whole,
        args: Vec::new(),
        // A paint reads. `effects` gates writes only, so an empty list here is the promise that a frame cannot
        // change the state it is showing — and `tests/experience.rs` is what keeps that promise honest.
        effects: &[],
    };
    let outcome = runtime
        .invoke(opened.store_mut(), &Caller::none(), &request)
        .map_err(|trap| Stopped::Refused(trap.diagnostic()))?;

    // The unit's membership is asked of the *committed* half, which is what the report counts: with no write set
    // the two halves are one state anyway, and a frame that read the staging area would be able to show a fact
    // this process never committed.
    let rows = opened.store().state().members(tree.unit);
    let frame = Frame::compose(ir, tree, &outcome.rendered, &rows, ask)
        .map_err(|error| Stopped::Refused(error.diagnostic()))?;
    Ok(Painted {
        frame,
        store: opened.store().dir().display().to_string(),
        version: opened.version(),
        objects: opened.store().state().objects(),
        links: opened.store().state().links(),
        lifecycle: lifecycle_json(opened.word(), opened.snapshot()),
    })
}

/// The element `--press` named, resolved within this view and refused by name if it is not a button.
///
/// The name matches two ways on purpose: by the tail of the identity path, which is what a frame's column and the
/// `--json` element print, and by the whole path, which is what `uar dump` prints. A caller who copied either
/// reaches the same element, and a caller who copied neither hears the list they could have copied from.
fn resolve<'a>(
    json: bool,
    ir: &'a ApplicationIr,
    tree: &Tree,
    named: &'a str,
) -> Result<Button<'a>, CliError> {
    // Collected before anything is matched, so that a refusal lists every button of the view rather than the ones
    // that happened to be declared before the element the caller named.
    let mut declared = Vec::new();
    for node in tree.nodes() {
        let path = ir.symbol_path(node.element);
        declared.push((node, path, path.rsplit('.').next().unwrap_or(path)));
    }
    let Some((node, path, _)) = declared
        .iter()
        .find(|(_, path, tail)| *tail == named || *path == named)
    else {
        let words = declared
            .iter()
            .map(|(_, _, tail)| *tail)
            .collect::<Vec<_>>()
            .join(", ");
        return Err(CliError::new(
            json,
            format!(
                "'{named}' names no element of '{}'; it declares {words}",
                tree.name
            ),
        ));
    };
    let buttons = declared
        .iter()
        .filter(|(node, _, _)| node.invokes())
        .map(|(_, _, tail)| *tail)
        .collect::<Vec<_>>();
    if !node.invokes() {
        let which = if buttons.is_empty() {
            format!("'{}' declares no button", tree.name)
        } else {
            format!("press {} instead", buttons.join(" or "))
        };
        return Err(CliError::new(
            json,
            format!(
                "'{named}' is a {} of '{}' and not a button; {}",
                node.kind.as_str(),
                tree.name,
                which
            ),
        ));
    }
    // Neither expectation is reachable through a definition the checker accepted: a button naming no operation is
    // `VIEW_BIND_UNRESOLVED`, a name it cannot resolve is `UNKNOWN_OPERATION`, and `ui` is given no artifact for
    // a definition that carried either. Saying so beats inventing a third refusal this command would own.
    let plan = ir
        .element(node.element)
        .and_then(|(_, element)| element.operation)
        .expect("an accepted definition gives every button an operation");
    let operation = ir
        .operation(plan)
        .expect("an accepted definition resolves a button's operation");
    Ok(Button {
        named,
        path,
        plan,
        operation: &operation.name,
        operation_path: ir.symbol_path(plan),
    })
}

/// Run one button's operation through the same bracket `uar run` uses, and say what the log made of it.
///
/// No policy is spelled a second time here: the caller, the arguments and the invalidation sweep are `run`'s
/// functions, the bracket is the Lifecycle Engine's, and the only thing this file decides is which of the four
/// outcomes to report. A trap and a refused commit are kept apart because one of them staged records the store had
/// accepted as true, and a report that merged the two would say *nothing happened* about a call that decided
/// something.
fn press<'a>(
    runtime: &Runtime,
    button: Button<'a>,
    caller: &Caller,
    arguments: &Args<'_>,
    opened: &mut Opened,
) -> Pressed<'a> {
    let from = opened.version();
    let became = {
        let mut window = opened.activate();
        match runtime.run(button.operation, arguments, window.store_mut(), caller) {
            Ok(outcome) => {
                window.absorb(&outcome.trace);
                let staged = window.staged();
                if staged == 0 {
                    Became::Idle {
                        reads: window.reads(),
                    }
                } else {
                    match window.commit() {
                        Ok(receipt) if receipt.wrote() => {
                            // Swept before the frame is painted, from the same schedule `run` would have used,
                            // so the rows below cannot show an answer the write made untrue.
                            let (reached, invalidated, why) =
                                settle(runtime, window.store_mut(), &receipt);
                            Became::Committed {
                                from,
                                to: receipt.version,
                                records: receipt.records,
                                bytes: receipt.frame_bytes,
                                reached,
                                invalidated,
                                why,
                            }
                        }
                        // Unreachable through `Store::commit_as`, which refuses an empty write set, and still
                        // answered as `run` answers it: a commit that appended no frame changed nothing.
                        Ok(_) => Became::Idle {
                            reads: window.reads(),
                        },
                        Err(failure) => {
                            let retry = failure.is_caller_fault();
                            let problem = failure.diagnostic();
                            let undo = window
                                .rollback()
                                .err()
                                .map(|error| error.diagnostic().message);
                            Became::Refused {
                                problem,
                                stage: "commit",
                                retry,
                                records: staged,
                                undo,
                            }
                        }
                    }
                }
            }
            Err(trap) => {
                // `invoke` restored the store before returning, so the records staged here are exactly the ones
                // the failed activation had prepared and the log has never seen.
                let records = window.staged();
                let problem = trap.diagnostic();
                let undo = window
                    .rollback()
                    .err()
                    .map(|error| error.diagnostic().message);
                Became::Refused {
                    problem,
                    stage: "activation",
                    // Repeating this command cannot help: what refused it is a fact about the ask, such as a
                    // capability the caller did not present. Only a commit refusal is a race worth retrying.
                    retry: false,
                    records,
                    undo,
                }
            }
        }
    };
    // Read after the decision, which is what makes a refusal's numbers evidence rather than an assertion: these
    // are the bytes the directory holds now that the press did not change them.
    let store = opened.store();
    let at = At {
        version: store.version(),
        commits: store.commits(),
        journal_bytes: store.journal_bytes(),
        digest: store.digest().ok(),
    };
    Pressed {
        button,
        became,
        at,
        // Not yet: the session closes once the frame has been read back from the store, which is the caller's
        // decision in `show` rather than one this function can make.
        ended: None,
    }
}

/// What one frame's answer is made of.
///
/// Bundled rather than passed as eight arguments because `uar ui` gives one report and not eight facts: the
/// picture on stdout, and beside it only what the caller asked for — a diff for a second directory, a press block
/// for a button. Every field is a borrow, so bundling costs the command nothing it did not already pay.
struct Report<'a> {
    json: bool,
    file: &'a str,
    runtime: &'a Runtime,
    tree: &'a Tree,
    painted: &'a Painted,
    /// The second frame and the difference between the two, for `--diff <dir>`.
    against: Option<(&'a Painted, &'a Diff)>,
    /// What `--press` did — the only part of this answer that wrote to a store.
    press: Option<&'a Pressed<'a>>,
    /// The definition's diagnostics, so an answer can state that nothing was wrong with the file it came from.
    compiled: &'a [serde_json::Value],
}

/// The answer: the frame on stdout, and the diff of a second one if a second directory was named.
fn shown(answer: &Report<'_>) -> Code {
    let Report {
        json,
        file,
        runtime,
        tree,
        painted,
        against,
        press,
        compiled,
    } = *answer;
    let ir = &runtime.ir;
    // The frame and the press are two answers, and each gets its own status: a document reading `framed` says the
    // picture is there, and the block beside it says whether the write the caller asked for happened. A refusal
    // therefore exits `1` with a whole frame on its way out, which is the same contract `uar memory --keep` was
    // given in 8F — the store is fine, the ask is not.
    let refused = press.is_some_and(|pressed| pressed.refused());
    if json {
        emit(serde_json::json!({
            "command": "ui",
            "file": file,
            "app": ir.app.name,
            "version": ir.app.version.to_string(),
            "status": "framed",
            "view": {
                "identity": ir.symbol_path(tree.view),
                "name": tree.name,
                "kind": tree.kind.as_str(),
                "unit": ir.symbol_path(tree.unit),
            },
            "frame": frame_json(&painted.frame),
            "press": press.map(Pressed::json),
            "lifecycle": painted.lifecycle.clone(),
            "state": {
                "store": painted.store,
                "version": painted.version,
                "objects": painted.objects,
                "links": painted.links,
            },
            "diff": against.map(|(other, diff)| diff_json(other, diff)),
            "refusal": serde_json::Value::Null,
            "diagnostics": compiled,
        }));
        return match against {
            Some((_, diff)) if !diff.is_empty() => Code::Rejected,
            _ if refused => Code::Rejected,
            _ => Code::Ok,
        };
    }
    println!("{}", painted.frame.text());
    let Some((_, diff)) = against else {
        return if refused { Code::Rejected } else { Code::Ok };
    };
    // `-` then `+`, changed lines first and only then the lines one frame has and the other does not: the order a
    // reader scanning a frame's columns wants, and deterministic, which a hash-ordered diff would not be.
    for (before, after) in &diff.changed {
        println!("- {before}");
        println!("+ {after}");
    }
    for removed in &diff.removed {
        println!("- {removed}");
    }
    for added in &diff.added {
        println!("+ {added}");
    }
    println!("  {} line(s) unchanged", diff.same);
    // A press and a `--diff` cannot both be asked for, which is why this tail reads only the diff: the command
    // line refuses the pair, so there is no press to fold into the answer from here.
    if diff.is_empty() {
        Code::Ok
    } else {
        Code::Rejected
    }
}

/// A frame as data. The lines keep their structure — a table is not a string with pipes in it — because the
/// consumer this document exists for is an editor or a reasoning layer, and one that re-parsed the text would be
/// re-implementing the layout in order to undo it.
fn frame_json(frame: &Frame) -> serde_json::Value {
    serde_json::json!({
        "lines": frame.lines().iter().map(line_json).collect::<Vec<_>>(),
        "columns": frame
            .columns()
            .iter()
            .map(|column| serde_json::json!({
                "label": column.label,
                "width": column.width,
            }))
            .collect::<Vec<_>>(),
        "shown": frame.shown,
        "total": frame.total,
    })
}

fn line_json(line: &Line) -> serde_json::Value {
    match line {
        Line::Heading(text) => serde_json::json!({ "kind": "heading", "text": text }),
        Line::Action(text) => serde_json::json!({ "kind": "action", "text": text }),
        Line::Note(text) => serde_json::json!({ "kind": "note", "text": text }),
        Line::Table { headers, rows } => serde_json::json!({
            "kind": "table",
            "headers": headers,
            "rows": rows,
        }),
        Line::Fields(fields) => serde_json::json!({
            "kind": "fields",
            "fields": fields
                .iter()
                .map(|(label, value)| serde_json::json!({ "label": label, "value": value }))
                .collect::<Vec<_>>(),
        }),
    }
}

fn diff_json(other: &Painted, diff: &Diff) -> serde_json::Value {
    serde_json::json!({
        "store": other.store,
        // The second directory gets its own verdict, because a diff of two stores is one answer about two
        // directories: `--state` and `--diff` may disagree about whether they are current, and a reader
        // comparing frames needs to know that one of them was not.
        "lifecycle": other.lifecycle.clone(),
        "changed": diff
            .changed
            .iter()
            .map(|(before, after)| serde_json::json!({ "before": before, "after": after }))
            .collect::<Vec<_>>(),
        "added": diff.added,
        "removed": diff.removed,
        "same": diff.same,
        "identical": diff.is_empty(),
    })
}

/// One refusal, in the shape both engines' diagnostics already have.
///
/// `band` is spelled out rather than left to a reader who would have to know that `UAR07x` is the renderer's: a
/// script that reports "the UI failed" for a dependency refusal is worse than one that reports nothing.
fn refusal(diagnostic: &Diagnostic) -> serde_json::Value {
    serde_json::json!({
        "code": diagnostic.code,
        "band": band(diagnostic.code),
        "location": diagnostic.location.to_string(),
        "message": diagnostic.message,
        "hint": diagnostic.hint,
    })
}

/// Which runtime engine owns a code, by looking it up in the lists that make the bands rather than by reading a
/// prefix: `UAR036` is the memory engine's and `UAR016` is the execution engine's, and no amount of truncating
/// tells them apart.
fn band(code: &str) -> &'static str {
    for (owner, owned) in [
        ("execution", code::EXECUTION),
        ("memory", code::MEMORY),
        ("transaction", code::TRANSACTION),
        ("dependency", code::DEPENDENCY),
        ("experience", code::EXPERIENCE),
        ("lifecycle", code::LIFECYCLE),
    ] {
        if owned.contains(&code) {
            return owner;
        }
    }
    // Every trap the runtime raises carries a code from one of the six lists above, and every frame refusal
    // carries one from `EXPERIENCE`, so this arm belongs to a compiler code — which reaches a report through
    // `diagnostics` and never as a refusal. Naming the band anyway is what keeps a future code from silently
    // reporting no owner.
    "definition"
}
