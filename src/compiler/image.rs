//! The execution image — the artifact a runtime loads.
//!
//! # What an image is for
//!
//! A definition says what is true. An image says what happens, in the order it happens. The difference
//! is the whole point of compiling: everything that can be decided without looking at live state is
//! decided once, here, and never again per call. What is decided is not a convenience list — it is the
//! set of promises the runtime is built on:
//!
//! * **who may call** — the capability gate is the first instruction, so no engine downstream has to
//!   remember to check;
//! * **what the caller owed** — every argument is bound, demanded and type-asserted before any state
//!   is touched;
//! * **what will be read** — the access plan is derived from the granted footprint, and anything the
//!   recomputation needs that the operation never declared is `UAR900`, not a runtime surprise;
//! * **in what order state is rebuilt** — the dependency graph's recompute sequence, so every
//!   derivation sees finished inputs;
//! * **what must hold again** — the constraints of everything written, re-verified inside the same
//!   transaction;
//! * **what the user sees** — the bindings the change reaches.
//!
//! # What an image is not
//!
//! It is not a machine's bytecode and not a serialisation of the IR. The IR is the contract between
//! front end and back end; the image is the *executable* form of that contract, and it may contain
//! things the IR does not (recompute order, verified footprint) while containing nothing the IR did not
//! authorise. A mutation instruction appears only for a statement the author wrote: the body of an operation
//! is what obliges `MEM.STORE`, `GR.LINK` and the rest, and emitting one for a command that stated no body
//! would be the compiler writing application logic. Such a command is warned about as `UAR508` rather than
//! silently completed.
//!
//! # The directory
//!
//! | file | asks |
//! |---|---|
//! | `isa` | what an instruction is, and what each one means |
//! | `code` | how one expression, or one name a body reached for, becomes instructions |
//! | `plan` | what one call does, declared rules and body alike |
//! | `optimize` | what the plan can say without running it |
//! | `dump` | how the artifact prints, byte for byte |
//!
//! The five are private: what this module exports is [`ExecutionImage`] with the [`Options`] that build it and,
//! from `isa`, the [`Op`]/[`Instr`] pair that `uar image` prints.

mod code;
mod dump;
mod isa;
mod optimize;
mod plan;

pub use isa::{Family, Instr, Op};
pub use optimize::Optimized;

use crate::compiler::check::Analysis;
use crate::definition::ir::{ApplicationIr, Mode, OperationIr};
use crate::dependency::{DependencyGraph, Footprint, Impact, Observer, Source};
use crate::diagnostic::{Diagnostics, Loc};
use crate::identity::{AppVersion, SymbolId};

/// Format version of an execution image. A loader that does not recognise it must refuse the artifact
/// rather than execute a plan whose operand meanings have shifted.
///
/// Milestone 3 changed the instruction set before any engine existed to load one: `CAP.GATE` became
/// `CAP.CHECK` and `GR.CUT` became `GR.UNLINK` to match the named set, and `LOG.CALL` gained the
/// argument count it needs to execute a variadic call. The number stayed at 1 because no image has ever
/// been written to storage — an artifact lives in memory between compiling and running, so there is no
/// v1 reader to protect, and retiring a format nobody can hold is ceremony.
pub const IMAGE_FORMAT: &str = "uar-image/1";

/// The largest instruction sequence one plan or derivation may hold.
///
/// Nothing in the surface format can loop, so a plan is bounded by the size of the expressions it
/// contains; a plan that reaches this limit is not merely large but structurally wrong — a definition
/// whose compiled form no author can read. It is rejected rather than executed slowly.
pub const MAX_STEPS: usize = 512;

/// How an image is built.
///
/// One flag today, and it exists as a flag rather than as an assumption: the optimizer must be provably
/// behaviour-preserving, and the only way to show that is to be able to build the unoptimized artifact from the
/// same document and compare the two reports. `uar run --no-optimize` is how the equivalence is checked at the
/// command line, and keeping the option here rather than only in the CLI means a test can reach it too.
#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Whether to run the optimization pass over each plan and each entry.
    pub optimize: bool,
}

/// The way every caller that has not thought about it wants: the pass runs.
impl Default for Options {
    fn default() -> Options {
        Options { optimize: true }
    }
}

