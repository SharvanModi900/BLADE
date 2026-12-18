//! What the Dependency Engine says when an answer cannot be trusted, and which code it reports under.
//!
//! # A refusal to serve is not a trap
//!
//! [`Trap`](crate::execution::Trap) reports that *one instruction* met state the plan did not expect, and it
//! carries the declaration to blame. The three failures here are different in kind: they are judgements about a
//! derived answer the runtime is holding, reached by comparing that answer against the cells it was computed
//! from. An integrity check runs where no instruction exists to blame — the activation that produced the answer
//! may be long gone, and the caller asking now did nothing wrong. That is the same split that gives
//! [`memory`](crate::memory) its own [`Error`](crate::memory::Error), and it is why these codes are carried by
//! this type rather than by [`crate::execution::Kind`].
//!
//! Only one of the three is a caller's fault. The other two mean this build's own cache disagrees with the
//! state, and the honest response is to report it while refusing to serve, because an application that
//! silently recomputes is an application that has stopped testing its invalidation.
//!
//! # Nothing here heals
//!
//! There is deliberately no method that drops a diverged entry and re-derives it. A stale entry has a correct
//! repair (recompute, and the basis check will pass). A *diverged* entry means the recomputation and the cached
//! answer disagreed while every basis cell still matched, which is a bug in this build — healing it would hide
//! the only evidence of where it lives.

use std::fmt;

use crate::diagnostic::{Diagnostic, Loc, code};

/// Which promise about a derived answer could not be kept.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Kind {
    /// A cell the answer was computed from no longer holds what it held then.
    AnswerStale,
    /// The basis still holds, but re-evaluating the derivation disagrees with the answer on file.
    AnswerDiverged,
    /// The answer was computed at a version the log has not acknowledged.
    AnswerUncommitted,
}

impl Kind {
    /// The reserved code this failure reports under.
    pub fn code(self) -> &'static str {
        match self {
            Kind::AnswerStale => code::DEP_ANSWER_STALE,
            Kind::AnswerDiverged => code::DEP_ANSWER_DIVERGED,
            Kind::AnswerUncommitted => code::DEP_ANSWER_UNCOMMITTED,
        }
    }

    /// Whether the remedy lies with the caller rather than with this build's own reasoning.
    ///
    /// Only a coordinator that offered an answer for caching before the log acknowledged its version can fix
    /// the refusal by asking again, differently. A stale answer is normal traffic — the cache reports it so the
    /// caller recomputes — but a *diverged* one means two evaluations of one declaration over one state
    /// disagreed, which no caller can repair.
    pub fn is_caller_fault(self) -> bool {
        matches!(self, Kind::AnswerUncommitted)
    }

    fn hint(self) -> &'static str {
        match self {
            Kind::AnswerStale => "recompute it: the cells it was read from have moved since",
            Kind::AnswerDiverged => {
                "report this build: the derivation gave two answers over the same cells"
            }
            Kind::AnswerUncommitted => {
                "commit first, or recompute at an acknowledged version: an answer about a state that \
                 does not exist cannot be an answer"
            }
        }
    }
}

/// One refused judgement about a derived answer, located at the declaration or instance it concerns.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Error {
    pub kind: Kind,
    /// Where the refusal points: the instance whose answer is in question, or the whole cache.
    pub at: Loc,
    /// The mnemonic-shaped part: `basis`, `answer`, `version`. A report quotes it so a reader knows which
    /// promise broke without owning the code that detected it.
    pub site: &'static str,
    pub detail: String,
}

impl Error {
    pub fn new(kind: Kind, at: Loc, site: &'static str, detail: impl Into<String>) -> Self {
        Error {
            kind,
            at,
            site,
            detail: detail.into(),
        }
    }

    /// The engine's own verdict, rendered as a diagnostic so `--json` and the text report show the same code,
    /// location and hint a compile-time rejection shows.
    pub fn diagnostic(&self) -> Diagnostic {
        Diagnostic::error(
            self.kind.code(),
            self.at.clone(),
            format!("{}: {}", self.site, self.detail),
        )
        .with_hint(self.kind.hint())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.diagnostic())
    }
}

impl std::error::Error for Error {}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every kind, in code order, so a new variant cannot skip this file's audits.
    const KINDS: [Kind; 3] = [
        Kind::AnswerStale,
        Kind::AnswerDiverged,
        Kind::AnswerUncommitted,
    ];

    #[test]
    fn every_dependency_kind_reports_inside_the_dependency_sub_range() {
        // Three of the five codes in the band are carried here, because no instruction is at fault. The other
        // two belong to a trap — an instruction met a schedule it cannot run — and `execution`'s own audit
        // (`tests/execution.rs`) is what proves they are mapped exactly once. This module may not name
        // `crate::execution::Kind`, even in a test: the assertion that dependency sits below execution is
        // worthless if dependency imports it to make it.
        let carried = [
            Kind::AnswerStale.code(),
            Kind::AnswerDiverged.code(),
            Kind::AnswerUncommitted.code(),
        ];
        let traps = [code::DEP_IMPACT_LIMIT, code::DEP_ORDER_DISAGREES];
        assert_eq!(
            carried.len() + traps.len(),
            code::DEPENDENCY.len(),
            "one code per failure this module can report"
        );
        for reported in carried {
            assert!(
                code::DEPENDENCY.contains(&reported),
                "{reported} is not a reserved dependency code"
            );
            assert!(
                !code::EXECUTION.contains(&reported),
                "{reported} is carried here and by an instruction"
            );
        }
        for reported in traps {
            assert!(
                code::DEPENDENCY.contains(&reported),
                "{reported} is not a reserved dependency code"
            );
        }
    }

    #[test]
    fn no_dependency_code_belongs_to_another_subsystem() {
        for code in code::DEPENDENCY {
            assert!(
                !code::MEMORY.contains(code),
                "the dependency band borrows a memory code: {code}"
            );
            assert!(
                !code::TRANSACTION.contains(code),
                "the dependency band borrows a transaction code: {code}"
            );
            assert!(
                !code::EXECUTION.contains(code),
                "the dependency band borrows an execution code: {code}"
            );
        }
    }

    #[test]
    fn only_an_uncommitted_answer_blames_the_caller() {
        // A stale answer is what a cache is *for*: the caller recomputes and nothing is wrong. A diverged
        // answer means this build evaluated one declaration two ways.
        assert!(!Kind::AnswerStale.is_caller_fault());
        assert!(!Kind::AnswerDiverged.is_caller_fault());
        assert!(Kind::AnswerUncommitted.is_caller_fault());
    }

    #[test]
    fn every_kind_has_a_hint_that_says_who_to_call() {
        for kind in KINDS {
            let error = Error::new(kind, Loc::Whole, "cache", "the detail");
            let hint = error
                .diagnostic()
                .hint
                .expect("every refusal says what to do about it");
            assert!(!hint.is_empty(), "{kind:?} hints at nothing");
            assert_eq!(error.diagnostic().code, kind.code());
            assert_eq!(
                error.diagnostic().severity,
                crate::diagnostic::Severity::Error
            );
        }
    }

    #[test]
    fn the_report_names_the_site_and_keeps_the_detail() {
        let error = Error::new(
            Kind::AnswerStale,
            Loc::field(["instances", "#product:3"]),
            "basis",
            "the field 'shop.prop.product.stock' of #product:3 now holds 7, not 9",
        );
        let rendered = error.to_string();
        assert!(rendered.contains("UAR062"), "{rendered}");
        assert!(rendered.contains("basis"), "{rendered}");
        assert!(rendered.contains("product.stock"), "{rendered}");
    }
}
