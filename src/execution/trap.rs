//! Error handling — what a failed instruction says, and where it points.
//!
//! # A trap is not a panic and not a diagnostic
//!
//! The three failure styles differ in who is at fault, and blurring them is how runtimes end up either
//! crashing on bad input or silently accepting a broken engine:
//!
//! | failure | cause | handled as |
//! |---|---|---|
//! | a rejected definition | the author wrote something the rules forbid | compile-time [`Diagnostic`] |
//! | a **trap** | live state did not match what the plan assumed, or the caller broke a rule the plan enforces | [`Trap`], returned as the outcome of one call |
//! | a panic | a subsystem inside the runtime is defective | converted to [`Kind::Panic`] at the boundary, then reported |
//!
//! A trap fails one call. It never unwinds the process and never corrupts the state, because the
//! activation that trapped is the same unit of rollback — see [`call`](crate::execution::call).
//!
//! # Every trap knows its declaration
//!
//! A `Trap` carries the [`Loc`] of the instruction that raised it, which the image attached to the
//! instruction when it was compiled from source text. That is why the artifact keeps a location per
//! instruction: a runtime failure that says "the plan failed" is unactionable, while
//! `error[UAR013] operations/add_stock: guard failed` names the line the author wrote. Nothing here
//! reconstructs a location by guessing which declaration a program counter happened to be inside.
//!
//! # Two of these codes belong to the dependency engine
//!
//! [`Kind::Impact`] and [`Kind::OrderDisagrees`] report `UAR060`/`UAR061` rather than an `UAR01x` execution
//! code, because the rule the instruction met is about reachability and not about the machine's own arithmetic.
//! They arrive as traps and not as [`dependency::Error`](crate::dependency::Error) for one reason: they happen
//! *inside an activation*, so there is an instruction to blame and a call to fail, which is exactly what a trap
//! carries. The three cached-answer codes have no instruction to point at — an integrity check runs between
//! calls — and so travel in their own band's error type. See
//! [`dependency`](crate::dependency)'s module page for where each decision is reported.

use std::fmt;

use crate::diagnostic::{Diagnostic, Loc, code};

/// What kind of rule the machine met. One variant per way an instruction can fail, so the report can
/// distinguish "the caller is wrong" from "the state is wrong" from "the engine is wrong" — three
/// different people have to act on those, and a single opaque failure tells none of them anything.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Kind {
    /// The image names a concept the definition being run no longer declares, so the artifact and the
    /// representation have drifted apart.
    StaleImage,
    /// The instruction budget ran out.
    Steps,
    /// Derivation nesting went past the limit, which means the state contains a cycle the static
    /// dependency graph was never shown.
    Depth,
    /// A read reached more instances than the call may return.
    Rows,
    /// A required argument was not supplied. Absence is never filled in with a default at run time.
    ArgumentMissing,
    /// A supplied argument is not assignable to the type the signature declared.
    ArgumentType,
    /// The caller does not hold the capability the operation requires.
    CapabilityDenied,
    /// A declared precondition evaluated to false, or to absence.
    GuardFailed,
    /// An operator met an operand of a shape it cannot take.
    TypeMismatch,
    /// Arithmetic that has no answer: division by zero, or a decimal that cannot hold the result.
    Arithmetic,
    /// The state graph could not answer a read the plan was told to perform.
    StateRefused,
    /// A write reached outside the footprint the operation declared.
    EffectDenied,
    /// A declared invariant was false of the state the call would commit. The guard was the caller's
    /// promise; this is the application's, and it is what a constraint exists to be.
    ConstraintViolated,
    /// The closure of this call's write set needs more recomputation than
    /// [`Limits::max_impact`](crate::execution::Limits::max_impact) allows.
    /// Refused rather than truncated: a schedule trimmed to fit the budget would leave answers stale behind a
    /// call that reported success.
    Impact,
    /// The plan asks to rebuild a derivation the dependency graph has not scheduled its inputs for, or the
    /// closure reaches one the plan never emits. The plan and the graph came from different definitions.
    OrderDisagrees,
    /// A panic crossed into the engine, or out of a host it was given.
    Panic,
}

impl Kind {
    /// The reserved code this failure reports under. Codes are stable strings, so a caller that journals
    /// failures can match on them across runtime versions.
    pub fn code(self) -> &'static str {
        match self {
            Kind::StaleImage => code::EXEC_STALE_IMAGE,
            Kind::Steps => code::EXEC_LIMIT_STEPS,
            Kind::Depth => code::EXEC_LIMIT_DEPTH,
            Kind::Rows => code::EXEC_LIMIT_ROWS,
            Kind::ArgumentMissing => code::EXEC_ARGUMENT_MISSING,
            Kind::ArgumentType => code::EXEC_ARGUMENT_TYPE,
            Kind::CapabilityDenied => code::EXEC_CAPABILITY_DENIED,
            Kind::GuardFailed => code::EXEC_GUARD_FAILED,
            Kind::TypeMismatch => code::EXEC_TYPE_MISMATCH,
            Kind::Arithmetic => code::EXEC_ARITHMETIC,
            Kind::StateRefused => code::EXEC_STATE_REFUSED,
            Kind::EffectDenied => code::EXEC_EFFECT_DENIED,
            Kind::ConstraintViolated => code::EXEC_CONSTRAINT_VIOLATION,
            Kind::Impact => code::DEP_IMPACT_LIMIT,
            Kind::OrderDisagrees => code::DEP_ORDER_DISAGREES,
            Kind::Panic => code::EXEC_PANIC,
        }
    }

    /// Whether the fault lies outside the runtime, which decides who has to act on it. A denied
    /// capability is a caller problem; a type mismatch means the checker promised something the plan
    /// cannot honour, and that is an engine problem wearing a runtime error.
    pub fn is_caller_fault(self) -> bool {
        matches!(
            self,
            Kind::ArgumentMissing
                | Kind::ArgumentType
                | Kind::CapabilityDenied
                | Kind::GuardFailed
                | Kind::StateRefused
                | Kind::EffectDenied
                | Kind::ConstraintViolated
        )
    }
}

