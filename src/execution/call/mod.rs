//! Activation — one whole call, from capability gate to verdict.
//!
//! # Why this file exists separately from the two machines
//!
//! [`interp`] and [`vm`] differ in one thing only: how a
//! value is named. Everything else an activation does — who is allowed to run it, what it may read, what
//! it may write, how deep it may nest, what it hands back — belongs to *one* of the two, not each. Put
//! those rules in a dispatch loop and they get written twice, and twice-written rules are how two engines
//! come to disagree about a business answer. So the engines ask this module for every instruction that
//! touches state, and both get the identical reply.
//!
//! # The frame, not the stack, is the scope
//!
//! An activation carries a [`Focus`]: the instance or edge it stands on. `MEM.LOAD(price)` inside the
//! derivation of `available` means *this* product's price, and no amount of operand encoding can say so —
//! the same program runs against a hundred products. A child frame is therefore built for each nested
//! derivation with a different focus and the same state, meter and report, which is what makes
//! `sum(bought.total)` mean the purchases of the customer being asked about and nobody else's.
//!
//! # Rollback, and what the transaction engine added beside it
//!
//! [`Runtime::invoke`] snapshots the live graph, runs, and restores it if the call trapped. That is a clone and
//! not a write set, and it stays one: `Host` is a trait the engine knows nothing about, and recovering from a
//! panic in a host that cannot be asked to undo its own work needs a copy of what it looked like beforehand. The
//! [`Host`] contract still has no `commit` — the engine is not the coordinator of that protocol (see
//! [`host`](crate::execution::host)).
//!
//! What milestone 5 added is the *other* half, which only the engine can supply: a [`Trace`] of every answer the
//! state gave, carried out on [`Outcome::trace`] and turned into a read set by the transaction engine. A clone
//! makes a failed call leave nothing behind; a read set makes a *successful* one provably still true when it
//! reaches the log. Those are different jobs, and the interpreter is qualified for only the first.
//!
//! # What a plan returns, and what it never will
//!
//! A plan returns its declared outputs as [columns](Outcome::columns). A plan built from a declaration with
//! no body projects one column per output with `MEM.COLUMN`, named by the property it read; a plan built from a
//! body answers them at its `return`, named by the outputs themselves, in declaration order. Either way an
//! activation never returns a raw register, a stack, or an instruction count as if
//! it were data. Engine instructions ([`TX.RECOMPUTE`](crate::execution::Opcode::Recompute),
//! [`TX.VERIFY`](crate::execution::Opcode::Verify),
//! [`UI.RENDER`](crate::execution::Opcode::Render)) produce a *report*, not values: a derivation that was
//! re-evaluated, a rule that held, a binding that must be repainted.
//!
//! # Milestone 6: an activation remembers what it changed
//!
//! Milestone 2 could only ask *which derivation* a write reaches, and [`Frame::recompute`] narrowed the answer
//! by what the call had happened to read. Both halves were wrong in opposite directions: a write no read
//! looked at rebuilt nothing, and a read of a thousand rows rebuilt a thousand answers for a change to one.
//! So an activation's report now carries a *wrote* list — the [`Change`]s this activation performed, at
//! instance granularity — and `TX.RECOMPUTE` asks the [dependency
//! engine](crate::dependency::DependencyGraph::schedule) for the closure of *that*, which names the rows to
//! rebuild and says why each one is in the set. Reads still produce a [`Trace`], because a commit has to be
//! justified by what it knew; writes produce a change set, because invalidation is about what moved. One
//! list is not the other, and the defect this section describes is what happened when they were the same.

use std::panic::{AssertUnwindSafe, catch_unwind};

use crate::Artifact;
use crate::compiler::image::ExecutionImage;
use crate::compiler::image::Instr;
use crate::definition::expression::{BinOp, Func};
use crate::definition::ir::{ApplicationIr, Effect};
use crate::dependency::Observer;
use crate::dependency::cache::Basis;
use crate::dependency::change::Change;
use crate::dependency::schedule::Schedule;
use crate::diagnostic::Loc;
use crate::execution::byte::Program;
use crate::execution::host::{Cached, Focus, Host};
use crate::execution::interp;
use crate::execution::kernel;
use crate::execution::limits::{Limits, Meter};
use crate::execution::regs::Cell;
use crate::execution::trace::Trace;
use crate::execution::trap::{Kind, Trap};
use crate::execution::vm;
use crate::identity::{ObjId, SymbolId};
use crate::value::Value;

