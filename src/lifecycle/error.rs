//! What the Lifecycle Engine says when a store will not come up, and whose finding it is.
//!
//! # A refusal before an activation, which is a third kind of failure
//!
//! [`crate::execution::Trap`] reports that one instruction met state the plan did not expect.
//! [`crate::memory::Error`] reports that a file is not what it claims to be. Neither describes what happens
//! here: a process holding a definition and a directory has to *decide* what the directory is, and the decision
//! can come out as a refusal that blames no instruction (nothing ran) and finds no damage (the log replays
//! byte-perfectly). That is why this band exists at all, and why it is deliberately narrow.
//!
//! # Most refusals are not this engine's to rename
//!
//! Four of the six conditions `classify` weighs are the Memory Engine's own findings — a format it cannot read, a
//! scheme that makes every identity mean something else, another application's directory, a schema version that
//! moved. Those arrive as [`crate::memory::Error`] and are carried by [`Failure::Store`] with their code intact.
//! Minting a `UAR08x` twin for each would split one failure across two bands, which is exactly how a reader ends
//! up at the wrong engine: a person told `UAR083 the application differs` has no reason to go and look at a
//! journal header, and the journal header is where the truth is.
//!
//! A fifth is nobody's but the Transaction Engine's. A migration rides one [transaction](super::migrate), so the
//! race the design exists to lose safely — another process carrying the same store first — is settled by the
//! commit probe and arrives here as [`crate::transaction::Failure`] reporting `UAR050` or `UAR051`. A second
//! process now usually never reaches that race: the directory's claim ([`Lock`](crate::memory::Lock)) refuses it
//! at open as `UAR047`, before either migration runs. The probe stays because it is what catches the writers a
//! claim cannot see — one opening `state.uamj` directly, or one on a platform taking the fallback described in
//! [`lock`](crate::memory::lock) — and because a lost race must still cost nothing. It is carried by
//! [`Failure::Transaction`] for the same reason `UAR034` is: the refusal is a decision about a write set, its
//! remedy is already correct, and lifecycle can add nothing to it but the fact that it was a migration that lost.
//!
//! [`Failure::Lifecycle`] therefore holds only what lifecycle decides by itself. There are four such decisions,
//! and all four are about a declared migration: that the gap is in the storage format rather than in the schema
//! ([`Kind::FormatUnmigratable`], which no migration can cross because a migration changes what records mean and
//! the grammar is what makes them records at all), that the alias a migration would walk is not unique
//! ([`Kind::AliasAmbiguous`]), that it is unique but this build cannot carry state along it
//! ([`Kind::RenameUnsupported`]), and that the walk was carried and the state at the end of it is not one this
//! definition authorises ([`Kind::MigrationIncomplete`]). The last three are refused before a byte is written, so
//! a migration that cannot be completed leaves the log exactly as it found it.
//!
//! [`Failure::Integrity`] is the third case, and it belongs to ending a session rather than starting one: a
//! store whose derived half disagrees with its own state is not a store worth taking a checkpoint of. The
//! failure is the Memory Engine's to name ([`Integrity`](crate::memory::Integrity) keeps the two bands apart),
//! and lifecycle's decision is to refuse to promote it into a recovery point.
//!
//! # Nothing here heals
//!
//! There is no method that repairs a refused store, and no flag that means "open it anyway". A state read past a
//! contradiction is a plausible wrong answer, which is the failure mode the whole engine exists to prevent.

use std::fmt;

use crate::diagnostic::{Diagnostic, Loc, code};

/// Which lifecycle promise could not be kept.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// A store was asked to be carried into this build across a storage format this build cannot read.
    FormatUnmigratable,
    /// A migration was declared, and the rename it states does not name one concept: the walk out of a version
    /// forks, two renames land on one identity, a rename's target is another rename's source, or its source is
    /// still declared by the version it renames into.
    AliasAmbiguous,
    /// A rename is unique and this build still cannot move state along it: a unit rename, a rename crossing its
    /// owner or its kind, or a stored value the target's declaration rejects.
    RenameUnsupported,
    /// The declared renames were applied and the state that resulted holds a fact this definition does not.
    MigrationIncomplete,
}

