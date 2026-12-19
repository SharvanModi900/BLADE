//! What a store says when it cannot answer, and which code it reports under.
//!
//! # A store failure is not a trap
//!
//! [`Trap`](crate::execution::Trap) reports that *one instruction* met state that did not match the plan's
//! assumption, and it carries the declaration it came from. A memory failure is a different event: the
//! graph itself could not be produced, so there is no plan, no instruction and often no definition loaded
//! yet — recovery happens before activation. Conflating the two would force every durability fault through
//! an execution error type that has no way to say "the log's fourth transaction has a bad checksum".
//!
//! The split also decides who acts. [`Kind::is_caller_fault`] separates the faults a caller can remedy
//! (a different application's state, a value the schema rejects) from the ones that mean the persisted
//! bytes are damaged or that this build cannot read them — where the only safe action is to stop rather
//! than to guess at a graph and hand it to an application as its own.
//!
//! # Nothing here repairs
//!
//! Every variant refuses. There is deliberately no "skip the bad record and keep going" mode: a journal
//! that silently drops a committed transaction has turned a recoverable accident into silent data loss,
//! and the caller cannot be told afterwards which fact went missing.

use std::fmt;

use crate::diagnostic::{Diagnostic, Loc, code};

/// Which promise about the state could not be kept.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Kind {
    /// The bytes could not be read at all.
    Unreadable,
    /// The bytes could not be written or flushed.
    Unwritable,
    /// The format version is one this build does not know.
    FormatUnsupported,
    /// The persisted identities were minted by a different fingerprinting scheme.
    SchemeMismatch,
    /// The state belongs to a different application.
    AppMismatch,
    /// The state was written by a different version of the application.
    VersionMismatch,
    /// A record that claimed to be whole was not.
    RecordCorrupt,
    /// A value cannot be written down: absence, or nesting past the format's limit.
    ValueUnencodable,
    /// A record names a field the definition does not declare.
    FieldUndeclared,
    /// A record stores a derived property.
    DerivedStored,
    /// Two records mint the same instance identity.
    IdentityReused,
    /// A record names an instance, or an edge endpoint, that the state never held.
    Dangling,
    /// A promised digest does not match the bytes it covered.
    DigestMismatch,
    /// A stored value does not satisfy the declaration it was written against.
    TypeRefused,
    /// A derived index disagrees with a rebuild from authoritative regions.
    IndexDiverged,
    /// A record is too large to frame.
    RecordTooLarge,
    /// Another process is inside the store directory, holding the claim this one would need.
    InUse,
    /// This handle was opened to report a state, so it is not allowed to put bytes in the directory.
    ReadOnly,
}