mod args;
mod gates;
mod impact;
mod locality;
mod reach;
mod reads;
mod writes;

/// Which machine runs a program.
///
/// Chosen by the deployment, never per call: deciding at run time would make an answer depend on a policy
/// the definition never declared, which is how a runtime acquires a bug that only reproduces on a Tuesday.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Engine {
    /// Walks the image's stack program. The dynamic path: it needs no second artifact, so a definition
    /// being edited is executable the moment it compiles.
    #[default]
    Interpreter,
    /// Runs a [register program](Program) compiled from the same instructions. The stable path.
    Bytecode,
}

impl Engine {
    /// What this machine is called, in one place so that a report, a command line and a log cannot each
    /// invent a spelling of the same choice.
    pub fn name(self) -> &'static str {
        match self {
            Engine::Interpreter => "interpreter",
            Engine::Bytecode => "bytecode",
        }
    }

    /// The other direction, for a caller holding only text. Naming every engine exhaustively is the point:
    /// an engine added to the enum becomes spellable here, and one skipped does not compile.
    pub fn parse(name: &str) -> Option<Engine> {
        match name {
            "interpreter" => Some(Engine::Interpreter),
            "bytecode" => Some(Engine::Bytecode),
            _ => None,
        }
    }
}

/// Who is asking.
///
/// Capability-based, per §I of the architecture: a caller presents the capabilities it holds and the
/// plan's `CAP.CHECK` instruction is the only place they are consulted. Nothing downstream remembers to
/// ask, which is the difference between a gate and a convention.
#[derive(Clone, Debug, Default)]
pub struct Caller {
    capabilities: Vec<SymbolId>,
}

impl Caller {
    /// A caller holding nothing: every gated operation refuses it, including a query.
    pub fn none() -> Self {
        Caller::default()
    }

    pub fn holding(capabilities: impl IntoIterator<Item = SymbolId>) -> Self {
        Caller {
            capabilities: capabilities.into_iter().collect(),
        }
    }

    pub fn holds(&self, capability: SymbolId) -> bool {
        self.capabilities.contains(&capability)
    }
}

/// What one binding shows now, as rows and cells rather than as a sentence.
///
/// Milestone 7 moved the sentence to [`paint`](crate::experience::paint): the engine that evaluated a binding
/// knows *which* rows moved and what each one holds, and nothing about columns, widths or a terminal. Keeping the
/// two apart is what lets the same activation answer a `--json` report, a text line and a laid-out frame without
/// any of them agreeing by accident.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Shows {
    /// The element presents no rows — a heading, a button, an element that declares no binding — so it shows its
    /// label. This is data rather than formatting: the label is what the definition holds.
    Label(String),
    /// One answer for the whole binding, because the binding states one fact about a collection: a table bound to
    /// a unit answers how many rows it has, and running that once per member would say it once per row.
    Single(Cell),
    /// One answer per row, in identity order, each carrying the row it belongs to.
    ///
    /// Empty is an answer. It says *these rows moved nowhere*, which is a different claim from "this element has
    /// no rows" and used to be printed as though it were the same one.
    Rows(Vec<(ObjId, Cell)>),
}

/// One binding the activation repainted, and what it shows now.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Repaint {
    pub element: SymbolId,
    pub shows: Shows,
}