impl Kind {
    /// The reserved code this failure reports under.
    pub fn code(self) -> &'static str {
        match self {
            Kind::FormatUnmigratable => code::LIF_FORMAT_UNMIGRATABLE,
            Kind::AliasAmbiguous => code::LIF_ALIAS_AMBIGUOUS,
            Kind::RenameUnsupported => code::LIF_RENAME_UNSUPPORTED,
            Kind::MigrationIncomplete => code::LIF_MIGRATION_INCOMPLETE,
        }
    }

    /// Whether the remedy lies with the caller rather than with the persisted bytes or this build.
    ///
    /// Three of the four are the author's own declaration being wrong, and a declaration is something the caller
    /// can edit: a name that answers to two renames, a rename this build cannot carry, a migration that leaves a
    /// field undeclared. Asking again is hopeless; asking *differently* — with a migration that states the step
    /// the state actually needs — succeeds, which is what makes those three caller faults.
    /// [`Kind::FormatUnmigratable`] is not: the remedy is a build that reads those bytes, and no edit of a
    /// definition reaches it. The carried memory refusals are judged by [`crate::memory::Kind::is_caller_fault`]
    /// instead, which is why this sits on the kind and not on [`Failure`].
    pub fn is_caller_fault(self) -> bool {
        match self {
            Kind::FormatUnmigratable => false,
            Kind::AliasAmbiguous | Kind::RenameUnsupported | Kind::MigrationIncomplete => true,
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Kind::FormatUnmigratable => {
                "carry the state across with the build that reads that format: a migration moves meaning, \
                 and never bytes"
            }
            Kind::AliasAmbiguous => {
                "state one rename per identity in the migration: a step that moves a name twice, or onto a \
                 name still declared, leaves the log unable to say which fact a cell holds"
            }
            Kind::RenameUnsupported => {
                "this build carries property, relation-attribute, view and element renames; a unit rename \
                 would have to mint new instance identities, and a type change is not a rename"
            }
            Kind::MigrationIncomplete => {
                "add the rename this migration is missing, or discard the state: a migration must account \
                 for every fact the old version could store"
            }
        }
    }
}

/// One lifecycle refusal, located at the header field or the directory it concerns.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Error {
    pub kind: Kind,
    /// Where the refusal points: a header field, or the directory as a whole.
    pub at: Loc,
    /// The mnemonic-shaped part: `startup`, `migration`. A report quotes it so a reader knows which promise
    /// broke without owning the code that detected it.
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
    /// location and hint that a compile-time rejection shows.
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

/// Why a store did not come up, or did not come down cleanly.
///
/// Four arms and not one enum of nine codes, because the band a reader is sent to differs: `UAR03x`–`UAR04x`
/// means go and look at a file, `UAR05x` means a commit decision refused the write set, `UAR08x` means this build
/// and this directory were never going to agree, and `UAR04x`/`UAR06x` from the integrity half means a structure
/// this process built disagrees with the state it was built from. A lifecycle refusal dressed in a memory code
/// would send a person to a journal for a decision the lifecycle made about it, which is the mistake
/// [`crate::transaction::Failure`] names a third arm to avoid.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Failure {
    /// Lifecycle decided this: the pair of directory and definition cannot be brought together here.
    Lifecycle(Error),
    /// The Memory Engine refused the directory, or could not read it. Its own code, its own words, its own
    /// remedy — carried rather than restated.
    Store(crate::memory::Error),
    /// A store this build is holding disagrees with itself: an index that a rebuild contradicts, or a cached
    /// answer whose basis moved. Reported by [`shutdown`](super::shutdown::shutdown), which refuses to make a
    /// checkpoint out of a state it cannot vouch for.
    Integrity(crate::memory::Integrity),
    /// The transaction the migration rode was refused: the log moved under it, or the write set lost a race to
    /// another writer. Carried rather than renamed, because a migration that cannot commit is an ordinary
    /// transaction that cannot commit — the file needs nothing, and the caller's remedy is to ask again against the
    /// state as it now is, which no `UAR08x` sentence would tell them.
    Transaction(crate::transaction::Failure),
}

