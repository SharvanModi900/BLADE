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
use crate::definition::ir::{ApplicationIr, Cardinality, Effect, FieldOwner, OnDelete, Severity};
use crate::dependency::Observer;
use crate::dependency::cache::Basis;
use crate::dependency::change::{Change, Delta};
use crate::dependency::schedule::{Reach, Refusal, Schedule, Subjects};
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
    /// mutates a map, and both have to produce one identical [`Delta`] for the graph to work from. The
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

    // ---- the arguments the caller supplied ----

    /// `MEM.ARG` — the value supplied for one declared input, or absence for one that was not.
    ///
    /// Cannot fail, and says so in its type: an argument the plan names but the caller did not supply is
    /// `Value::Missing`, which is the fact the plan has to be able to reason about. The instruction that
    /// turns absence into a failure is `SEM.DEMAND`, and it is in the program because the declaration said
    /// the argument was required.
    pub fn argument(&self, field: SymbolId) -> Cell {
        let value = self
            .args
            .iter()
            .find(|(id, _)| *id == field)
            .map(|(_, value)| value.clone())
            .unwrap_or(Value::Missing);
        Cell::Scalar(value)
    }

    /// `SEM.DEMAND` — a required argument must be present. Absence is never filled in.
    pub fn demand(&self, field: SymbolId, value: &Value, at: &Loc) -> Result<(), Trap> {
        if value.is_missing() {
            return Err(Trap::new(
                Kind::ArgumentMissing,
                at.clone(),
                "SEM.DEMAND",
                format!(
                    "'{}' is required and was not supplied",
                    self.argument_name(field)
                ),
            ));
        }
        Ok(())
    }

    /// `SEM.MATCH` — a supplied argument must be assignable to what the signature declared.
    pub fn sign(&self, field: SymbolId, value: &Value, at: &Loc) -> Result<(), Trap> {
        let input = self.runtime.input(self.operation, field).ok_or_else(|| {
            Trap::new(
                Kind::StaleImage,
                at.clone(),
                "SEM.MATCH",
                format!(
                    "the plan asserts an argument '{}' that this definition does not declare",
                    self.argument_name(field)
                ),
            )
        })?;
        let declared = input.type_.clone();
        if value.is_missing() {
            // An absent optional argument satisfies the declaration; absence is the third state the type
            // exists to allow, and `Type::assigns` refuses it only because storage must never hold one.
            if declared.is_optional() {
                return Ok(());
            }
            return Err(Trap::new(
                Kind::ArgumentMissing,
                at.clone(),
                "SEM.MATCH",
                format!("'{}' has no value to check", self.argument_name(field)),
            ));
        }
        if !declared.assigns(value) {
            return Err(Trap::new(
                Kind::ArgumentType,
                at.clone(),
                "SEM.MATCH",
                format!(
                    "'{}' is declared {} and was given {}",
                    self.argument_name(field),
                    declared.label(),
                    value.tag().label()
                ),
            ));
        }
        // The type is half of what a signature declares. `min` and `max` are the other half, and refusing an
        // argument outside them here is what makes the bound a rule rather than a comment — an author who
        // also wrote a precondition over the same argument gets the argument check first, which names the
        // parameter instead of an expression.
        if let Err(mut trap) = kernel::bounded(
            input.min.as_ref(),
            input.max.as_ref(),
            value,
            at,
            "SEM.MATCH",
        ) {
            // The kernel reports a range breach as an invariant the state broke. For an argument it is the
            // caller who is wrong, and a code that sends them looking for bad data costs an incident:
            // `UAR011` says re-supply the argument, which is the only action available.
            trap.kind = Kind::ArgumentType;
            trap.detail = format!("argument '{}': {}", self.argument_name(field), trap.detail);
            return Err(trap);
        }
        Ok(())
    }

    fn argument_name(&self, field: SymbolId) -> String {
        self.runtime
            .input(self.operation, field)
            .map(|input| (*input.name).to_string())
            .unwrap_or_else(|| self.runtime.ir.symbol_path(field).to_string())
    }

    /// `ID.PIN` — assert that the concept this plan was compiled against is still declared.
    ///
    /// This is the whole of what identity pinning can mean at run time, and it is the reason the operand is
    /// an identity rather than a name: a plan that names a concept the definition no longer declares is
    /// refused at its first instruction instead of running with that slot filled by whatever came after.
    /// Renaming something is exactly that case, because a rename changes the fingerprint.
    pub fn pin(&self, concept: SymbolId, at: &Loc) -> Result<(), Trap> {
        if self.runtime.ir.symbols.is_declared(concept) {
            return Ok(());
        }
        Err(Trap::new(
            Kind::StaleImage,
            at.clone(),
            "ID.PIN",
            format!(
                "the plan pins '{}' ({}), which the loaded definition does not declare",
                self.runtime.ir.symbol_path(concept),
                concept
            ),
        ))
    }

    // ---- reads ----

    /// `MEM.LOAD` — one field of the instance this frame stands on.
    ///
    /// A derived property has no stored cell, so reading it *evaluates* it. That is not an optimisation
    /// the engine may skip: the shop's `available` says two rules cannot disagree with it because there is
    /// nothing to disagree about, and that claim is only true if nothing ever writes it.
    pub fn load(&mut self, field: SymbolId, at: &Loc) -> Result<Cell, Trap> {
        let property = self.runtime.property(field, at, "MEM.LOAD")?;
        if property.derived.is_some() {
            let cell = self.entry(Observer::Derived(field), self.focus, at, "MEM.LOAD")?;
            let value = match cell {
                Cell::Scalar(value) => value,
                other => {
                    return Err(Trap::new(
                        Kind::TypeMismatch,
                        at.clone(),
                        "MEM.LOAD",
                        format!(
                            "'{}' derives to {} rather than a value",
                            self.runtime.ir.symbol_path(field),
                            other.shape()
                        ),
                    ));
                }
            };
            self.record(Trace::computed(self.focus, field, value.clone()));
            self.check_declared(field, property, &value, at, "MEM.LOAD")?;
            return Ok(Cell::Scalar(value));
        }
        let mut value = self.read(field, at, "MEM.LOAD")?;
        if value.is_missing() && property.required {
            // A required property with a declared default is never absent: `default` is the author saying
            // what the fact costs before anyone writes it. The memory engine will apply it on creation;
            // until then the read is where the declaration is honoured.
            if let Some(default) = property.default.clone() {
                value = default;
            }
        }
        if !value.is_missing() {
            self.check_declared(field, property, &value, at, "MEM.LOAD")?;
        }
        Ok(Cell::Scalar(value))
    }

    /// `MEM.EDGE` — one attribute of the edge this frame stands on.
    pub fn edge(&mut self, field: SymbolId, at: &Loc) -> Result<Cell, Trap> {
        let property = self.runtime.property(field, at, "MEM.EDGE")?;
        let value = self.read(field, at, "MEM.EDGE")?;
        if value.is_missing() && property.required && property.default.is_some() {
            return Ok(Cell::Scalar(property.default.clone().unwrap()));
        }
        if !value.is_missing() {
            self.check_declared(field, property, &value, at, "MEM.EDGE")?;
        }
        Ok(Cell::Scalar(value))
    }

    /// One answer from the state graph, with the two refusals kept apart.
    fn read(&mut self, field: SymbolId, at: &Loc, op: &'static str) -> Result<Value, Trap> {
        self.owns(field, at, op)?;
        let answer = self.state.field(self.focus, field);
        // Recorded before the refusal is built, because the refusal *is* the fact: an activation that learned
        // the state could not answer this cell reasoned from exactly that, and a later writer that made the
        // cell answerable has contradicted it.
        self.record(Trace::field(self.focus, field, answer.clone()));
        answer.ok_or_else(|| {
            Trap::new(
                Kind::StateRefused,
                at.clone(),
                op,
                format!(
                    "the state cannot answer '{}' while standing on {}",
                    self.runtime.ir.symbol_path(field),
                    self.focus.describe()
                ),
            )
        })
    }

    /// Whether this focus is the kind of thing that can hold the field.
    ///
    /// The graph is deliberately schema-free — it answers `Missing` for any field of a live instance, because
    /// which cells exist is the memory engine's business and not this one's. That makes the unit boundary a
    /// check the *engine* has to perform, since it is the side that owns the definition. Reading a customer's
    /// name while standing on a product is not absence, it is a mistake, and answering it with a blank would
    /// turn a wrong question into a plausible one.
    fn owns(&self, field: SymbolId, at: &Loc, op: &'static str) -> Result<(), Trap> {
        let (what, holds) = match self.runtime.ir.field_owner(field) {
            Some(FieldOwner::Unit(i, _)) => (
                self.runtime
                    .ir
                    .symbol_path(self.runtime.ir.units[i].id)
                    .to_string(),
                matches!(self.focus, Focus::Instance(obj) if obj.unit == self.runtime.ir.units[i].id),
            ),
            Some(FieldOwner::Relation(i, _)) => (
                self.runtime
                    .ir
                    .symbol_path(self.runtime.ir.relations[i].id)
                    .to_string(),
                matches!(self.focus, Focus::Edge { relation, .. } if relation == self.runtime.ir.relations[i].id),
            ),
            None => {
                return Err(Trap::new(
                    Kind::StaleImage,
                    at.clone(),
                    op,
                    format!(
                        "'{}' is an operation argument, which no instance holds",
                        self.runtime.ir.symbol_path(field)
                    ),
                ));
            }
        };
        if holds {
            return Ok(());
        }
        Err(Trap::new(
            Kind::StateRefused,
            at.clone(),
            op,
            format!(
                "'{}' is a field of '{what}' and this stands on {}",
                self.runtime.ir.symbol_path(field),
                self.focus.describe()
            ),
        ))
    }

    /// The live value either way, without the declaration check: for a column's rows, which are checked
    /// against the column's own element type once, in [`Frame::column`], and for a [find](Frame::find)'s
    /// rows, which are not checked against anything — a row failing the rule is simply not the row.
    fn read_row(
        &mut self,
        obj: ObjId,
        field: SymbolId,
        at: &Loc,
        op: &'static str,
    ) -> Result<Value, Trap> {
        let property = self.runtime.property(field, at, op)?;
        if property.derived.is_some() {
            let focus = Focus::Instance(obj);
            let cell = self.entry(Observer::Derived(field), focus, at, op)?;
            let value = match cell {
                Cell::Scalar(value) => value,
                other => {
                    return Err(Trap::new(
                        Kind::TypeMismatch,
                        at.clone(),
                        op,
                        format!(
                            "'{}' derives to {}",
                            self.runtime.ir.symbol_path(field),
                            other.shape()
                        ),
                    ));
                }
            };
            self.record(Trace::computed(focus, field, value.clone()));
            return Ok(value);
        }
        // The set was reached by a scan of one unit, so every row of it is an instance that can hold the
        // field. `owns` is what says so, and a column of a relation's attribute is refused here rather than
        // answering with absence for every row.
        let saved = self.focus;
        self.focus = Focus::Instance(obj);
        let answer = self.read(field, at, op);
        self.focus = saved;
        answer.map(|value| {
            if value.is_missing() && property.required {
                if let Some(default) = property.default.clone() {
                    return default;
                }
            }
            value
        })
    }

    /// `MEM.SCAN` — the instances of a unit.
    ///
    /// `ambient` is the set already in scope, when there is one. A read plan lists what a reference
    /// *depends on* in dependency order, so `rel:purchase_line` then `unit:line` then `line.total` means
    /// the lines this purchase reaches — not every line in the shop. Narrowing here is what makes that
    /// sequence mean the business fact instead of a table dump.
    pub fn scan(
        &mut self,
        unit: SymbolId,
        ambient: Option<&[ObjId]>,
        at: &Loc,
    ) -> Result<Cell, Trap> {
        let held = self.state.members(unit);
        // The state's answer is recorded before the ambient narrowing, because the narrowing is reasoning about
        // the set rather than a different answer from the graph.
        self.record(Trace::members(unit, held.clone()));
        let mut objects = held;
        if let Some(ambient) = ambient {
            if ambient.iter().all(|obj| obj.unit == unit) {
                objects.retain(|obj| ambient.contains(obj));
            }
        }
        self.meter.charge_rows(objects.len(), at, "MEM.SCAN")?;
        Ok(Cell::Set(objects))
    }

    /// `MEM.MEMBERS` — the whole membership of a unit, narrowed by nothing.
    ///
    /// The difference from [`Frame::scan`] is only that there is no ambient set: a body's
    /// `find product as row` names the product table, and the set some earlier read of the plan happened to
    /// leave in scope is not the author's question. Recorded and metered under its own mnemonic, so a
    /// transcript says which of the two the state answered.
    pub fn members(&mut self, unit: SymbolId, at: &Loc) -> Result<Cell, Trap> {
        let objects = self.state.members(unit);
        self.record(Trace::members(unit, objects.clone()));
        self.meter.charge_rows(objects.len(), at, "MEM.MEMBERS")?;
        Ok(Cell::Set(objects))
    }

    /// `GR.FOLLOW` — the instances a relation reaches from here, or its whole far side when the frame
    /// stands on no instance.
    pub fn follow(&mut self, relation: SymbolId, at: &Loc) -> Result<Cell, Trap> {
        let from = self.focus.instance();
        let objects = self.state.reach(from, relation);
        self.record(Trace::reach(from, relation, objects.clone()));
        self.meter.charge_rows(objects.len(), at, "GR.FOLLOW")?;
        Ok(Cell::Set(objects))
    }

    /// `MEM.COLUMN` — one field across a set, and a declared output of the plan when there is one.
    pub fn column(&mut self, field: SymbolId, set: &[ObjId], at: &Loc) -> Result<Cell, Trap> {
        let property = self.runtime.property(field, at, "MEM.COLUMN")?;
        let item = property.type_.clone();
        let mut values = Vec::with_capacity(set.len());
        for &obj in set {
            values.push(self.read_row(obj, field, at, "MEM.COLUMN")?);
        }
        let element = item.inner().clone();
        for value in &values {
            if value.is_missing() {
                if item.is_optional() || property.derived.is_some() {
                    continue;
                }
                if property.default.is_some() {
                    continue;
                }
                return Err(Trap::new(
                    Kind::TypeMismatch,
                    at.clone(),
                    "MEM.COLUMN",
                    format!(
                        "'{}' is required and one row does not hold it",
                        self.runtime.ir.symbol_path(field)
                    ),
                ));
            }
        }
        let column = Cell::Column {
            field,
            item: element,
            values,
        };
        // Only the root activation's columns are a call's declared outputs. A derivation nested inside the
        // plan projects columns to compute *its own* value, and appending those to the caller's result would
        // put a dependency's internals on a receipt. A plan whose operation states a body answers its outputs
        // at the `return` instead — see [`Frame::returns_by_body`] — and an intermediate column of such a body
        // is a step of the work, not a fact the caller asked for.
        if self.depth == 0 && !self.returns_by_body() {
            self.report.columns.push((
                field,
                column.values().map(<[Value]>::to_vec).unwrap_or_default(),
            ));
        }
        Ok(column)
    }

    /// `MEM.FIND` — the one instance of a set that a rule names.
    ///
    /// Each row it consults is read through `read_row`, so a find lands on the transcript and in the
    /// read set like any other read: an answer chosen from live rows has to be retired when one of those rows
    /// changes, and a find that reached into the graph behind the trace would be a fact no commit can justify.
    ///
    /// `field` being `None` is the author stating no rule at all — `find row from products` — which the set
    /// answers only when it holds exactly one instance. With a rule, the comparison is the same
    /// [`kernel::binary`] an authored `==` compiles to, so a row holding `5`
    /// matches a key of `5.00` here exactly as it does in the author's own predicate.
    ///
    /// Finding nothing and finding several are refusals of the **state** and not of the artifact: the
    /// declaration said one row, the graph holds a different number, and a caller that changes the call can be
    /// answered. Handing back the first of several is the one failure mode a shop cannot survive — a write to
    /// the wrong product that looked like a success.
    pub fn find(
        &mut self,
        field: Option<SymbolId>,
        key: Option<&Value>,
        set: &[ObjId],
        at: &Loc,
    ) -> Result<Cell, Trap> {
        let Some(field) = field else {
            // No rule stated: the set names an instance only when it holds exactly one.
            return match set {
                [only] => Ok(Cell::Scalar(Value::Ref(*only))),
                many => Err(Trap::new(
                    Kind::StateRefused,
                    at.clone(),
                    "MEM.FIND",
                    format!(
                        "it states no rule and the set holds {} instances, so it cannot name one",
                        many.len()
                    ),
                )),
            };
        };
        let path = self.runtime.ir.symbol_path(field).to_string();
        let Some(key) = key else {
            // A rule names a field, and a word carrying the field without the value to compare against is a
            // word this encoder never writes.
            return Err(Trap::new(
                Kind::StaleImage,
                at.clone(),
                "MEM.FIND",
                format!("it searches '{path}' and was given no value to search for"),
            ));
        };
        if key.is_missing() {
            return Err(Trap::new(
                Kind::StateRefused,
                at.clone(),
                "MEM.FIND",
                format!("'{path}' is compared against nothing, so no row can be named"),
            ));
        }
        let mut found = Vec::new();
        for &obj in set {
            let value = self.read_row(obj, field, at, "MEM.FIND")?;
            if value.is_missing() {
                // A row that does not hold the field is not the row the rule names. Searching a set means
                // expecting rows that do not qualify, so absence fails the match rather than ending the call —
                // which is what makes an optional field searchable at all.
                continue;
            }
            if matches!(
                kernel::binary(BinOp::Eq, value, key.clone(), at)?,
                Value::Bool(true)
            ) {
                found.push(obj);
            }
        }
        // One answer, or a refusal naming how far off one it was. The two are different messages because they
        // call for different fixes: nothing matching means the call was wrong, several matching means the
        // rule was too weak to identify a row.
        match found.as_slice() {
            [only] => Ok(Cell::Scalar(Value::Ref(*only))),
            [] => Err(Trap::new(
                Kind::StateRefused,
                at.clone(),
                "MEM.FIND",
                format!(
                    "none of the {} instances searched holds '{path}' = {}",
                    set.len(),
                    key.render()
                ),
            )),
            many => Err(Trap::new(
                Kind::StateRefused,
                at.clone(),
                "MEM.FIND",
                format!(
                    "{} of the {} instances searched hold '{path}' = {}, so the rule does not name one",
                    many.len(),
                    set.len(),
                    key.render()
                ),
            )),
        }
    }

    // ---- writes ----

    /// `MEM.STORE`.
    pub fn store(&mut self, field: SymbolId, value: Value, at: &Loc) -> Result<(), Trap> {
        let obj = self.require_instance("MEM.STORE", at)?;
        let property = self.runtime.property(field, at, "MEM.STORE")?;
        self.effect_of(field, at, "MEM.STORE")?;
        if value.is_missing() {
            if property.required {
                return Err(Trap::new(
                    Kind::ArgumentMissing,
                    at.clone(),
                    "MEM.STORE",
                    format!(
                        "'{}' is required and cannot be erased",
                        self.runtime.ir.symbol_path(field)
                    ),
                ));
            }
            self.state.write(obj, field, Value::Missing);
            self.wrote(Change::Cell { field, obj });
            return Ok(());
        }
        self.check_declared(field, property, &value, at, "MEM.STORE")?;
        self.state.write(obj, field, value);
        self.wrote(Change::Cell { field, obj });
        Ok(())
    }

    /// `MEM.CREATE`.
    pub fn create(&mut self, unit: SymbolId, at: &Loc) -> Result<Cell, Trap> {
        if !self.may(Effect::Unit(unit)) {
            return Err(self.denied(
                at,
                "MEM.CREATE",
                self.runtime.ir.symbol_path(unit),
                "creating an instance",
            ));
        }
        let obj = self.state.create(unit);
        // A new instance is a membership change and nothing else: no cell of it has moved, which is the
        // distinction [`Change`] keeps, and the derivations that aggregate over the unit are the ones reached.
        self.wrote(Change::Member { obj });
        Ok(Cell::Scalar(Value::Ref(obj)))
    }

    /// `MEM.DROP`. `restrict` is decided here, because a rule that blocks a deletion is a policy the
    /// caller has to be told about rather than a graph error. `cascade` is *not* walked: the host erases
    /// the instance it is given, and the graph drops the edges that touched it, so the far side of a
    /// cascading relation survives the call. [`OnDelete::Cascade`] carries why the walk is waiting on a
    /// cycle proof the checker cannot yet give.
    pub fn drop_object(&mut self, value: Value, at: &Loc) -> Result<(), Trap> {
        let obj = match value {
            Value::Ref(obj) => obj,
            other => {
                return Err(Trap::new(
                    Kind::TypeMismatch,
                    at.clone(),
                    "MEM.DROP",
                    format!("it needs an instance and met {}", other.tag().label()),
                ));
            }
        };
        if !self.may(Effect::Unit(obj.unit)) {
            return Err(self.denied(
                at,
                "MEM.DROP",
                self.runtime.ir.symbol_path(obj.unit),
                "deleting an instance of",
            ));
        }
        let there = self.state.exists(obj);
        self.record(Trace::Exists { obj, saw: there });
        if !there {
            return Err(Trap::new(
                Kind::StateRefused,
                at.clone(),
                "MEM.DROP",
                format!("{obj} does not exist"),
            ));
        }
        // A `restrict` rule blocks the deletion: the ledger must not end up pointing at nothing.
        let mut lost: Vec<Change> = Vec::new();
        for relation in self.runtime.ir.relations_of(obj.unit) {
            let rule = if relation.from == obj.unit {
                relation.on_delete
            } else {
                relation.on_delete_inverse
            };
            let edges = self.state.edges(relation.id);
            self.record(Trace::Edges {
                relation: relation.id,
                ends: edges.clone(),
            });
            // An erased instance takes its edges with it, and the edges are the answers that changed: a
            // purchase's total moved because one of its lines went away. Asking the graph after the erase
            // would find no link to walk, so the pairs are named here, while they are still there to see.
            lost.extend(
                edges
                    .iter()
                    .filter(|(from, to)| *from == obj || *to == obj)
                    .map(|(from, to)| Change::Edge {
                        relation: relation.id,
                        from: *from,
                        to: *to,
                    }),
            );
            let blocking = edges
                .into_iter()
                .any(|(from, to)| (from == obj || to == obj) && rule == OnDelete::Restrict);
            if blocking {
                return Err(Trap::new(
                    Kind::ConstraintViolated,
                    at.clone(),
                    "MEM.DROP",
                    format!(
                        "'{}' has `restrict` on {obj}, which still participates in it",
                        relation.name
                    ),
                ));
            }
        }
        self.state.erase(obj);
        self.wrote(Change::Member { obj });
        for change in lost {
            self.wrote(change);
        }
        Ok(())
    }

    /// `MEM.STAND` — make the instance on the stack the one every focus-bound write lands on.
    ///
    /// This is what lets a body write to the row it *found*: `MEM.STORE` writes a field of the focus and takes
    /// no operand naming which object it means, because which object it means is a property of the activation
    /// rather than of the instruction. Checking the reference's own unit against the one the compiler carried
    /// is what turns a stale artifact into a refusal instead of a product's field written onto a supplier, and
    /// checking existence is what stops a write conjuring an instance nobody created.
    pub fn stand(&mut self, unit: SymbolId, value: Value, at: &Loc) -> Result<(), Trap> {
        let obj = match value {
            Value::Ref(obj) => obj,
            other => {
                return Err(Trap::new(
                    Kind::TypeMismatch,
                    at.clone(),
                    "MEM.STAND",
                    format!("it needs an instance and met {}", other.tag().label()),
                ));
            }
        };
        if obj.unit != unit {
            return Err(Trap::new(
                Kind::StaleImage,
                at.clone(),
                "MEM.STAND",
                format!(
                    "the plan stands on an instance of '{}' and met {obj}, which is one of '{}'",
                    self.runtime.ir.symbol_path(unit),
                    self.runtime.ir.symbol_path(obj.unit)
                ),
            ));
        }
        // Recorded as a fact the call reasoned from, exactly as `MEM.DROP` records it: standing on an instance
        // *is* reading that it exists, and a later transaction has to know that this call would have changed
        // its mind had someone else deleted it first.
        let there = self.state.exists(obj);
        self.record(Trace::Exists { obj, saw: there });
        if !there {
            return Err(Trap::new(
                Kind::StateRefused,
                at.clone(),
                "MEM.STAND",
                format!("{obj} does not exist, so nothing can be written to it"),
            ));
        }
        self.focus = Focus::Instance(obj);
        Ok(())
    }

    /// `GR.LINK`.
    pub fn link(
        &mut self,
        relation_id: SymbolId,
        from: Value,
        to: Value,
        at: &Loc,
    ) -> Result<(), Trap> {
        let (from, to) = self.ends(&from, &to, at, "GR.LINK")?;
        if !self.may(Effect::Relation(relation_id)) {
            return Err(self.denied(
                at,
                "GR.LINK",
                self.runtime.ir.symbol_path(relation_id),
                "linking through",
            ));
        }
        let relation = self.runtime.relation(relation_id, at, "GR.LINK")?;
        for (obj, expected, side) in [(from, relation.from, "from"), (to, relation.to, "to")] {
            let there = self.state.exists(obj);
            self.record(Trace::Exists { obj, saw: there });
            if !there {
                return Err(Trap::new(
                    Kind::StateRefused,
                    at.clone(),
                    "GR.LINK",
                    format!("{obj} does not exist, so it cannot be the {side} of an edge"),
                ));
            }
            if obj.unit != expected {
                return Err(Trap::new(
                    Kind::TypeMismatch,
                    at.clone(),
                    "GR.LINK",
                    format!(
                        "'{}' joins {} to {}; {obj} is not on the {side} side",
                        relation.name,
                        self.runtime.ir.symbol_path(relation.from),
                        self.runtime.ir.symbol_path(relation.to)
                    ),
                ));
            }
        }
        // Cardinality is part of the declaration, so an edge that breaks it breaks the definition rather
        // than merely looking untidy.
        let unique_from = matches!(
            relation.cardinality,
            Cardinality::OneToOne | Cardinality::ManyToOne
        );
        let unique_to = matches!(
            relation.cardinality,
            Cardinality::OneToOne | Cardinality::OneToMany
        );
        let edges = self.state.edges(relation_id);
        self.record(Trace::Edges {
            relation: relation_id,
            ends: edges.clone(),
        });
        if unique_from && edges.iter().any(|(a, _)| *a == from) {
            return Err(Trap::new(
                Kind::ConstraintViolated,
                at.clone(),
                "GR.LINK",
                format!("'{}' allows one edge from {from}", relation.name),
            ));
        }
        if unique_to && edges.iter().any(|(_, b)| *b == to) {
            return Err(Trap::new(
                Kind::ConstraintViolated,
                at.clone(),
                "GR.LINK",
                format!("'{}' allows one edge into {to}", relation.name),
            ));
        }
        self.state.connect(relation_id, from, to);
        self.wrote(Change::Edge {
            relation: relation_id,
            from,
            to,
        });
        Ok(())
    }

    /// `GR.UNLINK`.
    pub fn unlink(
        &mut self,
        relation_id: SymbolId,
        from: Value,
        to: Value,
        at: &Loc,
    ) -> Result<(), Trap> {
        let (from, to) = self.ends(&from, &to, at, "GR.UNLINK")?;
        if !self.may(Effect::Relation(relation_id)) {
            return Err(self.denied(
                at,
                "GR.UNLINK",
                self.runtime.ir.symbol_path(relation_id),
                "unlinking",
            ));
        }
        self.state.disconnect(relation_id, from, to);
        self.wrote(Change::Edge {
            relation: relation_id,
            from,
            to,
        });
        Ok(())
    }

    fn ends(
        &self,
        from: &Value,
        to: &Value,
        at: &Loc,
        op: &'static str,
    ) -> Result<(ObjId, ObjId), Trap> {
        let pair = |value: &Value| match value {
            Value::Ref(obj) => Ok(*obj),
            other => Err(Trap::new(
                Kind::TypeMismatch,
                at.clone(),
                op,
                format!("an edge needs instances and met {}", other.tag().label()),
            )),
        };
        Ok((pair(from)?, pair(to)?))
    }

    fn require_instance(&self, op: &'static str, at: &Loc) -> Result<ObjId, Trap> {
        self.focus.instance().ok_or_else(|| {
            Trap::new(
                Kind::StateRefused,
                at.clone(),
                op,
                format!(
                    "{op} stands on {}, which is not one instance",
                    self.focus.describe()
                ),
            )
        })
    }

    fn may(&self, effect: Effect) -> bool {
        self.effects.contains(&effect)
    }

    /// The unit or relation that owns a field must be in the declared write set.
    fn effect_of(&self, field: SymbolId, at: &Loc, op: &'static str) -> Result<(), Trap> {
        let owner = match self.runtime.ir.field_owner(field) {
            Some(FieldOwner::Unit(i, _)) => Effect::Unit(self.runtime.ir.units[i].id),
            Some(FieldOwner::Relation(i, _)) => Effect::Relation(self.runtime.ir.relations[i].id),
            None => {
                return Err(Trap::new(
                    Kind::StaleImage,
                    at.clone(),
                    op,
                    format!(
                        "'{}' is an operation argument, which cannot be written to state",
                        self.runtime.ir.symbol_path(field)
                    ),
                ));
            }
        };
        if self.may(owner) {
            Ok(())
        } else {
            Err(self.denied(at, op, self.runtime.ir.symbol_path(field), "writing"))
        }
    }

    fn denied(&self, at: &Loc, op: &'static str, what: &str, verb: &str) -> Trap {
        let name = self
            .operation
            .and_then(|id| self.runtime.ir.operation(id))
            .map(|operation| &*operation.name)
            .unwrap_or("<derivation>");
        Trap::new(
            Kind::EffectDenied,
            at.clone(),
            op,
            format!("'{name}' never declared that it may {verb} {what}"),
        )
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

    // ---- locality ----

    /// `LOG.BIND` — name a cell so the rest of this activation can read it back.
    ///
    /// A stack slot cannot cross a branch: the two arms of an `if` are walked with different registers by
    /// [the checking pass](crate::execution::byte::Program::compile), so a value an arm wants to keep has to be
    /// named rather than left on the stack. A slot belongs to the activation, so both paths reach the same
    /// name — and rebinding it replaces what it holds, which is what a body that finds twice expects.
    ///
    /// The definition is consulted for one name and one only. A slot bound to a **declared output** of the
    /// operation is what `return` compiles to, and that cell is also the call's answer, so it is put on the
    /// receipt as a column — in declaration order, because the plan binds its outputs in the order the author
    /// wrote them. A body-local name never reaches the report: a name invented inside a body is not a fact
    /// about the call, and the store never sees any of it.
    pub fn bind(&mut self, local: SymbolId, cell: Cell, at: &Loc) -> Result<(), Trap> {
        if matches!(cell, Cell::Empty) {
            // Either the machine moved the value out already or the program was built wrong. Naming nothing
            // would make the next `LOG.LOCAL` answer absence, which is a plausible-looking data bug.
            return Err(Trap::new(
                Kind::StaleImage,
                at.clone(),
                "LOG.BIND",
                "it was handed nothing to name",
            ));
        }
        if self.depth == 0 && self.runtime.output(self.operation, local).is_some() {
            let rows = match &cell {
                Cell::Scalar(value) => vec![value.clone()],
                Cell::Set(objects) => objects.iter().copied().map(Value::Ref).collect(),
                Cell::Column { values, .. } => values.clone(),
                // Refused above: a slot is never handed nothing.
                Cell::Empty => Vec::new(),
            };
            self.report.columns.push((local, rows));
        }
        match self.locals.iter_mut().find(|(name, _)| *name == local) {
            Some(held) => held.1 = cell,
            None => self.locals.push((local, cell)),
        }
        Ok(())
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

    /// `LOG.LOCAL` — a copy of what one of this activation's slots holds.
    ///
    /// Copied rather than moved because a body reads the same row more than once — `set row.count =
    /// (row.count + amount)` reads it twice — and a slot that emptied on the first read would turn the second
    /// into an engine fault.
    pub fn local(&self, local: SymbolId, at: &Loc) -> Result<Cell, Trap> {
        self.locals
            .iter()
            .find(|(name, _)| *name == local)
            .map(|(_, cell)| cell.clone())
            .ok_or_else(|| {
                Trap::new(
                    Kind::StaleImage,
                    at.clone(),
                    "LOG.LOCAL",
                    format!("nothing is bound to slot {local}"),
                )
            })
    }

    // ---- gates and engine instructions ----

    /// `CAP.CHECK`.
    pub fn check(&self, capability: SymbolId, at: &Loc) -> Result<(), Trap> {
        if self.caller.holds(capability) {
            return Ok(());
        }
        Err(Trap::new(
            Kind::CapabilityDenied,
            at.clone(),
            "CAP.CHECK",
            format!(
                "the caller does not hold '{}'",
                self.runtime.ir.symbol_path(capability)
            ),
        ))
    }

    /// `TX.GUARD`.
    pub fn guard(&self, value: &Value, at: &Loc) -> Result<(), Trap> {
        match kernel::decide(value, at, "TX.GUARD") {
            Ok(true) => Ok(()),
            Ok(false) => Err(Trap::new(
                Kind::GuardFailed,
                at.clone(),
                "TX.GUARD",
                "the declared precondition is false",
            )),
            Err(trap) => Err(trap),
        }
    }

    /// `LOG.REFUSE` — the author's own refusal, in the author's own words.
    ///
    /// Reported as a failed guard and not as a new code: what a caller may *do* about an author's refusal is
    /// exactly what it may do about a declared precondition that came out false — change the call — and the
    /// location already names the statement that refused. Inventing a code to separate the two would be filling
    /// a number.
    pub fn refuse(&self, reason: &Value, at: &Loc) -> Trap {
        Trap::new(Kind::GuardFailed, at.clone(), "LOG.REFUSE", reason.render())
    }

    /// `TX.BEGIN` — open the transaction frame this activation commits or refuses inside.
    ///
    /// Only a command has one: a derivation is a read, and the dependency engine emits `TX.BEGIN` in plans
    /// alone. Meeting it inside a nested derivation therefore means the image and the definition disagree
    /// about which declaration is which, which is refused rather than papered over — the frame a derivation
    /// would need is its caller's, and rolling one read back independently would leave the write that
    /// triggered it standing on a state the read had rejected.
    ///
    /// Milestone 5 gave this its second job: retiring the instruction is what puts [`Trace::Began`] on the
    /// transcript, which is how [`Transaction`](crate::transaction::Transaction) can tell a write set that was
    /// bracketed as one transaction from one a caller assembled by hand. The engine does not *open* anything:
    /// it has no version to hold and no log to refuse, and deciding that is the coordinator's work.
    pub fn begin(&mut self, at: &Loc) -> Result<(), Trap> {
        if self.operation.is_none() {
            return Err(Trap::new(
                Kind::StaleImage,
                at.clone(),
                "TX.BEGIN",
                "a derivation opened a transaction frame, which only a command's plan has",
            ));
        }
        self.record(Trace::Began);
        Ok(())
    }

    /// `TX.COMMIT`.
    ///
    /// What is decided here is that the *engine* cannot commit a plan whose gates it did not pass, because it
    /// reaches this point only after every instruction before it retired. Milestone 5 added the record of that
    /// decision rather than the decision itself: [`Trace::Decided`] says the activation reached its commit
    /// point, and [`Transaction::commit`](crate::transaction::Transaction::commit) is what either appends the
    /// records or refuses them — because the thing being committed against is a version in a file, which this
    /// subsystem neither holds nor owns.
    pub fn commit(&mut self, at: &Loc) -> Result<(), Trap> {
        let _ = at;
        self.record(Trace::Decided);
        Ok(())
    }

    /// Every focus a constraint quantifies across, in the state graph's own order.
    ///
    /// It lives on the frame rather than the runtime because answering it needs the live graph: which
    /// instances a unit holds and which edges a relation has is state, not definition.
    fn subjects(&mut self, id: SymbolId, at: &Loc) -> Result<Vec<Focus>, Trap> {
        let constraint = self.runtime.constraint(id, at)?;
        let Some(subject) = constraint.on else {
            // An application-wide rule is evaluated once, standing on nothing. A path inside it that
            // needs an instance will refuse rather than pick one.
            return Ok(vec![Focus::Whole]);
        };
        let mut focuses = Vec::new();
        if self.runtime.ir.unit(subject).is_some() {
            let held = self.state.members(subject);
            self.record(Trace::members(subject, held.clone()));
            focuses.extend(held.into_iter().map(Focus::Instance));
        } else if self.runtime.ir.relation(subject).is_some() {
            let ends = self.state.edges(subject);
            self.record(Trace::Edges {
                relation: subject,
                ends: ends.clone(),
            });
            focuses.extend(ends.into_iter().map(|(from, to)| Focus::Edge {
                relation: subject,
                from,
                to,
            }));
        } else {
            return Err(Trap::new(
                Kind::StaleImage,
                at.clone(),
                "TX.VERIFY",
                format!(
                    "'{}' is declared on '{}', which is neither a unit nor a relation",
                    constraint.name,
                    self.runtime.ir.symbol_path(subject)
                ),
            ));
        }
        // A verification reads every subject, so it is bounded by the same budget as any other read.
        self.meter.charge_rows(focuses.len(), at, "TX.VERIFY")?;
        Ok(focuses)
    }

    /// `TX.RECOMPUTE` — rebuild exactly the answers this call's *writes* reached.
    ///
    /// Being precise about what changed here is the milestone. The instruction used to walk the instances the
    /// activation had read, which answered "what did the call look at?" where the question is "what did the call
    /// move?": a write no read touched rebuilt nothing, and a read of a thousand products rebuilt a thousand
    /// answers for a change to one. Now the write set becomes a [`Delta`], the
    /// [graph](crate::dependency::DependencyGraph::schedule) decides which instances' answers it reaches and in
    /// what order, and an observer the write set does not reach rebuilds no rows — which is the right answer
    /// rather than a missing one, so the instruction still counts as one observer handled.
    pub fn recompute(&mut self, observer: Observer, at: &Loc) -> Result<(), Trap> {
        match observer {
            Observer::Derived(field) => {
                let focuses = self.rebuild(observer, at)?;
                let property = self.runtime.property(field, at, "TX.RECOMPUTE")?;
                for focus in focuses {
                    let value = self.entry(observer, focus, at, "TX.RECOMPUTE")?;
                    if let Cell::Scalar(value) = value {
                        self.check_declared(field, property, &value, at, "TX.RECOMPUTE")?;
                    }
                }
                self.report.recomputed += 1;
                Ok(())
            }
            // A plan's recompute list comes from the dependency engine, which puts constraints in `verify`
            // and bindings in `render`. Meeting one here means the two lists were assembled wrongly.
            Observer::Constraint(_) => self.verify(observer, at),
            Observer::Element(_) => self.render(observer, at),
        }
    }

    /// Where `observer`'s reached answers stand: one instance each, or one edge each.
    ///
    /// Foci rather than the schedule's [`Subjects`], because rebuilding an answer means running its program
    /// standing somewhere, and a relation attribute's answer belongs to the pair rather than to either end.
    fn rebuild(&mut self, observer: Observer, at: &Loc) -> Result<Vec<Focus>, Trap> {
        self.scheduled(at, "TX.RECOMPUTE")?;
        let entry = self
            .report
            .scheduled
            .as_ref()
            .and_then(|(_, schedule)| schedule.find(observer));
        let Some(entry) = entry else {
            return Ok(Vec::new());
        };
        Ok(match &entry.subjects {
            Subjects::Instances(objs) => objs.iter().copied().map(Focus::Instance).collect(),
            Subjects::Edges { relation, ends } => ends
                .iter()
                .map(|(from, to)| Focus::Edge {
                    relation: *relation,
                    from: *from,
                    to: *to,
                })
                .collect(),
        })
    }

    /// Decide this write set's closure once, and keep the answer until the write set grows.
    ///
    /// One decision per write set rather than one per instruction: two `TX.RECOMPUTE`s planning separately
    /// would reach two conclusions about one call, and the second could be ordered against a graph the first
    /// had already answered from.
    fn scheduled(&mut self, at: &Loc, op: &'static str) -> Result<(), Trap> {
        let wrote = self.report.wrote.len();
        if self
            .report
            .scheduled
            .as_ref()
            .is_some_and(|(count, _)| *count >= wrote)
        {
            return Ok(());
        }
        if wrote == 0 {
            // Nothing was changed, so nothing needs rebuilding. A query's recompute instructions are the plan
            // being faithful about what a write *would* owe, and an empty closure is the honest answer for a
            // call that moved no fact — narrowing it to the rows the query read is precisely the mistake above.
            self.report.scheduled = Some((0, Schedule::default()));
            return Ok(());
        }
        let mut delta = Delta::new();
        delta.extend(self.report.wrote.iter().copied());
        // The sequence the compiled plan emits, which is the only way to notice that a plan and the graph it
        // carries were built from different definitions: every symbol still resolves, and only the order lies.
        // Since milestone 7 the sequence carries its repaints too — a write reaching a binding the plan never
        // paints is as stale a screen as an unrebuilt total is a stale answer.
        let declared = match self
            .operation
            .and_then(|operation| self.runtime.image.plan(operation))
        {
            Some(plan) => plan.impact.scheduled(),
            // A bare derivation, or a test driving one instruction at a time, has no plan to disagree with.
            None => self.runtime.image.graph.order().to_vec(),
        };
        let graph = &self.runtime.image.graph;
        let ir = &self.runtime.ir;
        let budget = self.meter.limits.max_impact;
        let decided = graph.schedule(ir, &delta, &declared, budget, self);
        let schedule = match decided {
            Ok(schedule) => schedule,
            Err(refusal) => return Err(self.refused(refusal, at, op)),
        };
        self.report.scheduled = Some((wrote, schedule));
        Ok(())
    }

    /// A schedule the runtime refuses, in the form a report prints.
    ///
    /// Refused rather than worked around, in both directions. Trimming a closure to fit a budget leaves a
    /// stale answer behind a call that reported success; silently re-ordering a plan would answer a consumer
    /// from an input one step stale. The reader has to be told either happened, and by how much.
    fn refused(&self, refusal: Refusal, at: &Loc, op: &'static str) -> Trap {
        // Which of the two codes the refusal carries is decided by the graph's verdict and not by this method's
        // opinion about it, and the sentence is the dependency engine's own
        // ([`Refusal::describe`](crate::dependency::Refusal::describe)), so that a report written from the
        // schedule and a trap raised here cannot drift into describing two different plans.
        let kind = match refusal {
            Refusal::Impact { .. } => Kind::Impact,
            Refusal::Sequence { .. } | Refusal::Unlisted { .. } => Kind::OrderDisagrees,
        };
        let detail = refusal.describe(&self.runtime.ir);
        Trap::new(kind, at.clone(), op, detail)
    }

    /// `TX.VERIFY` — prove one rule still holds, over everything it quantifies across.
    ///
    /// Unlike a recompute, a verification is not narrowed to what was read: a constraint is a claim about
    /// the whole state graph, and checking only the rows a call happened to touch would report a state as
    /// valid that the definition calls invalid. `max_rows` is what bounds the cost.
    pub fn verify(&mut self, observer: Observer, at: &Loc) -> Result<(), Trap> {
        let Observer::Constraint(id) = observer else {
            return Err(Trap::new(
                Kind::StaleImage,
                at.clone(),
                "TX.VERIFY",
                "verification was asked for something the dependency engine never records as a rule",
            ));
        };
        let constraint = self.runtime.constraint(id, at)?;
        let message = (*constraint.message).to_string();
        let warning = constraint.severity == Severity::Warning;
        for focus in self.subjects(id, at)? {
            let cell = self.entry(observer, focus, at, "TX.VERIFY")?;
            let value = match cell {
                Cell::Scalar(value) => value,
                other => {
                    return Err(Trap::new(
                        Kind::TypeMismatch,
                        at.clone(),
                        "TX.VERIFY",
                        format!("'{}' evaluates to {}", constraint.name, other.shape()),
                    ));
                }
            };
            let held = match kernel::decide(&value, at, "TX.VERIFY") {
                Ok(held) => held,
                // Absence means the rule could not be decided, which for a warning is a finding rather
                // than a refusal: the state is incomplete, and saying so must not block a call the
                // definition marked as tolerable.
                Err(trap) if warning => {
                    self.report
                        .violations
                        .push((id, format!("{message} ({})", trap.detail)));
                    continue;
                }
                Err(trap) => return Err(trap),
            };
            if !held {
                if warning {
                    self.report.violations.push((id, message.clone()));
                    continue;
                }
                return Err(Trap::new(
                    Kind::ConstraintViolated,
                    at.clone(),
                    "TX.VERIFY",
                    message,
                ));
            }
        }
        self.report.verified += 1;
        Ok(())
    }

    /// `UI.RENDER` — answer what one binding shows now, and stop there.
    ///
    /// This instruction used to hand back a formatted string, which put a view's presentation inside the engine
    /// that evaluates expressions. It now hands back [`Shows`]: the rows, in identity order, and the cell each one
    /// holds. Deciding *which* rows is the schedule's job since milestone 7 — see `Frame::repaint_rows`.
    pub fn render(&mut self, observer: Observer, at: &Loc) -> Result<(), Trap> {
        let Observer::Element(id) = observer else {
            return Err(Trap::new(
                Kind::StaleImage,
                at.clone(),
                "UI.RENDER",
                "a repaint was asked for something that is not an experience element",
            ));
        };
        // One element, one label, one unit: all three come from the declaration, which is where `experience`
        // reads them from too, so the rule cannot be stated twice and drift.
        let label = match self.runtime.ir.element(id) {
            Some((_, element)) => element.display(self.runtime.ir.symbol_path(id)),
            None => {
                return Err(Trap::new(
                    Kind::StaleImage,
                    at.clone(),
                    "UI.RENDER",
                    format!("no element named '{}'", self.runtime.ir.symbol_path(id)),
                ));
            }
        };
        let shows = match self.runtime.ir.element_unit(id) {
            // Nothing stands per row: a heading, a button, or an element that declares no binding shows its
            // label, once.
            None => Shows::Label(label),
            Some(unit) => {
                // Whether the binding shows one fact about the table or one value per row comes from its compiled
                // answer, not from the element's kind: a table bound to a unit answers a set, and running it once
                // per member would report the row count once per row.
                if self
                    .runtime
                    .entry(observer)
                    .is_some_and(|(_, program)| program.answers_set())
                {
                    Shows::Single(self.entry(observer, self.focus, at, "UI.RENDER")?)
                } else {
                    let reached = self.repaint_rows(observer, at, "UI.RENDER")?;
                    // The unit is still asked who it holds, and still recorded as answering: a commit is
                    // validated against membership as a set, so narrowing *which* rows get an answer may not
                    // narrow the runtime's belief about which rows exist.
                    let held = self.state.members(unit);
                    self.record(Trace::members(unit, held.clone()));
                    let mut rows = Vec::new();
                    for obj in held {
                        if reached.as_ref().is_some_and(|want| !want.contains(&obj)) {
                            // The write reached nowhere near this row, so this repaint has no answer for it —
                            // which the frame reads as "still showing what it showed", not as a blank.
                            continue;
                        }
                        rows.push((
                            obj,
                            self.entry(observer, Focus::Instance(obj), at, "UI.RENDER")?,
                        ));
                    }
                    Shows::Rows(rows)
                }
            }
        };
        self.report.rendered.push(Repaint { element: id, shows });
        Ok(())
    }

    /// Which rows of `observer`'s view this activation's own writes reached.
    ///
    /// `None` says the question has no answer, because the call changed nothing: with an empty write set the plan
    /// is being faithful about what a write *would* owe (the same reasoning as [`Frame::scheduled`]), and a frame
    /// for a call that moved no fact is the whole table. `Some(rows)` is the milestone's promise — these rows and
    /// no others, in identity order — including the empty case, which says the write reached this binding
    /// nowhere.
    fn repaint_rows(
        &mut self,
        observer: Observer,
        at: &Loc,
        op: &'static str,
    ) -> Result<Option<Vec<ObjId>>, Trap> {
        if self.report.wrote.is_empty() {
            return Ok(None);
        }
        self.scheduled(at, op)?;
        let painted = self
            .report
            .scheduled
            .as_ref()
            .and_then(|(_, schedule)| schedule.paint(observer))
            .map(|paint| match paint.subjects.clone() {
                Subjects::Instances(objs) => objs,
                // A binding's owner is always the unit that declared it (`owner_of`), so the scheduler never
                // narrows a repaint to edges. Nothing to paint is the only other answer available here, and it
                // is the safe one: sweeping rows this schedule cannot explain is how a screen ends up disagreeing
                // with the state it is showing.
                Subjects::Edges { .. } => Vec::new(),
            });
        Ok(Some(painted.unwrap_or_default()))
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

/// The state a [`Schedule`] may ask about while it narrows a write set.
///
/// The frame is the right thing to answer these four questions, because it is where the *declared* reach of a
/// derivation is being turned into instances, and it already routes every read through the [`Host`] the call
/// was given. Nothing is recorded here: a schedule deciding which rows exist is not a fact the activation
/// reasoned from for its answer, and the transcript belongs to the reads that produced a value.
impl Reach for Frame<'_> {
    fn members(&self, unit: SymbolId) -> Vec<ObjId> {
        self.state.members(unit)
    }

    fn targets(&self, relation: SymbolId, from: ObjId) -> Vec<ObjId> {
        self.state.reach(Some(from), relation)
    }

    fn sources(&self, relation: SymbolId, to: ObjId) -> Vec<ObjId> {
        self.state
            .edges(relation)
            .into_iter()
            .filter(|(_, far)| *far == to)
            .map(|(near, _)| near)
            .collect()
    }

    fn edges(&self, relation: SymbolId) -> Vec<(ObjId, ObjId)> {
        self.state.edges(relation)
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