/// What one activation produced.
///
/// Comparable, because the two engines are required to produce one answer: a differential test that compared
/// six fields by hand would silently ignore a seventh, which is where a disagreement would live.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    /// The operation that ran, when a plan did.
    pub operation: Option<SymbolId>,
    /// Its declared outputs, in declaration order: one entry per `MEM.COLUMN` for a plan built from a
    /// declaration with no body, and one per returned name for a plan built from a body.
    pub columns: Vec<(SymbolId, Vec<Value>)>,
    /// The single value the program computed, when it computes one. A plan that returns columns has no
    /// scalar answer, and inventing one would put a plausible number on a receipt that had none.
    pub value: Option<Value>,
    /// Every binding `UI.RENDER` repainted, and what each one shows.
    pub rendered: Vec<Repaint>,
    /// Rules that failed at `warning` severity. They are reported and do **not** fail the call: a
    /// definition decided that when it declared the severity, and the runtime is not allowed to revisit it.
    pub violations: Vec<(SymbolId, String)>,
    /// Derivations re-evaluated and constraints re-verified, for a report that must distinguish "read a
    /// stored value" from "proved this is still true".
    pub recomputed: usize,
    pub verified: usize,
    /// Derived answers the Reactive region handed over instead of a recomputation.
    ///
    /// Counted apart from [`recomputed`](Outcome::recomputed) because the two numbers mean opposite things:
    /// one is work the runtime did, the other is work it did not have to do. A host that caches nothing —
    /// which is every host until the memory engine holds answers — leaves this at zero, and saying so is
    /// more useful than a number a reader cannot tell an answer from a guess.
    pub answered: usize,
    /// What the call cost.
    pub steps: u64,
    pub peak_depth: u32,
    pub rows: u32,
    /// Everything the activation was answered, in order, plus the two transaction markers it retired.
    ///
    /// Additive rather than part of the verdict: the two engines must agree about an answer, and they do — but
    /// the *order* in which facts were met is not an answer, so no comparison of two runs consults it. It is
    /// here so a coordinator can be told what a write set was reasoned from
    /// ([`ReadSet::absorb`](crate::transaction::ReadSet::absorb)) without a second pass over the state.
    pub trace: Vec<Trace>,
}

/// The accumulators an activation shares with every derivation it nests into.
#[derive(Debug, Default)]
struct Report {
    columns: Vec<(SymbolId, Vec<Value>)>,
    rendered: Vec<Repaint>,
    violations: Vec<(SymbolId, String)>,
    /// Which facts this activation changed, deduplicated and in the order they were first written. This is what
    /// `TX.RECOMPUTE` schedules from: a call's read set justifies a commit and its write set decides
    /// invalidation, and the two are not the same list. Edge attributes are absent because no instruction
    /// writes one yet — `MEM.STORE` stands on an instance — so a [`Change::Attribute`] reaches a cache through
    /// the memory engine's records rather than through an activation.
    wrote: Vec<Change>,
    /// The closure of [`wrote`](Self::wrote) as of the last `TX.RECOMPUTE`, with how many changes it was
    /// built from. Kept rather than recomputed per instruction, because the write set is one fact about one
    /// call; rebuilt the moment the set grows, because a plan that writes after a recompute owes the later
    /// instructions a schedule that knows about it.
    scheduled: Option<(usize, Schedule)>,
    /// Derived answers served from the Reactive region rather than computed here.
    answered: usize,
    /// The transcript, shared by every derivation nested in this activation: a conclusion is only defensible if
    /// the facts it was computed from are in the same list.
    reads: Vec<Trace>,
    recomputed: usize,
    verified: usize,
}

/// One running activation, as an engine sees it.
///
/// The engines own *control* — which instruction, which register — and this owns *meaning*: what reading
/// a field costs, what writing one is allowed to touch, how deep a nesting may go.
pub struct Frame<'a> {
    runtime: &'a Runtime,
    state: &'a mut dyn Host,
    meter: &'a mut Meter,
    report: &'a mut Report,
    caller: &'a Caller,
    args: &'a [(SymbolId, Value)],
    /// The writes the operation declared. Anything else is [`EffectDenied`](Kind::EffectDenied).
    effects: &'a [Effect],
    focus: Focus,
    /// What this activation's own named slots hold, in the order they were first bound.
    ///
    /// Execution-owned and transient: a slot is how a body keeps a found row while it creates another, and it
    /// dies with the call. Nothing is ever written to the store from here, which is what
    /// [`Region::Temporary`](crate::memory::Region::Temporary) means.
    locals: Vec<(SymbolId, Cell)>,
    operation: Option<SymbolId>,
    engine: Engine,
    /// Derivation levels above this one. A plain value: returning from the call *is* leaving the level,
    /// so nothing can leak it (see [`Meter::descend`](crate::execution::Meter::descend)).
    depth: u32,
}

impl<'a> Frame<'a> {
    /// Open an activation. What it *is* — the focus, the operation, its arguments and its permission to write
    /// — arrives as the [`Request`] the caller made, so that adding a field to a request cannot silently
    /// become a tenth argument here.
    fn new(
        runtime: &'a Runtime,
        state: &'a mut dyn Host,
        meter: &'a mut Meter,
        report: &'a mut Report,
        caller: &'a Caller,
        request: &'a Request<'a>,
    ) -> Self {
        Frame {
            runtime,
            state,
            meter,
            report,
            caller,
            args: &request.args,
            effects: request.effects,
            focus: request.focus,
            locals: Vec::new(),
            operation: request.operation,
            engine: runtime.engine,
            depth: 0,
        }
    }