impl Failure {
    /// The code a report prints, so a lifecycle refusal, a store refusal and an integrity failure are told apart
    /// by their bands rather than by which `Result` arm they arrived in.
    pub fn code(&self) -> &'static str {
        match self {
            Failure::Lifecycle(error) => error.kind.code(),
            Failure::Store(error) => error.kind.code(),
            Failure::Integrity(failure) => failure.code(),
            Failure::Transaction(failure) => failure.code(),
        }
    }

    /// Which subsystem's reserved band the reported code sits in.
    ///
    /// Worked out from the code rather than from the arm, so a test that asks whether a carried memory refusal
    /// reports from the memory band is proving the mapping instead of restating it. `None` means a kind reported
    /// a code no band reserves, which is this build's bug — and `tests/lifecycle.rs` is the audit that notices.
    pub fn band(&self) -> Option<&'static str> {
        let reported = self.code();
        [
            ("lifecycle", code::LIFECYCLE),
            ("memory", code::MEMORY),
            ("transaction", code::TRANSACTION),
            ("dependency", code::DEPENDENCY),
        ]
        .into_iter()
        .find(|(_, band)| band.contains(&reported))
        .map(|(name, _)| name)
    }

    /// Whether asking again, against the state as it now stands, can succeed. Only the store's own refusals are
    /// ever that forgiving, and only for some of them.
    pub fn is_caller_fault(&self) -> bool {
        match self {
            Failure::Lifecycle(error) => error.kind.is_caller_fault(),
            Failure::Store(error) => error.kind.is_caller_fault(),
            Failure::Integrity(failure) => failure.is_caller_fault(),
            Failure::Transaction(failure) => failure.is_caller_fault(),
        }
    }

    pub fn diagnostic(&self) -> Diagnostic {
        match self {
            Failure::Lifecycle(error) => error.diagnostic(),
            Failure::Store(error) => error.diagnostic(),
            Failure::Integrity(failure) => failure.diagnostic(),
            Failure::Transaction(failure) => failure.diagnostic(),
        }
    }
}

impl From<crate::memory::Error> for Failure {
    fn from(error: crate::memory::Error) -> Self {
        Failure::Store(error)
    }
}

impl From<crate::memory::Integrity> for Failure {
    fn from(failure: crate::memory::Integrity) -> Self {
        Failure::Integrity(failure)
    }
}

impl From<crate::transaction::Failure> for Failure {
    fn from(failure: crate::transaction::Failure) -> Self {
        Failure::Transaction(failure)
    }
}

/// The refusal, in the form a report prints.
///
/// Rendering the diagnostic rather than matching on the arm keeps the band code in front (`UAR080[...]`) and
/// makes both arms read the same way, which is what the command line needs: `run`, `ui` and `memory` all say
/// this sentence, and a person comparing two reports must not be comparing two vocabularies.
impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.diagnostic())
    }
}