impl Kind {
    /// The reserved code this failure reports under.
    pub fn code(self) -> &'static str {
        match self {
            Kind::Unreadable => code::MEM_UNREADABLE,
            Kind::Unwritable => code::MEM_UNWRITABLE,
            Kind::FormatUnsupported => code::MEM_FORMAT_UNSUPPORTED,
            Kind::SchemeMismatch => code::MEM_SCHEME_MISMATCH,
            Kind::AppMismatch => code::MEM_APP_MISMATCH,
            Kind::VersionMismatch => code::MEM_VERSION_MISMATCH,
            Kind::RecordCorrupt => code::MEM_RECORD_CORRUPT,
            Kind::ValueUnencodable => code::MEM_VALUE_UNENCODABLE,
            Kind::FieldUndeclared => code::MEM_FIELD_UNDECLARED,
            Kind::DerivedStored => code::MEM_DERIVED_STORED,
            Kind::IdentityReused => code::MEM_IDENTITY_REUSED,
            Kind::Dangling => code::MEM_EDGE_DANGLING,
            Kind::DigestMismatch => code::MEM_DIGEST_MISMATCH,
            Kind::TypeRefused => code::MEM_TYPE_REFUSED,
            Kind::IndexDiverged => code::MEM_INDEX_DIVERGED,
            Kind::RecordTooLarge => code::MEM_RECORD_TOO_LARGE,
            Kind::InUse => code::MEM_STORE_LOCKED,
            Kind::ReadOnly => code::MEM_READ_ONLY,
        }
    }

    /// Whether the remedy lies with the caller rather than with the persisted bytes or this build.
    ///
    /// The distinction matters because the two answers are opposite in practice: a caller fault means
    /// "ask again, differently", and anything else means "do not touch this store until it is understood".
    pub fn is_caller_fault(self) -> bool {
        matches!(
            self,
            Kind::AppMismatch
                | Kind::VersionMismatch
                | Kind::FieldUndeclared
                | Kind::DerivedStored
                | Kind::TypeRefused
                | Kind::ValueUnencodable
                | Kind::RecordTooLarge
                // The one caller fault in which nothing about the caller's *request* was wrong: what makes it
                // retryable is that the other process owns nothing over this one. Its claim is a handle, so it
                // is gone when the other process is, and asking again is precisely the right action — unlike
                // every non-caller fault here, which no amount of asking can clear.
                | Kind::InUse
                | Kind::ReadOnly
        )
    }

    fn hint(self) -> &'static str {
        match self {
            Kind::Unreadable => {
                "check the path: a store is a directory holding a journal, not a file"
            }
            Kind::Unwritable => "the store must be writable for a commit to be possible at all",
            Kind::FormatUnsupported => "use a runtime that knows this format, or start a new store",
            Kind::SchemeMismatch => "recompile and re-initialize: identities cannot be translated",
            Kind::AppMismatch => "point --state at this application's own directory",
            Kind::VersionMismatch => "migrate the state, or use a store for this version",
            Kind::RecordCorrupt => {
                "the log is damaged past the last good commit; restore a snapshot"
            }
            Kind::ValueUnencodable => {
                "absence is stored as the removal of a cell, never as a value"
            }
            Kind::FieldUndeclared => "the definition changed under this state: migrate or discard",
            Kind::DerivedStored => "a derived property has no storage; delete the record's field",
            Kind::IdentityReused => "two transactions claim one instance; the log was spliced",
            Kind::Dangling => "instances and edges are created before anything may refer to them",
            Kind::DigestMismatch => {
                "the checkpoint or transaction lied about its contents; do not trust it"
            }
            Kind::TypeRefused => {
                "the value no longer satisfies its declaration; migrate deliberately"
            }
            Kind::IndexDiverged => "rebuild the derived indexes; they are answers, not facts",
            Kind::RecordTooLarge => {
                "one transaction must fit the log's frame; split the write into batches"
            }
            Kind::InUse => {
                "nothing is wrong with the store: finish or close the other process, then ask again"
            }
            Kind::ReadOnly => {
                "this handle was opened to report the store; open it for writing to change it"
            }
        }
    }
}

/// One failed store operation, located at the record or region that caused it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Error {
    pub kind: Kind,
    /// Where the failure was met: a journal position, a snapshot name, or the whole store.
    pub at: Loc,
    /// The mnemonic-shaped part: `journal`, `snapshot`, `index`, `replay`. A report quotes it so the
    /// reader knows which file to look at without owning the code that produced the failure.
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

    /// An I/O failure, keeping the operating system's sentence. The OS said something specific — "access
    /// is denied" and "the file exists" lead to different repairs — and dropping it would make the report
    /// a riddle.
    pub fn io(
        kind: Kind,
        at: Loc,
        site: &'static str,
        path: &std::path::Path,
        error: &std::io::Error,
    ) -> Self {
        Error::new(
            kind,
            at,
            site,
            format!("{}: {}", display_io(error), path.display()),
        )
    }

    /// The store's own verdict, rendered as a diagnostic so `--json` and the text report show the same
    /// code, location and hint a compile-time rejection shows.
    pub fn diagnostic(&self) -> Diagnostic {
        Diagnostic::error(
            self.kind.code(),
            self.at.clone(),
            format!("{}: {}", self.site, self.detail),
        )
        .with_hint(self.kind.hint())
    }
}

fn display_io(error: &std::io::Error) -> String {
    match error.kind() {
        std::io::ErrorKind::NotFound => "not found".to_string(),
        std::io::ErrorKind::PermissionDenied => "permission denied".to_string(),
        other => other.to_string(),
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.diagnostic())
    }
}