    /// The same activation, standing somewhere else: the mechanism every nested derivation runs on.
    fn child<'b>(&'b mut self, focus: Focus, depth: u32) -> Frame<'b> {
        Frame {
            runtime: self.runtime,
            state: &mut *self.state,
            meter: &mut *self.meter,
            report: &mut *self.report,
            caller: self.caller,
            args: &[],
            effects: &[],
            focus,
            locals: Vec::new(),
            operation: None,
            engine: self.engine,
            depth,
        }
    }

    pub fn engine(&self) -> Engine {
        self.engine
    }

    pub fn focus(&self) -> Focus {
        self.focus
    }

    /// Keep one event in the activation's transcript.
    ///
    /// Every read the engine answers goes through here, which is the only reason the list can be trusted to be
    /// complete: a fact the engine forgot to record is a conflict no later transaction will mention, and that
    /// kind of bug is invisible unless the recording and the answering are the same statement.
    fn record(&mut self, event: Trace) {
        self.report.reads.push(event);
    }

    /// Keep one fact this activation changed, in the set `TX.RECOMPUTE` schedules from.
    ///
    /// Recorded beside the write rather than inside the host, because a host does not know what its write
    /// *means*: [`Store`](crate::memory::Store) journals a record and [`LiveState`](crate::execution::LiveState)
    /// mutates a map, and both have to produce one identical [`Delta`](crate::dependency::Delta) for the graph to work from. The
    /// duplicate check is [`Delta::push`](crate::dependency::Delta::push)'s discipline applied one step early, so
    /// a plan that stores the same cell twice still reaches a derivation once.
    fn wrote(&mut self, change: Change) {
        if !self.report.wrote.contains(&change) {
            self.report.wrote.push(change);
        }
    }

    // ---- budget ----

    pub fn spend(&mut self, at: &Loc, op: &'static str) -> Result<(), Trap> {
        self.meter.spend(at, op)
    }

    /// A value either satisfies its declaration or the call fails. The checker proved the expression's
    /// type statically; meeting a disagreement here means live state contradicts the definition.
    ///
    /// It takes the declaration whole rather than its type and bounds separately: every caller had already
    /// looked the property up to check `required`, and a list of four of its fields is a signature that
    /// silently drops the fifth.
    fn check_declared(
        &self,
        field: SymbolId,
        declared: &crate::definition::ir::PropertyIr,
        value: &Value,
        at: &Loc,
        op: &'static str,
    ) -> Result<(), Trap> {
        kernel::fits(&declared.type_, value, at, op).map_err(|mut trap| {
            // The kernel knows the shape and the declaration; only the caller knows which field was being
            // filled, and a runtime error that cannot name it is not actionable.
            trap.detail = format!("'{}': {}", self.runtime.ir.symbol_path(field), trap.detail);
            trap
        })?;
        kernel::bounded(declared.min.as_ref(), declared.max.as_ref(), value, at, op).map_err(
            |mut trap| {
                trap.detail = format!("'{}': {}", self.runtime.ir.symbol_path(field), trap.detail);
                trap
            },
        )
    }

    /// Whether this activation's operation states a body, which is what decides who writes the receipt's
    /// columns: a plan without one answers each output with a `MEM.COLUMN` over the whole granted set, while a
    /// plan with one answers them at its `return`. Both cannot claim the same output, or a caller would read
    /// two entries for one declared fact.
    fn returns_by_body(&self) -> bool {
        self.operation
            .and_then(|id| self.runtime.ir.operation(id))
            .is_some_and(|operation| !operation.body.is_empty())
    }

    /// Run one declaration's program at one focus, on whichever machine this activation is using.
    ///
    /// A derived answer is the one kind of entry the Reactive region may hold, so this is where a cached answer
    /// is met: asked before the program runs, offered after it does. Nothing else in the engine knows a cache
    /// exists — [`Host::answer`] and [`Host::note_answer`] default to "nothing here" for every host that does
    /// not keep one, which is what lets the execution engine stay ignorant of the memory engine.
    pub fn entry(
        &mut self,
        observer: Observer,
        focus: Focus,
        at: &Loc,
        op: &'static str,
    ) -> Result<Cell, Trap> {
        let (code, program) = self.runtime.entry(observer).ok_or_else(|| {
            Trap::new(
                Kind::StaleImage,
                at.clone(),
                op,
                format!(
                    "'{}' ({}) has no compiled entry in this image",
                    self.runtime.ir.symbol_path(observer.symbol()),
                    observer.role()
                ),
            )
        })?;
        let depth = self.meter.descend(self.depth, at, op)?;
        // Only a derivation's answer is cacheable, and only while this activation has changed nothing: a rule's
        // verdict is re-decided and a binding re-painted by their own instructions, and an answer belongs to one
        // instance or one edge — a focus standing on a whole unit owns nothing to hold. The write check is the
        // mirror of the one below that offers the answer back. An entry on file is true of the *acknowledged*
        // state, because that is the half a basis is re-asked of; an activation that has already moved a fact is
        // standing on a state the log has not proved, so it must derive from what it is changing rather than be
        // handed the older answer. Serving here would report a value the call itself has just made false.
        let held = match observer {
            Observer::Derived(_) if self.report.wrote.is_empty() => focus.held(),
            Observer::Derived(_) | Observer::Constraint(_) | Observer::Element(_) => None,
        };
        if let Some(held) = held {
            if let Cached::Served { value, .. } = self.state.answer(observer, held) {
                // Counted as a read the activation made, because it is one: the call reasoned from this value,
                // and a coordinator proving the call still true has to know it was met. The version it was
                // served at stays the store's business — the basis check that justified serving it is theirs.
                self.report.answered += 1;
                self.record(Trace::computed(focus, observer.symbol(), value.clone()));
                return Ok(Cell::Scalar(value));
            }
        }
        // Read before the child is built: the child borrows this frame, and the machine is a property of the
        // deployment rather than of the nesting.
        let engine = self.engine;
        // Where this answer's basis starts in the transcript, and how many answers the cache had served by
        // now. Both are needed, because a basis may record only what the *state* answered: a nested answer
        // handed over from the cache leaves the facts underneath it unrecorded here, and an entry built on
        // such a gap would be an answer that outlives a change it never saw.
        let window = self.report.reads.len();
        let served = self.report.answered;
        let mut child = self.child(focus, depth);
        let cell = match engine {
            Engine::Interpreter => interp::run(&mut child, code),
            Engine::Bytecode => vm::run(&mut child, program),
        }?;
        let answer = held.and_then(|held| cell.scalar().cloned().map(|value| (held, value)));
        match answer {
            // Two refusals to cache, both of them the point. An activation that changed something is standing
            // on a state the log has not acknowledged, so nothing it computed is an answer worth holding — it
            // is true of a state that may still be rolled back, which is the claim
            // [`DEP_ANSWER_UNCOMMITTED`](crate::diagnostic::code::DEP_ANSWER_UNCOMMITTED) exists to refuse.
            // And an answer built with a cached answer inside it is not defensible from the state, because the
            // facts underneath that nested answer were never asked of it.
            Some((held, value))
                if self.report.wrote.is_empty() && self.report.answered == served =>
            {
                let mut basis = Basis::new();
                for part in self.report.reads[window..].iter().filter_map(Trace::basis) {
                    basis.push(part);
                }
                // Whether the host keeps it is the host's decision. A refusal cannot fail this call, because
                // the answer the caller is holding is true either way.
                self.state.note_answer(observer, held, value, basis);
            }
            _ => {}
        }
        Ok(cell)
    }

    // ---- the pure instructions, which the engines reach the kernel through ----

    pub fn binary(&self, op: BinOp, lhs: Value, rhs: Value, at: &Loc) -> Result<Value, Trap> {
        kernel::binary(op, lhs, rhs, at)
    }

    pub fn negate(&self, value: Value, at: &Loc) -> Result<Value, Trap> {
        kernel::negate(value, at, "LOG.NEG")
    }

    pub fn not(&self, value: Value, at: &Loc) -> Result<Value, Trap> {
        kernel::logical_not(value, at, "LOG.NOT")
    }

    pub fn constant(&self, value: &Value) -> Cell {
        Cell::Scalar(value.clone())
    }

    pub fn call(&self, func: Func, args: Vec<Cell>, at: &Loc) -> Result<Cell, Trap> {
        kernel::apply(func, args, at)
    }

    pub fn index(&mut self, base: Cell, position: Value, at: &Loc) -> Result<Cell, Trap> {
        Ok(Cell::Scalar(kernel::index(base, position, at, "LOG.AT")?))
    }
}