impl std::error::Error for Failure {}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every kind, in code order, so a new variant cannot skip this file's audits.
    const KINDS: [Kind; 4] = [
        Kind::FormatUnmigratable,
        Kind::AliasAmbiguous,
        Kind::RenameUnsupported,
        Kind::MigrationIncomplete,
    ];

    #[test]
    fn every_lifecycle_kind_reports_inside_the_lifecycle_sub_range() {
        // Four codes because lifecycle makes four decisions, and every other refusal a store can cause is carried
        // rather than renamed, so this module may not name a memory code even in a test: the claim that lifecycle
        // owns `UAR08x` and nothing else is worthless if the module that makes the claim also lists `UAR03x`.
        for kind in KINDS {
            assert!(
                code::LIFECYCLE.contains(&kind.code()),
                "{} is not a reserved lifecycle code",
                kind.code()
            );
            assert!(
                !code::MEMORY.contains(&kind.code()),
                "{} is carried here and by the store",
                kind.code()
            );
            assert!(
                !code::TRANSACTION.contains(&kind.code()),
                "{} is carried here and by a commit decision",
                kind.code()
            );
            assert!(
                !code::EXECUTION.contains(&kind.code()),
                "{} is carried here and by an instruction",
                kind.code()
            );
            assert!(code::is_runtime(kind.code()), "{}", kind.code());
            assert!(code::ALL.contains(&kind.code()), "{}", kind.code());
        }
    }

    #[test]
    fn a_carried_store_refusal_keeps_the_memory_band_and_its_words() {
        // The whole point of the second arm: `uar run` and `uar memory` must print one sentence for another
        // application's directory, and that sentence is the store's.
        let carried = Failure::from(crate::memory::Error::new(
            crate::memory::Kind::AppMismatch,
            Loc::field(["store", "header", "application"]),
            "store",
            "the state says application 1b2c3d; this application is 9f8e7d",
        ));
        assert_eq!(carried.code(), code::MEM_APP_MISMATCH);
        assert_eq!(carried.band(), Some("memory"));
        let rendered = carried.to_string();
        assert!(rendered.contains("UAR034"), "{rendered}");
        assert!(rendered.contains("application"), "{rendered}");
        // The *remedy* is the store's as well, which is the half worth pinning: naming a different directory is
        // something a caller can do, so lifecycle must not overrule the engine whose refusal it only carries.
        assert!(
            carried.is_caller_fault(),
            "a carried refusal answered with lifecycle's own `no` instead of the store's `yes`: {rendered}"
        );
        // And the delegation is per kind rather than a constant: an identity scheme cannot be translated by
        // asking again, and a report that said otherwise would send a caller to re-run a hopeless command.
        let translated = Failure::from(crate::memory::Error::new(
            crate::memory::Kind::SchemeMismatch,
            Loc::field(["store", "header", "identity_scheme"]),
            "store",
            "the state was written under another identity scheme",
        ));
        assert!(
            !translated.is_caller_fault(),
            "identities cannot be translated, and lifecycle must not claim they can"
        );
    }

    #[test]
    fn a_migration_refused_at_the_commit_keeps_the_transaction_band() {
        // The refusal 8E adds that lifecycle does not decide. A store that moved under the migration's probe is a
        // race the caller can lose again and again, and the transaction engine's remedy is the true one; dressing
        // it as `UAR083` would send a person to edit a migration that worked.
        let lost = Failure::from(crate::transaction::Failure::Refused(
            crate::transaction::Error::conflict(7, 9, 4),
        ));
        assert_eq!(lost.code(), code::TX_VERSION_CONFLICT);
        assert_eq!(lost.band(), Some("transaction"));
        assert!(
            lost.is_caller_fault(),
            "a migration that lost a race is retried, not rewritten: {lost}"
        );
        assert!(lost.to_string().contains("UAR050"), "{lost}");
        // The other shape a migration meets: the file itself refused the appended frame, which stays a memory
        // finding even though it was reached through a transaction.
        let unwritable = Failure::from(crate::transaction::Failure::Store(
            crate::memory::Error::new(
                crate::memory::Kind::FieldUndeclared,
                Loc::field(["store", "record"]),
                "store",
                "the write set holds a field the schema does not declare",
            ),
        ));
        assert_eq!(unwritable.band(), Some("memory"));
        assert_eq!(unwritable.code(), code::MEM_FIELD_UNDECLARED);
    }

    #[test]
    fn a_lifecycle_refusal_reports_from_the_lifecycle_band() {
        let unmigratable = Failure::Lifecycle(Error::new(
            Kind::FormatUnmigratable,
            Loc::field(["store", "header", "format"]),
            "migration",
            "the state is written in format 1, which this build cannot read",
        ));
        assert_eq!(unmigratable.code(), code::LIF_FORMAT_UNMIGRATABLE);
        assert_eq!(unmigratable.band(), Some("lifecycle"));
        assert!(
            !unmigratable.is_caller_fault(),
            "asking again changes nothing"
        );
        assert!(unmigratable.diagnostic().hint.is_some());
    }

    #[test]
    fn a_declared_migration_that_cannot_be_walked_blames_the_declaration() {
        // The distinction the four kinds turn on: a format gap is this build's limit, and everything else here is
        // a sentence in a definition that the author can rewrite. Reporting the second class as if it were the
        // first would tell a person to go and find another runtime for a mistake in their own file.
        for kind in [
            Kind::AliasAmbiguous,
            Kind::RenameUnsupported,
            Kind::MigrationIncomplete,
        ] {
            let failure = Failure::Lifecycle(Error::new(
                kind,
                Loc::field(["store", "migration"]),
                "migration",
                "the rename 'product.stock' is declared twice",
            ));
            assert_eq!(failure.band(), Some("lifecycle"), "{kind:?}");
            assert!(failure.is_caller_fault(), "{kind:?} is the declaration's");
            assert!(failure.diagnostic().hint.is_some());
            assert!(
                failure.code() != code::LIF_FORMAT_UNMIGRATABLE,
                "{kind:?} reports the format gap's code"
            );
        }
    }

    #[test]
    fn every_kind_has_a_hint_that_says_what_to_do_instead() {
        for kind in KINDS {
            let error = Error::new(kind, Loc::Whole, "startup", "the detail");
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
}