impl std::error::Error for Error {}

/// What a store says when it has checked *itself* and one of the two things it holds is wrong.
///
/// Two arms, because a store's self-check touches two subsystems' promises and the codes they report are
/// reserved apart. [`Kind::IndexDiverged`] is a memory code: a derived structure this build
/// computes from authoritative regions disagrees with a rebuild. [`DEP_ANSWER_STALE`](crate::diagnostic::code::DEP_ANSWER_STALE)
/// and its siblings are dependency codes: a derived *answer* — evaluated from a definition this layer may not
/// read — no longer matches the state it was read from. Squashing the second into the first would put UAR06x in
/// the memory band, and a band is the only thing that tells a reader which engine to go and fix.
///
/// The alternative was making `Store::verify` return a `Result` over an error type both engines import, which is
/// a dependency on nothing: neither engine can name the other's failure without a layer above holding both.
/// `Store` is that layer, so the wrapper lives here and each arm keeps its own code, location and hint.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Integrity {
    /// The log, the records or the indexes: what this subsystem owns.
    Store(Error),
    /// A cached derived answer, which is the dependency engine's judgement about a state this store is holding.
    Reactive(crate::dependency::Error),
}

impl Integrity {
    /// The code the failure reports under, whichever band it came from.
    pub fn code(&self) -> &'static str {
        match self {
            Integrity::Store(error) => error.kind.code(),
            Integrity::Reactive(error) => error.kind.code(),
        }
    }

    pub fn diagnostic(&self) -> Diagnostic {
        match self {
            Integrity::Store(error) => error.diagnostic(),
            Integrity::Reactive(error) => error.diagnostic(),
        }
    }

    /// Whether the remedy lies with the caller. A damaged log and a stale cached answer both say *no*: one
    /// needs a person, and the other is what a cache is for.
    pub fn is_caller_fault(&self) -> bool {
        match self {
            Integrity::Store(error) => error.kind.is_caller_fault(),
            Integrity::Reactive(error) => error.kind.is_caller_fault(),
        }
    }
}

impl From<Error> for Integrity {
    fn from(error: Error) -> Self {
        Integrity::Store(error)
    }
}

impl From<crate::dependency::Error> for Integrity {
    fn from(error: crate::dependency::Error) -> Self {
        Integrity::Reactive(error)
    }
}

impl fmt::Display for Integrity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.diagnostic())
    }
}

impl std::error::Error for Integrity {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_memory_kind_reports_inside_the_memory_sub_range() {
        let kinds = [
            Kind::Unreadable,
            Kind::Unwritable,
            Kind::FormatUnsupported,
            Kind::SchemeMismatch,
            Kind::AppMismatch,
            Kind::VersionMismatch,
            Kind::RecordCorrupt,
            Kind::ValueUnencodable,
            Kind::FieldUndeclared,
            Kind::DerivedStored,
            Kind::IdentityReused,
            Kind::Dangling,
            Kind::DigestMismatch,
            Kind::TypeRefused,
            Kind::IndexDiverged,
            Kind::RecordTooLarge,
            Kind::InUse,
            Kind::ReadOnly,
        ];
        // One code in the band is not a refusal. `UAR046` warns about a definition fingerprint, which this engine
        // cannot compute — it holds records and no IR — so it is reported by whoever has both a store and a
        // definition, and never through a `Kind`. Listed rather than dropped, so the band stays fully accounted
        // for and a warning cannot quietly turn into a refusal without this test noticing.
        let warned = [code::MEM_LOGIC_CHANGED];
        assert_eq!(
            kinds.len() + warned.len(),
            code::MEMORY.len(),
            "one code per kind, plus the warnings no kind reports"
        );
        for reported in warned {
            assert!(
                code::MEMORY.contains(&reported)
                    && !kinds.iter().any(|kind| kind.code() == reported),
                "{reported} is reserved here and refused by nothing, which is what a warning looks like"
            );
        }
        for kind in kinds {
            let reported = kind.code();
            assert!(
                code::MEMORY.contains(&reported),
                "{kind:?} reports {reported}, which is not a reserved memory code"
            );
            assert!(
                !code::EXECUTION.contains(&reported),
                "{kind:?} reports {reported}, which the execution engine owns"
            );
            assert!(
                !code::DEPENDENCY.contains(&reported),
                "{kind:?} reports {reported}, which the dependency engine owns"
            );
        }
    }