/// One application, loaded and runnable.
pub struct Runtime {
    pub ir: ApplicationIr,
    pub image: ExecutionImage,
    /// One register program per entry and per plan, built once when the artifact was loaded. Compiling on
    /// every call would make the VM's advantage disappear, and doing it here means a program the
    /// allocator refuses is a load failure rather than a mid-call surprise.
    entries: Vec<(Observer, Program)>,
    plans: Vec<(SymbolId, Program)>,
    pub engine: Engine,
    pub limits: Limits,
}

impl Runtime {
    /// Load an artifact: check that the image came from this IR, then compile its programs.
    pub fn new(artifact: Artifact) -> Result<Runtime, Trap> {
        let Artifact { ir, image } = artifact;
        if ir.app.id != image.app || ir.app.version != image.version {
            return Err(Trap::new(
                Kind::StaleImage,
                Loc::Whole,
                "LOAD",
                format!(
                    "the image is of {} at {} and the definition is {} at {}",
                    image.app, image.version, ir.app.name, ir.app.version
                ),
            ));
        }
        let mut entries = Vec::with_capacity(image.entries.len());
        for entry in &image.entries {
            entries.push((entry.observer, Program::compile(&entry.code)?));
        }
        let mut plans = Vec::with_capacity(image.plans.len());
        for plan in &image.plans {
            plans.push((plan.operation, Program::compile(&plan.code)?));
        }
        Ok(Runtime {
            ir,
            image,
            entries,
            plans,
            engine: Engine::default(),
            limits: Limits::default(),
        })
    }

