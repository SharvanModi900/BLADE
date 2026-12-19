//! The outcome vocabulary of a window: where it got to, what committing cost, and why a commit failed.
//!
//! [`Phase`] is the state machine [`Transaction`](super::Transaction) moves through; [`Receipt`] is what a
//! committed transaction hands back; [`Failure`] names which of the three engines refused. They live apart from
//! the window itself because they are the transaction's *results* — read by reporters and callers long after
//! the window is gone — rather than part of the state a commit mutates.

use std::fmt;

use crate::dependency::Delta;
use crate::diagnostic::{Diagnostic, code};
use crate::transaction::error::Error;

/// Where the window has got to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    /// The activation is running: facts may be absorbed and records staged.
    Open,
    /// The activation is over, so the write set is fixed and countable.
    Concluded,
    /// The records are on the log as one transaction.
    Committed,
    /// The log denied the belief, so the records were not appended. They are still staged, which is what makes
    /// [`Transaction::rollback`](super::Transaction::rollback) the right next ask.
    Refused,
    /// Nothing of this transaction survives.
    RolledBack,
}

impl Phase {
    /// Whether the transaction has an ending, so that asking it anything else is a caller's mistake rather than
    /// a decision waiting to be made.
    pub fn ended(self) -> bool {
        matches!(self, Phase::Committed | Phase::RolledBack)
    }
}

/// What a committed transaction put on the log, and what it cost to find out.
///
/// `believed` travels with `version` because the pair *is* the transaction: "read 6, produced 7" is the sentence
/// a later conflict is defined against, and it is also the sentence that distinguishes a commit from
/// [`Store::commit`](crate::memory::Store::commit)'s uncoordinated form, which can only say the second half.
///
/// `changes` is the third sentence — "and these are the facts it moved" — in the Dependency Engine's alphabet
/// rather than the store's, so a caller holding a graph can settle answers without reading the log. Not `Copy`
/// since milestone 6: a receipt now owns a set.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Receipt {
    /// The version the log acknowledges now.
    pub version: u64,
    /// The version this transaction read from, which the log agreed it held.
    pub believed: u64,
    /// The records the write set held.
    pub records: usize,
    /// The bytes the frame added.
    pub frame_bytes: usize,
    /// How many facts the read set held.
    pub reads: usize,
    /// How many of them were conclusions rather than answers from the graph.
    pub derived: usize,
    /// What became durable, as changes. Empty exactly when [`Receipt::records`] is, because the store maps the
    /// records it wrote and nothing else.
    pub changes: Delta,
}

impl Receipt {
    /// Whether anything became durable. A query that ran through the same window takes no version and appends no
    /// frame, and a report must be able to say that without claiming a transaction.
    pub fn wrote(&self) -> bool {
        self.records > 0
    }
}

/// Why a commit did not happen — which of the three parties refused.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Failure {
    /// The transaction engine refused the write set. The log is exactly as it was and the records are still
    /// staged, so the caller's remedy is [`Transaction::rollback`](super::Transaction::rollback) and then a fresh
    /// transaction.
    Refused(Error),
    /// The memory engine could not take the records: the file refused them, a record disagrees with the graph it
    /// describes, or the definition does not authorise what they write. This is the store's own code, not a
    /// transaction one, and the transaction's belief may well still be true — retrying it is a reasonable next ask
    /// where retrying a conflict is not.
    Store(crate::memory::Error),
    /// The Dependency Engine refused something about the derived answers this window is holding: an answer offered
    /// for a version the log has not acknowledged
    /// ([`DEP_ANSWER_UNCOMMITTED`](crate::diagnostic::code::DEP_ANSWER_UNCOMMITTED)), or one whose basis no longer
    /// matches the state ([`DEP_ANSWER_STALE`](crate::diagnostic::code::DEP_ANSWER_STALE)).
    ///
    /// A third arm rather than a fourth `Kind`, because a band is what tells a reader which engine to go and fix:
    /// UAR05x is the log's ordering, UAR04x is the file's integrity and UAR06x is a derived answer's trust. A
    /// dependency failure dressed as a store failure would send a reader to the journal for a problem that lives
    /// in a cache — and the store already has to hold both kinds at once, which is what
    /// [`Integrity`](crate::memory::Integrity) is for.
    Reactive(crate::dependency::Error),
}

impl Failure {
    /// Whether asking again, against the current state, can succeed.
    pub fn is_caller_fault(&self) -> bool {
        match self {
            Failure::Refused(error) => error.kind.is_caller_fault(),
            Failure::Store(error) => error.kind.is_caller_fault(),
            Failure::Reactive(error) => error.kind.is_caller_fault(),
        }
    }

    /// The code a report prints, so a transaction failure, a store failure and a dependency failure are told
    /// apart by their bands rather than by which `Result` arm they arrived in.
    pub fn code(&self) -> &'static str {
        match self {
            Failure::Refused(error) => error.kind.code(),
            Failure::Store(error) => error.kind.code(),
            Failure::Reactive(error) => error.kind.code(),
        }
    }

    /// Which subsystem's reserved band the reported code sits in.
    ///
    /// Worked out from the code rather than from the arm, so a test that asks whether a `Reactive` failure
    /// reports from the dependency band is proving the mapping instead of restating it. `None` means a kind
    /// reported a code no band reserves, which is this build's bug. The suites that trigger every code in all
    /// three bands are the audit that notices, which is why the mapping is derived here rather than stated per arm.
    pub fn band(&self) -> Option<&'static str> {
        let reported = self.code();
        [
            ("transaction", code::TRANSACTION),
            ("memory", code::MEMORY),
            ("dependency", code::DEPENDENCY),
        ]
        .into_iter()
        .find(|(_, band)| band.contains(&reported))
        .map(|(name, _)| name)
    }

    pub fn diagnostic(&self) -> Diagnostic {
        match self {
            Failure::Refused(error) => error.diagnostic(),
            Failure::Store(error) => error.diagnostic(),
            Failure::Reactive(error) => error.diagnostic(),
        }
    }
}

/// The refusal, in the form a report prints.
///
/// Rendering the diagnostic rather than the enum keeps the band code in front (`UAR050[...]`) and makes the
/// two arms read the same way, which is what a coordinator needs: it has to say *why* a commit did not
/// happen, and which of the two engines said it.
impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.diagnostic())
    }
}

impl std::error::Error for Failure {}