    #[test]
    fn a_stored_failure_and_a_derived_answer_failure_keep_their_bands_apart() {
        // The one place memory reports both, and the claim the split exists for: a reader of the code knows
        // which engine to fix. An index is memory's to rebuild; an answer is not memory's to evaluate.
        let stored = Integrity::from(Error::new(
            Kind::IndexDiverged,
            Loc::field(["index"]),
            "index",
            "the index disagrees with a rebuild",
        ));
        let reactive = Integrity::from(crate::dependency::Error::new(
            crate::dependency::Kind::AnswerStale,
            Loc::field(["reactive"]),
            "store",
            "the basis moved",
        ));
        assert_eq!(stored.code(), code::MEM_INDEX_DIVERGED);
        assert_eq!(reactive.code(), code::DEP_ANSWER_STALE);
        assert!(
            !stored.is_caller_fault() && !reactive.is_caller_fault(),
            "neither is fixed by asking again: one is damage, the other is a cache working"
        );
        assert!(
            Integrity::from(crate::dependency::Error::new(
                crate::dependency::Kind::AnswerUncommitted,
                Loc::Whole,
                "store",
                "a version the log has not proved",
            ))
            .is_caller_fault(),
            "the exception is a coordinator's ordering mistake, and it survives the wrapper"
        );
        assert!(
            stored.to_string().contains("UAR044") && reactive.to_string().contains("UAR062"),
            "{} / {}",
            stored,
            reactive
        );
    }

    #[test]
    fn two_failures_one_actor_apart() {
        // A caller pointing --state at another application's directory and a log with a damaged record both
        // stop the call. Only one of them can be fixed by asking again.
        assert!(Kind::AppMismatch.is_caller_fault());
        assert!(!Kind::RecordCorrupt.is_caller_fault());
        assert!(!Kind::DigestMismatch.is_caller_fault());
        assert!(
            !Kind::Dangling.is_caller_fault(),
            "a spliced log is damage, not a bad ask"
        );
        assert!(!Kind::Unwritable.is_caller_fault());
        assert!(
            Kind::ReadOnly.is_caller_fault(),
            "a write through a reporting handle is the caller's own mistake, and it has a fix"
        );
        assert!(
            Kind::InUse.is_caller_fault(),
            "a busy store is the rare fault that clears by asking again later"
        );
    }

    #[test]
    fn every_kind_has_a_hint_that_says_who_to_call() {
        let kinds = [
            Kind::Unreadable,
            Kind::Unwritable,
            Kind::FormatUnsupported,
            Kind::SchemeMismatch,
            Kind::AppMismatch,
            Kind::VersionMismatch,
            Kind::RecordCorrupt,
            Kind::ValueUnencodable,
            Kind::FieldUndeclared,
            Kind::DerivedStored,
            Kind::IdentityReused,
            Kind::Dangling,
            Kind::DigestMismatch,
            Kind::TypeRefused,
            Kind::IndexDiverged,
            Kind::RecordTooLarge,
            Kind::InUse,
            Kind::ReadOnly,
        ];
        for kind in kinds {
            let error = Error::new(kind, Loc::Whole, "test", "the detail");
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
    fn the_report_names_the_site_and_keeps_the_operating_systems_sentence() {
        let error = Error::new(
            Kind::Unreadable,
            Loc::field(["journal"]),
            "journal",
            "not found: the store is empty",
        );
        let rendered = error.to_string();
        assert!(rendered.contains("UAR030"), "{rendered}");
        assert!(rendered.contains("journal"), "{rendered}");
        assert!(
            error
                .diagnostic()
                .hint
                .as_deref()
                .is_some_and(|hint| !hint.is_empty()),
            "every refusal says what to do about it"
        );
    }
}