    /// Which machine runs, and what it may spend. Both are deployment decisions, made once.
    pub fn configure(mut self, engine: Engine, limits: Limits) -> Self {
        self.engine = engine;
        self.limits = limits;
        self
    }

    pub fn symbol(&self, path: &str) -> Option<SymbolId> {
        self.ir.symbols.lookup(path)
    }

    pub fn capability(&self, name: &str) -> Option<SymbolId> {
        self.ir
            .capabilities
            .iter()
            .find(|capability| &*capability.name == name)
            .map(|capability| capability.id)
    }

    pub fn operation(&self, name: &str) -> Option<SymbolId> {
        self.ir
            .operation_by_name(name)
            .map(|operation| operation.id)
    }

    pub fn unit(&self, name: &str) -> Option<SymbolId> {
        self.ir.unit_by_name(name).map(|unit| unit.id)
    }

    /// A property or attribute by `<unit>.<name>`, which is how a caller names a field it wants to seed.
    pub fn field(&self, path: &str) -> Option<SymbolId> {
        let (unit, name) = path.split_once('.')?;
        if let Some(unit) = self.ir.unit_by_name(unit) {
            return unit.property(name).map(|property| property.id);
        }
        let relation = self.ir.relation_by_name(unit)?;
        relation.attribute(name).map(|attribute| attribute.id)
    }

    pub fn plan_program(&self, operation: SymbolId) -> Option<&Program> {
        self.plans
            .iter()
            .find(|(id, _)| *id == operation)
            .map(|(_, program)| program)
    }

    fn entry(&self, observer: Observer) -> Option<(&[Instr], &Program)> {
        let code = &self.image.entry(observer)?.code;
        let program = &self.entries.iter().find(|(role, _)| *role == observer)?.1;
        Some((code, program))
    }

    fn input(
        &self,
        operation: Option<SymbolId>,
        field: SymbolId,
    ) -> Option<&crate::definition::ir::FieldIr> {
        let id = operation?;
        self.ir
            .operation(id)?
            .inputs
            .iter()
            .find(|input| input.id == field)
    }

    /// The declared **output** a slot name is, when this activation's operation declares one by that identity.
    ///
    /// Only [`Frame::bind`] asks, because a body's `return` is the single case where the name a body chose and
    /// the name the operation declared are the same identity.
    fn output(
        &self,
        operation: Option<SymbolId>,
        field: SymbolId,
    ) -> Option<&crate::definition::ir::FieldIr> {
        let id = operation?;
        self.ir
            .operation(id)?
            .outputs
            .iter()
            .find(|output| output.id == field)
    }

