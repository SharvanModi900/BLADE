//! What the Experience Engine says when a frame cannot be drawn, and which code it reports under.
//!
//! # Two refusals, and why there are only two
//!
//! Everything else that can go wrong while a view is being shown is somebody else's verdict. A binding whose
//! element the loaded definition no longer declares is [`StaleImage`](crate::execution::Kind::StaleImage),
//! because an instruction met it; a state that cannot be opened is a
//! [`memory`](crate::memory) failure; an answer the machine refused to compute is a
//! [`dependency`](crate::dependency) one. The renderer's own two questions are about the *frame*: can these
//! columns fit in the width asked for, and does the row the caller pointed at exist among the rows being shown.
//! Both are answerable from the layout alone, which is exactly why they are the only two.
//!
//! A subsystem that gains codes because its authors expected to need them is how a band turns into a list of
//! failures nobody has met. `tests/experience.rs` is the audit that keeps this list honest in both directions:
//! every code here fires from a real ask, and neither of them belongs to another engine.
//!
//! # Both are the caller's, and neither is the application's
//!
//! A frame that is too narrow, or a selection past the last row, is a mistake about *this invocation* — the
//! definition, the state and the answers are all exactly as they were. So both kinds report
//! [`is_caller_fault`](Kind::is_caller_fault), and the hint names the option to change rather than the
//! declaration to fix.

use std::fmt;

use crate::diagnostic::{Diagnostic, Loc, code};

/// Which ask about the frame could not be honoured.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Kind {
    /// The view's columns do not fit the requested width, even at the smallest legal column.
    TooWide,
    /// The selected row is not among the rows this frame shows.
    SelectStale,
}

impl Kind {
    /// The reserved code this refusal reports under.
    pub fn code(self) -> &'static str {
        match self {
            Kind::TooWide => code::UI_FRAME_TOO_WIDE,
            Kind::SelectStale => code::UI_SELECT_STALE,
        }
    }

    /// Whether the remedy lies with whoever asked for the frame.
    ///
    /// It always does. A renderer decides nothing about state, so it can only be disappointed by an ask, and an
    /// ask is the caller's to change.
    pub fn is_caller_fault(self) -> bool {
        true
    }

    fn hint(self) -> &'static str {
        match self {
            Kind::TooWide => {
                "widen the frame, or shorten the labels the view declares: a column is as wide as its header"
            }
            Kind::SelectStale => {
                "count the rows the frame shows: a selection names one of them, and a write reaches rows now"
            }
        }
    }
}

/// One frame that could not be drawn, located at the view or column at fault.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Error {
    pub kind: Kind,
    /// Where the refusal points: the view whose frame was asked for, or the column that would not fit.
    pub at: Loc,
    /// The mnemonic-shaped part: `width`, `select`. A report quotes it so a reader knows which ask failed.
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

    /// Whether whoever asked for this frame is the one to change the ask. See [`Kind::is_caller_fault`].
    pub fn is_caller_fault(&self) -> bool {
        self.kind.is_caller_fault()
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
    const KINDS: [Kind; 2] = [Kind::TooWide, Kind::SelectStale];

    #[test]
    fn the_experience_band_is_exactly_what_this_module_can_refuse() {
        // A code reserved and never reported is a promise about a failure nobody has met. The other direction —
        // a Kind with no reserved code — is caught here too, by counting.
        let carried: Vec<&'static str> = KINDS.iter().map(|kind| kind.code()).collect();
        let mut reserved: Vec<&'static str> = code::EXPERIENCE.to_vec();
        reserved.sort_unstable();
        let mut sorted = carried.clone();
        sorted.sort_unstable();
        assert_eq!(
            sorted, reserved,
            "one code per refusal this engine can make"
        );
        for reported in carried {
            assert!(code::ALL.contains(&reported), "{reported} is not reserved");
            assert!(
                code::is_runtime(reported),
                "{reported} is a runtime verdict"
            );
        }
    }

    #[test]
    fn an_experience_refusal_blames_no_other_engine() {
        for kind in KINDS {
            let reported = kind.code();
            assert!(
                !code::EXECUTION.contains(&reported)
                    && !code::MEMORY.contains(&reported)
                    && !code::TRANSACTION.contains(&reported)
                    && !code::DEPENDENCY.contains(&reported),
                "{reported} is carried by another subsystem as well"
            );
        }
    }

    #[test]
    fn every_kind_says_which_option_to_change() {
        for kind in KINDS {
            let error = Error::new(kind, Loc::field(["view", "counter"]), "width", "the detail");
            assert!(kind.is_caller_fault(), "{kind:?}");
            let diagnostic = error.diagnostic();
            assert_eq!(diagnostic.code, kind.code());
            assert!(
                !diagnostic.hint.unwrap_or_default().is_empty(),
                "{kind:?}: a refusal must say what to do about it"
            );
        }
    }
}