/// One application, compiled.
#[derive(Clone, Debug)]
pub struct ExecutionImage {
    pub app: SymbolId,
    pub version: AppVersion,
    /// The static dependency structure this image was built against, carried so that the runtime
    /// invalidates from the same graph the plan was ordered by.
    pub graph: DependencyGraph,
    /// Every declaration that recomputes, compiled and in dependency order. Shared by all plans:
    /// `available` is computed once, not once per operation that happens to touch a product.
    pub entries: Vec<Entry>,
    /// One plan per declared operation, in canonical order.
    pub plans: Vec<Plan>,
    /// What the optimization stage did, so that the dump can report the effect instead of leaving a reader to
    /// diff two builds. [`steps`](Self::steps) counts what the pass left behind.
    pub optimized: Optimized,
}

impl ExecutionImage {
    /// Build the image of a checked definition.
    ///
    /// A cyclic graph is reported by dependency analysis, and there is no correct order to compile in
    /// without one, so nothing further is built: the diagnostics are the answer.
    pub fn build(
        ir: &ApplicationIr,
        analysis: &Analysis,
        options: &Options,
        diagnostics: &mut Diagnostics,
    ) -> ExecutionImage {
        let graph = DependencyGraph::analyze(ir, analysis.facts.clone(), diagnostics);
        let cyclic = graph.is_cyclic();
        let mut removed = 0;
        let (entries, plans) = if cyclic {
            (Vec::new(), Vec::new())
        } else {
            (
                plan::entries(ir, analysis, &graph, options, &mut removed, diagnostics),
                plan::plans(ir, analysis, &graph, options, &mut removed, diagnostics),
            )
        };
        ExecutionImage {
            app: ir.app.id,
            version: ir.app.version,
            graph,
            entries,
            plans,
            // A cyclic definition builds no sequence, so the pass ran over nothing: reporting `ran` with a zero
            // count would claim that a whole artifact held no redundancy when the artifact has no plans at all.
            optimized: Optimized {
                ran: options.optimize && !cyclic,
                removed,
            },
        }
    }

    pub fn plan(&self, operation: SymbolId) -> Option<&Plan> {
        self.plans.iter().find(|plan| plan.operation == operation)
    }

    pub fn entry(&self, observer: Observer) -> Option<&Entry> {
        self.entries.iter().find(|entry| entry.observer == observer)
    }

    /// Total instructions in the artifact, including the shared recomputations.
    pub fn steps(&self) -> usize {
        self.plans
            .iter()
            .map(|plan| plan.code.len())
            .chain(self.entries.iter().map(|entry| entry.code.len()))
            .sum()
    }
}

/// One declaration whose expression has been compiled: a derived field, a constraint or a binding.
#[derive(Clone, Debug)]
pub struct Entry {
    /// Which role this plays, and therefore what the plan does with it: recompute, verify or render.
    pub observer: Observer,
    /// Derivation levels below it before stored state is reached.
    pub depth: usize,
    /// What it reads, in the graph's sorted order.
    pub reads: Vec<Source>,
    pub code: Vec<Instr>,
    /// Where it was declared.
    pub location: Loc,
}

/// One operation, compiled.
#[derive(Clone, Debug)]
pub struct Plan {
    pub operation: SymbolId,
    pub mode: Mode,
    /// The capability gate, when the operation declared one.
    pub capability: Option<SymbolId>,
    /// What the author granted; the image refuses to need more than this.
    pub footprint: Footprint,
    /// What committing the declared writes reaches, already in recompute order.
    pub impact: Impact,
    pub code: Vec<Instr>,
    pub location: Loc,
}

impl Plan {
    pub fn steps(&self) -> usize {
        self.code.len()
    }

    /// Every concept the plan names, sorted by canonical path.
    ///
    /// This is the plan's reach expressed as identities rather than instructions: two definitions that
    /// touch the same concepts have the same closure, whatever order their declarations were written in.
    pub fn identity(&self, ir: &ApplicationIr) -> Vec<SymbolId> {
        let mut ids: Vec<SymbolId> = self.code.iter().filter_map(|i| i.op.target()).collect();
        ids.sort_by_key(|id| ir.symbol_path(*id).to_string());
        ids.dedup();
        ids
    }
}

/// The `operations/<name>` location a plan's diagnostics point at.
pub(super) fn operation_location(operation: &OperationIr) -> Loc {
    Loc::field(["operations", &*operation.name])
}

/// Whether the plan opens a transaction: only a command may change authoritative state.
pub(super) fn is_command(mode: Mode) -> bool {
    mode == Mode::Command
}

/// One node of the recompute list, for the operand text in a dump.
pub(super) fn observer_path(ir: &ApplicationIr, observer: Observer) -> String {
    format!("{} {}", observer.role(), ir.symbol_path(observer.symbol()))
}