    fn property(
        &self,
        field: SymbolId,
        at: &Loc,
        op: &'static str,
    ) -> Result<&crate::definition::ir::PropertyIr, Trap> {
        self.ir.field(field).ok_or_else(|| {
            // An operation's input is declared and is not a property, and a reader told "does not declare"
            // would hunt for a typo in a name that is spelled correctly. Only the second case is a stale
            // artifact; the first is a plan that confused a supplied argument with a stored cell.
            let argument = self
                .ir
                .operations
                .iter()
                .flat_map(|operation| operation.inputs.iter())
                .any(|input| input.id == field);
            let refusal = if argument {
                format!(
                    "the plan reads '{}' as a field, which it is not: an operation argument is supplied per \
                     call, and no instance holds it",
                    self.ir.symbol_path(field)
                )
            } else {
                format!(
                    "the plan names '{}' as a field, which this definition does not declare",
                    self.ir.symbol_path(field)
                )
            };
            Trap::new(Kind::StaleImage, at.clone(), op, refusal)
        })
    }

    fn relation(
        &self,
        id: SymbolId,
        at: &Loc,
        op: &'static str,
    ) -> Result<&crate::definition::ir::RelationIr, Trap> {
        self.ir.relation(id).ok_or_else(|| {
            Trap::new(
                Kind::StaleImage,
                at.clone(),
                op,
                format!(
                    "the plan names '{}' as a relation, which this definition does not declare",
                    self.ir.symbol_path(id)
                ),
            )
        })
    }

    fn constraint(
        &self,
        id: SymbolId,
        at: &Loc,
    ) -> Result<&crate::definition::ir::ConstraintIr, Trap> {
        self.ir.constraint(id).ok_or_else(|| {
            Trap::new(
                Kind::StaleImage,
                at.clone(),
                "TX.VERIFY",
                format!(
                    "the plan verifies '{}', which this definition does not declare",
                    self.ir.symbol_path(id)
                ),
            )
        })
    }

    /// Run one operation by name.
    ///
    /// The host is generic because the same plan must run against the transient state of a test and against
    /// the journaled state of a real store: what an instruction does to a host is decided by [`Host`], and
    /// pinning a concrete type here would mean the durable path executed different code from the tested one.
    pub fn run<S>(
        &self,
        operation: &str,
        args: &[(&str, Value)],
        state: &mut S,
        caller: &Caller,
    ) -> Result<Outcome, Trap>
    where
        S: Host + Clone,
    {
        let id = self.operation(operation).ok_or_else(|| {
            Trap::new(
                Kind::StaleImage,
                Loc::Whole,
                "CALL",
                format!(
                    "'{}' declares no operation named '{operation}'",
                    self.ir.app.name
                ),
            )
        })?;
        let plan = self.image.plan(id).ok_or_else(|| {
            Trap::new(
                Kind::StaleImage,
                Loc::Whole,
                "CALL",
                format!("'{operation}' has no plan in this image"),
            )
        })?;
        let declared = self
            .ir
            .operation(id)
            .map(|operation| operation.writes.clone())
            .unwrap_or_default();
        // Names become identities here and nowhere else: an argument that cannot be named is refused at the
        // boundary, so no instruction ever has to resolve one.
        let mut bound = Vec::with_capacity(args.len());
        for (name, value) in args {
            let input = self
                .ir
                .operation(id)
                .and_then(|operation| operation.inputs.iter().find(|input| &*input.name == *name))
                .ok_or_else(|| {
                    Trap::new(
                        Kind::ArgumentType,
                        plan.location.clone(),
                        "CALL",
                        format!("'{operation}' takes no argument named '{name}'"),
                    )
                })?;
            bound.push((input.id, value.clone()));
        }
        let request = Request {
            operation: Some(id),
            code: &plan.code,
            program: self.plan_program(id),
            focus: Focus::Whole,
            args: bound,
            effects: &declared,
        };
        let mut outcome = self.invoke(state, caller, &request)?;
        outcome.operation = Some(id);
        Ok(outcome)
    }