/// One failed instruction, located.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Trap {
    pub kind: Kind,
    /// The declaration the trapping instruction was compiled from.
    pub at: Loc,
    /// The mnemonic, so a report can quote the instruction without the reader owning the opcode enum.
    pub op: &'static str,
    pub detail: String,
}

impl Trap {
    pub fn new(kind: Kind, at: Loc, op: &'static str, detail: impl Into<String>) -> Self {
        Trap {
            kind,
            at,
            op,
            detail: detail.into(),
        }
    }

    /// The report a person or a log should see. Runtime failures are rendered as errors, never as
    /// warnings: a call either happened or it did not.
    pub fn diagnostic(&self) -> Diagnostic {
        Diagnostic::error(
            self.kind.code(),
            self.at.clone(),
            format!("{}: {}", self.op, self.detail),
        )
        .with_hint(self.hint())
    }

    /// What to do about it, chosen by kind. A limit and a stale artifact have opposite remedies —
    /// raise the budget, or recompile — and a report that conflates them sends the reader away to guess.
    fn hint(&self) -> &'static str {
        match self.kind {
            Kind::StaleImage => "recompile the definition and reload its image",
            Kind::Steps | Kind::Depth | Kind::Rows => "narrow the operation or raise its limit",
            Kind::ArgumentMissing | Kind::ArgumentType => {
                "supply the argument the signature declares"
            }
            Kind::CapabilityDenied => "grant the capability, or call an operation the caller holds",
            Kind::GuardFailed => "the precondition was not met; change the call, not the runtime",
            Kind::TypeMismatch | Kind::StateRefused | Kind::Arithmetic => {
                "the definition or the state contradicts what the checker proved"
            }
            Kind::EffectDenied => "declare the effect in the operation's footprint",
            Kind::ConstraintViolated => {
                "the state breaks a declared invariant; correct the data or the rule"
            }
            Kind::Impact => "narrow the write, or raise --max-impact",
            Kind::OrderDisagrees => {
                "recompile: the plan and its dependency graph disagree about what to rebuild"
            }
            Kind::Panic => {
                "report it: an application definition must not be able to end the process"
            }
        }
    }
}

impl fmt::Display for Trap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.diagnostic())
    }
}

impl std::error::Error for Trap {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_trap_names_its_code_location_and_mnemonic() {
        let trap = Trap::new(
            Kind::GuardFailed,
            Loc::field(["operations", "add_stock"]),
            "TX.GUARD",
            "quantity >= 1 was false",
        );
        assert_eq!(trap.kind.code(), code::EXEC_GUARD_FAILED);
        assert_eq!(
            trap.to_string(),
            "error[UAR013] operations.add_stock: TX.GUARD: quantity >= 1 was false\n  help: the precondition was not met; change the call, not the runtime"
        );
    }

    #[test]
    fn every_runtime_code_is_distinct_and_mapped_once() {
        // The band is audited from this enum rather than from a list, so adding a kind without a code,
        // or re-using a code for two kinds, fails here instead of in a journal nobody can parse.
        let kinds = [
            Kind::StaleImage,
            Kind::Steps,
            Kind::Depth,
            Kind::Rows,
            Kind::ArgumentMissing,
            Kind::ArgumentType,
            Kind::CapabilityDenied,
            Kind::GuardFailed,
            Kind::TypeMismatch,
            Kind::Arithmetic,
            Kind::StateRefused,
            Kind::EffectDenied,
            Kind::ConstraintViolated,
            Kind::Impact,
            Kind::OrderDisagrees,
            Kind::Panic,
        ];
        let mut codes: Vec<&str> = kinds.iter().map(|k| k.code()).collect();
        codes.sort_unstable();
        assert_eq!(codes.len(), kinds.len(), "one code per kind");
        assert_eq!(
            codes
                .iter()
                .copied()
                .collect::<std::collections::HashSet<_>>()
                .len(),
            kinds.len(),
            "no code is shared"
        );
        for kind in kinds {
            assert!(
                code::ALL.contains(&kind.code()),
                "{kind:?} reports {} which is not reserved",
                kind.code()
            );
            assert!(
                code::is_runtime(kind.code()),
                "{kind:?} reports a code outside the runtime band"
            );
        }
    }

    #[test]
    fn an_engine_fault_is_not_reported_as_a_caller_fault() {
        // If a type mismatch were counted as the caller's problem, a definition the checker had accepted
        // would be blamed on the person who called it, and the pass that lied would stay unfixed.
        assert!(Kind::GuardFailed.is_caller_fault());
        assert!(Kind::ConstraintViolated.is_caller_fault());
        assert!(!Kind::TypeMismatch.is_caller_fault());
        assert!(!Kind::Panic.is_caller_fault());
        assert!(!Kind::StaleImage.is_caller_fault());
        // Neither dependency code is anyone's fault but the runtime's: an oversized closure is a budget this
        // build chose, and a plan that disagrees with its own graph is an artifact this build assembled.
        assert!(!Kind::Impact.is_caller_fault());
        assert!(!Kind::OrderDisagrees.is_caller_fault());
    }
}