    /// One whole activation, with the guarantees a call needs: bounded work, a state that is either fully
    /// changed or untouched, and a panic that cannot end the process.
    pub fn invoke<S>(
        &self,
        state: &mut S,
        caller: &Caller,
        request: &Request,
    ) -> Result<Outcome, Trap>
    where
        S: Host + Clone,
    {
        // A named plan runs the image's program for it. Anything else runs the instructions the caller
        // brought, which is how a test drives an instruction the definition language cannot yet emit — and
        // how a later milestone will run a body that is not a plan.
        let location;
        let code: &[Instr];
        let program: &Program;
        let compiled;
        match request.operation {
            Some(id) => {
                let plan = self.image.plan(id).ok_or_else(|| {
                    Trap::new(
                        Kind::StaleImage,
                        Loc::Whole,
                        "CALL",
                        format!("operation {} has no plan", self.ir.symbol_path(id)),
                    )
                })?;
                location = plan.location.clone();
                code = &plan.code;
                program = self.plan_program(id).ok_or_else(|| {
                    Trap::new(
                        Kind::StaleImage,
                        location.clone(),
                        "CALL",
                        format!(
                            "'{}' was compiled with the artifact and is not in it",
                            self.ir.symbol_path(id)
                        ),
                    )
                })?;
            }
            None => {
                location = Loc::Whole;
                code = request.code;
                program = match request.program {
                    Some(program) => program,
                    None => {
                        compiled = Program::compile(code)?;
                        &compiled
                    }
                };
            }
        }
        // The word at a program counter must be the instruction at that step, or every register the program
        // names belongs to a different value. Checked once per call, because it is cheap and because after
        // that the VM never has to wonder again.
        if program.steps() != code.len() {
            return Err(Trap::new(
                Kind::StaleImage,
                location,
                "CALL",
                format!(
                    "the program holds {} words and the code {} instructions",
                    program.steps(),
                    code.len()
                ),
            ));
        }
        let before = state.clone();
        let mut meter = Meter::new(self.limits);
        let mut report = Report::default();
        let mut frame = Frame::new(self, state, &mut meter, &mut report, caller, request);
        // The last guard, not the first. The engine's own invariants make a panic unreachable from a
        // definition an author can write, but `Host` is a trait: a store added later may have a bug, and
        // one call's defect must not end the process. The snapshot above is what makes resuming safe,
        // which is the reason `panic = "unwind"` is set deliberately in Cargo.toml.
        let ran = catch_unwind(AssertUnwindSafe(|| match frame.engine() {
            Engine::Interpreter => interp::run(&mut frame, code),
            Engine::Bytecode => vm::run(&mut frame, program),
        }));
        let answer = match ran {
            Ok(answer) => answer,
            Err(payload) => {
                *state = before;
                let detail = payload
                    .downcast_ref::<&str>()
                    .map(|text| (*text).to_string())
                    .or_else(|| payload.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "without a message".to_string());
                return Err(Trap::new(
                    Kind::Panic,
                    location,
                    "CALL",
                    format!("the runtime panicked: {detail}"),
                ));
            }
        };
        let cell = match answer {
            Ok(cell) => cell,
            Err(trap) => {
                // Recovery, not reporting: the caller's state is the one the call started with, so a
                // failure midway leaves no partial fact for a later derivation to read.
                *state = before;
                return Err(trap);
            }
        };
        let value = cell.scalar().cloned();
        Ok(Outcome {
            operation: request.operation,
            columns: std::mem::take(&mut report.columns),
            value,
            rendered: std::mem::take(&mut report.rendered),
            violations: std::mem::take(&mut report.violations),
            recomputed: report.recomputed,
            verified: report.verified,
            answered: report.answered,
            steps: meter.steps(),
            peak_depth: meter.peak_depth(),
            rows: meter.rows(),
            trace: std::mem::take(&mut report.reads),
        })
    }
}

/// What the caller supplied and what the activation may touch.
pub struct Request<'a> {
    /// The operation whose plan runs. `None` runs [`Request::code`], which is how a test exercises an
    /// instruction the surface syntax cannot yet emit.
    pub operation: Option<SymbolId>,
    /// The instructions to run when no plan is named. Ignored otherwise, because a plan's code is what the
    /// compiler proved against the dependency graph.
    pub code: &'a [Instr],
    /// Its register form, when the caller already has one. Otherwise the program is compiled for this call.
    pub program: Option<&'a Program>,
    pub focus: Focus,
    pub args: Vec<(SymbolId, Value)>,
    /// The writes the activation is allowed to perform — an operation's declared effects, or a test's.
    pub effects: &'a [Effect],
}

impl Request<'static> {
    /// The empty request, which runs nothing at the whole-unit focus. A starting point for the callers that
    /// only mean to override one field.
    pub fn none() -> Request<'static> {
        Request {
            operation: None,
            code: &[],
            program: None,
            focus: Focus::Whole,
            args: Vec::new(),
            effects: &[],
        }
    }
}
