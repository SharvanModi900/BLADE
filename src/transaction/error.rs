//! Which promise about a transaction could not be kept, and which code reports it.
//!
//! # Two refusals that look alike and are nothing alike
//!
//! A conflict and a damaged log both arrive as `Err`, and a caller must not treat them the same way.
//! [`Kind::VersionConflict`] means *your reasoning was sound and somebody else got there first*: the remedy
//! is to read the current state and run again, which is what a retry loop is for. [`Kind::LogSpliced`] means
//! the file is asserting two things about one moment, and asking again produces the same refusal. The split is
//! [`Kind::is_caller_fault`], and the CLI reports it instead of inventing an exit code for it: both kinds leave
//! as a rejected call, and the report carries the band code and a `retry` flag — so a script branches on
//! `UAR050` while a person reads the sentence that says what to do about it.
//!
//! # Why a conflict is not a trap
//!
//! [`Trap`](crate::execution::Trap) reports an instruction that met state the plan did not expect, and it is
//! resolved by the activation unwinding. A conflict happens *after* the activation succeeded — every
//! instruction retired, every gate passed, and the write set is still not allowed to become the state. Folding
//! the two together would make a retryable outcome look like an application bug, and would hide the one fact a
//! report needs: the state the call read is not the state the store has.
//!
//! # Why a derived answer's refusal is not one of these
//!
//! Milestone 6 added a third engine to the ways a commit can fail, and this enum did not gain a variant for it.
//! [`Kind`] answers "what did the transaction engine decide", and a stale cached answer was decided by the
//! Dependency Engine instead. A band is what tells a reader which engine to go and fix: UAR05x is the log's
//! ordering, UAR04x is the file's integrity, UAR06x is a derived answer's trust. So it arrives as its own error
//! and as [`Failure::Reactive`](super::Failure::Reactive), whose
//! [`band`](super::Failure::band) is worked out from the reported code rather than from the arm that carried it —
//! which is what makes the audit below, rather than a test of this file's shape, the thing that would notice a
//! crossing.
//!
//! Milestone 8 did add a sixth kind, and the difference is worth naming: [`Kind::IdempotencyConflict`] **is** a
//! decision this engine makes. Nothing above it knows whether a key was already answered, and nothing below it
//! — a store that answers a lookup and a journal that writes a frame — has any opinion about which request a
//! caller is allowed to repeat.
//!
//! Stage 3 adds a seventh on the same argument: [`Kind::UniqueConflict`] is decided here and nowhere else. The
//! memory engine holds cells and does not know which declarations carry a promise, the store knows the version
//! but not the write set's intent, and an instruction that writes one cell cannot see the row it collides with.
//! Only the commit decision holds all three — the definition, the whole working graph and the fact that this is
//! the moment the state becomes durable — so the refusal belongs to this enum even though its subject is a value
//! rather than the log.

use std::fmt;

use crate::diagnostic::{Diagnostic, Loc, code};

/// Which promise about the transaction could not be kept.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Kind {
    /// The log had already moved when this transaction asked to commit, so the version it believed is no
    /// longer the version the store holds.
    VersionConflict,
    /// A committed frame states an expected version that the log did not hold at that point: two transactions
    /// believed the same moment, which is only possible if frames from two logs met in one file.
    LogSpliced,
    /// Asked to commit, roll back or read the verdict of a transaction that was never opened or has already
    /// ended.
    NotOpen,
    /// The log is shorter than the version this transaction read from. The state was restored from a backup or
    /// truncated under a handle that was still holding writes.
    LogShort,
    /// Rolling a transaction back left the state disagreeing with the log. A write set that could not be undone
    /// in full, which is this crate's own bug rather than anybody's accident.
    UndoIncomplete,
    /// An idempotency key this log already holds was offered for a different call. Not the same request, and the
    /// log says so — so neither answering from the stored outputs nor running the call again can be right.
    IdempotencyConflict,
    /// Two live instances hold, or would hold, one value of a property the definition declared unique. Nothing is
    /// damaged and nobody else moved first: the write set itself breaks a promise the author made, and it is
    /// refused whole before a frame reaches the log.
    UniqueConflict,
}

impl Kind {
    /// The reserved code this failure reports under.
    pub fn code(self) -> &'static str {
        match self {
            Kind::VersionConflict => code::TX_VERSION_CONFLICT,
            Kind::LogSpliced => code::TX_LOG_SPLICED,
            Kind::NotOpen => code::TX_NOT_OPEN,
            Kind::LogShort => code::TX_LOG_SHORT,
            Kind::UndoIncomplete => code::TX_UNDO_INCOMPLETE,
            Kind::IdempotencyConflict => code::TX_IDEMPOTENCY_CONFLICT,
            Kind::UniqueConflict => code::TX_UNIQUE_CONFLICT,
        }
    }

    /// Whether asking again, against the current state, can succeed.
    ///
    /// Only four of these are caller faults, and they are the four where the persisted bytes are exactly what
    /// they should be: a transaction that lost a race, a caller that asked the engine in the wrong order, a
    /// caller that re-used one request's name for another, and a write set that breaks a uniqueness declaration.
    /// In every case the remedy is in the caller's hands and the file needs nothing. The rest mean the log and
    /// this process disagree about what happened, and a retry would either collide again or overwrite the
    /// evidence.
    ///
    /// [`Kind::UniqueConflict`] joins the caller-fault side on a different footing from the other three: asking
    /// *again* will not help, because the duplicate is in the state rather than in the timing. What makes the
    /// remedy the caller's is that nothing needs understanding about the store — the caller changes the value or
    /// retires the instance holding it, which is an edit to the request rather than a repair to the file.
    pub fn is_caller_fault(self) -> bool {
        matches!(
            self,
            Kind::VersionConflict
                | Kind::NotOpen
                | Kind::IdempotencyConflict
                | Kind::UniqueConflict
        )
    }

    fn hint(self) -> &'static str {
        match self {
            Kind::VersionConflict => {
                "re-read the state and run the call again; the records this transaction held are discarded, \
                 not queued"
            }
            Kind::LogSpliced => {
                "stop: the log contains frames from two writers. Recover the newest snapshot and reconcile the \
                 remainder by hand"
            }
            Kind::NotOpen => {
                "open a transaction before committing, rolling back or asking for a verdict"
            }
            Kind::LogShort => {
                "the state was rolled back under this process: discard the handle and open the store again"
            }
            Kind::UndoIncomplete => {
                "the store may be inconsistent in memory only; re-open it from the log before writing again"
            }
            Kind::IdempotencyConflict => {
                "the key already names a different call: send this one under a new key, or repeat the original \
                 request to be given its stored answer"
            }
            Kind::UniqueConflict => {
                "the value is already in use by a live instance: change this call's value, or erase the \
                 instance holding it — nothing else will make the two agree"
            }
        }
    }
}

/// One failed transaction decision, located at the promise it broke.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Error {
    pub kind: Kind,
    /// Where the failure was met: a journal position for a frame that lies, the transaction for a conflict, or
    /// the whole call when the ordering of the calls themselves was wrong.
    pub at: Loc,
    /// Which side of the boundary refused: `transaction`, `journal`, `rollback`. A report quotes it so a person
    /// reading a log line knows which file or which call to look at.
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

    /// A transaction that lost the race, saying what the store believed and what this one did. The structured
    /// detail — which facts moved — stays on the [`Transaction`](super::Transaction) that computed the
    /// verdict, because a refusal needs one sentence and a report needs the list.
    pub fn conflict(believed: u64, found: u64, records: usize) -> Self {
        Error::new(
            Kind::VersionConflict,
            Loc::field(["transaction", "expected"]),
            "transaction",
            format!(
                "this transaction read version {believed} and the log holds {found}, so its {records} \
                 record(s) would overwrite a change it never saw"
            ),
        )
    }

    /// A committed frame whose stated expectation the log contradicts. `version` is the frame's own number,
    /// `held` what it claimed to have read from, and `expected` what the sequence says was current at the time.
    /// The location is left to the caller that knows where in the file the frame sits, which is
    /// [`isolation::history`](super::isolation::history).
    pub fn spliced(version: u64, held: u64, expected: u64, records: usize) -> Self {
        Error::new(
            Kind::LogSpliced,
            Loc::field(["journal", "transaction"]),
            "journal",
            format!(
                "the transaction that produced version {version} says it read from {held}, but the log held \
                 {expected} at that point: {records} record(s) were reasoned from a state this log had already \
                 left"
            ),
        )
    }

    /// A log that is shorter than the version this transaction read from, which no amount of retrying fixes.
    pub fn short(believed: u64, found: u64) -> Self {
        Error::new(
            Kind::LogShort,
            Loc::field(["transaction", "expected"]),
            "journal",
            format!(
                "this transaction read version {believed} and the log ends at {found}, so the state it reasoned \
                 from is no longer the state this directory holds"
            ),
        )
    }

    /// A live probe that found the newest frame denying this transaction's place in the sequence: the version is
    /// right and the belief is wrong, which is only possible if two transactions followed one state.
    pub fn contended(version: u64, believed: u64, expects: u64, records: usize) -> Self {
        Error::new(
            Kind::LogSpliced,
            Loc::field(["transaction", "expected"]),
            "transaction",
            format!(
                "the log holds version {version} and its newest transaction says it built on {expects}, so this \
                 transaction was not the only writer that believed {believed}: its {records} record(s) were \
                 dropped"
            ),
        )
    }

    /// A rollback that could not return the store to the version the transaction read from.
    pub fn undo(believed: u64, found: u64, discarded: usize) -> Self {
        Error::new(
            Kind::UndoIncomplete,
            Loc::field(["transaction", "rollback"]),
            "rollback",
            format!(
                "discarding this transaction removed {discarded} record(s), but the store now acknowledges \
                 version {found} where the transaction read {believed}: part of its work reached the log, so the \
                 state it was rolled back to does not exist"
            ),
        )
    }

    /// The log stopped inside a frame, which only a second writer can do to a file this handle opened cleanly.
    /// The version that tail follows is still acknowledged, so this transaction's belief may be perfectly true —
    /// and appending after bytes the next open truncates is still a commit that would not survive being made.
    /// Not a caller fault: the file has to be understood first, which is what `uar memory` reports an offset for.
    pub fn torn(version: u64, believed: u64, records: usize) -> Self {
        Error::new(
            Kind::LogSpliced,
            Loc::field(["journal", "tail"]),
            "journal",
            format!(
                "the log holds version {version} and then ends inside a frame it never finished, so this \
                 transaction's belief in {believed} cannot be appended where the next recovery will read it: \
                 {records} record(s) were dropped"
            ),
        )
    }

    /// The engine was asked out of order.
    pub fn not_open(site: &'static str, what: &str) -> Self {
        Error::new(
            Kind::NotOpen,
            Loc::field(["transaction"]),
            site,
            format!("{what} was asked for outside a transaction"),
        )
    }

    /// The transaction had already reached an ending, so this ask belongs to no window: its records are either
    /// on the log or thrown away, and answering twice would mean inventing a state the protocol never had.
    pub fn closed(site: &'static str, what: &str) -> Self {
        Error::new(
            Kind::NotOpen,
            Loc::field(["transaction"]),
            site,
            format!("{what} was asked for after this transaction had already ended"),
        )
    }

    /// Records with no bracket. The plan's `TX.BEGIN` and `TX.COMMIT` are the activation's own statement that
    /// it wrote as one transaction, and a write set that cannot point at them was assembled some other way —
    /// which is precisely what the commit decision is not allowed to assume.
    pub fn unbracketed(missing: &'static str, records: usize) -> Self {
        Error::new(
            Kind::NotOpen,
            Loc::field(["transaction", "window"]),
            "transaction",
            format!(
                "the activation staged {records} record(s) and retired no {missing}, so those records have no \
                 transaction window to belong to"
            ),
        )
    }

    /// A key the log already answered under a different request. `what` names the difference — another operation,
    /// or the same operation asked with other arguments — because the two need different sentences from a caller
    /// who is holding a retry loop and one key that is being re-used by accident.
    pub fn idempotency(key: &[u8], asked: &str, recorded: &str, what: &str) -> Self {
        Error::new(
            Kind::IdempotencyConflict,
            Loc::field(["transaction", "key"]),
            "transaction",
            format!(
                "{} was already answered as {recorded}; this call is {asked}, so {what}. Nothing was written and \
                 the stored answer stands",
                crate::memory::record::keyed(key)
            ),
        )
    }

    /// The window answered a replay and is being asked to commit anyway. A replay has no write set — the answer
    /// came out of the log — so committing one would take a version to prove something the file had already
    /// proved. Reported as the ordering mistake it is; the refusal costs nothing, because nothing was touched.
    pub fn replayed(key: &[u8]) -> Self {
        Error::new(
            Kind::NotOpen,
            Loc::field(["transaction", "key"]),
            "transaction",
            format!(
                "{} was answered already, so this window has no write set to commit",
                crate::memory::record::keyed(key)
            ),
        )
    }

    /// Two live instances holding one value of a declaration that promised otherwise. `clash` names the property,
    /// the value and the pair, because "a duplicate exists" is not an actionable sentence and "`product-1` and
    /// `product-4` both carry sku `MUG-1`" is. The whole write set is refused, so none of it reached the log.
    pub fn unique(clash: &crate::memory::Clash) -> Self {
        Error::new(
            Kind::UniqueConflict,
            Loc::field(["transaction", "unique"]),
            "transaction",
            format!(
                "'{}' is declared unique and {} and {} both hold {}; the write set is refused whole, so nothing \
                 this transaction staged reached the log",
                clash.path, clash.holders.0, clash.holders.1, clash.value
            ),
        )
    }

    /// The store's own verdict, rendered as a diagnostic so `--json` shows the same code, location and hint a
    /// compile-time rejection shows.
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

    /// Every kind, listed so an omission fails rather than going unnoticed. A `match` in `code` or `hint`
    /// cannot be forgotten the way a registry can, but the *count* against the reserved band can be.
    const KINDS: [Kind; 7] = [
        Kind::VersionConflict,
        Kind::LogSpliced,
        Kind::NotOpen,
        Kind::LogShort,
        Kind::UndoIncomplete,
        Kind::IdempotencyConflict,
        Kind::UniqueConflict,
    ];

    #[test]
    fn every_transaction_kind_reports_inside_the_transaction_sub_range() {
        assert_eq!(KINDS.len(), code::TRANSACTION.len(), "one code per kind");
        for kind in KINDS {
            let reported = kind.code();
            assert!(
                code::TRANSACTION.contains(&reported),
                "{kind:?} reports {reported}, which is not a reserved transaction code"
            );
            assert!(
                !code::MEMORY.contains(&reported) && !code::EXECUTION.contains(&reported),
                "{kind:?} reports {reported}, which another subsystem owns"
            );
            assert!(
                !code::DEPENDENCY.contains(&reported),
                "{kind:?} reports {reported}, which the dependency engine reserved"
            );
            assert!(code::is_runtime(reported), "{kind:?}");
        }
    }

    #[test]
    fn losing_a_race_and_finding_damage_are_not_the_same_ask() {
        // The whole point of the split: one of these has a remedy the caller can perform, and the other has a
        // remedy that a person with a backup performs.
        assert!(Kind::VersionConflict.is_caller_fault());
        assert!(Kind::NotOpen.is_caller_fault());
        assert!(
            Kind::IdempotencyConflict.is_caller_fault(),
            "a re-used key is fixed by the caller picking a new one, not by restoring a file"
        );
        assert!(!Kind::LogSpliced.is_caller_fault());
        assert!(!Kind::LogShort.is_caller_fault());
        assert!(
            !Kind::UndoIncomplete.is_caller_fault(),
            "a write set that would not undo is this crate's bug, not the caller's mistake"
        );
        assert!(
            Kind::UniqueConflict.is_caller_fault(),
            "a duplicate is a fact about the state the caller can change, not damage to be reconciled"
        );
    }

    #[test]
    fn a_unique_clash_names_the_property_the_value_and_both_holders() {
        // "a duplicate exists" is not an actionable sentence. The refusal has to carry enough of the state that a
        // person can go and fix one of the two rows, which is why this takes the whole clash rather than a count.
        let clash = crate::memory::Clash {
            field: crate::identity::fingerprint("shop.unit.product.prop.sku"),
            path: "shop.unit.product.prop.sku".into(),
            value: crate::value::Value::text("MUG-1"),
            holders: (
                crate::identity::ObjId::new(crate::identity::fingerprint("shop.unit.product"), 1),
                crate::identity::ObjId::new(crate::identity::fingerprint("shop.unit.product"), 4),
            ),
        };
        let error = Error::unique(&clash);
        assert_eq!(error.kind, Kind::UniqueConflict);
        assert_eq!(error.kind.code(), "UAR056");
        assert_eq!(error.site, "transaction");
        let rendered = error.to_string();
        assert!(rendered.contains("prop.sku"), "{rendered}");
        assert!(rendered.contains("MUG-1"), "{rendered}");
        assert!(
            rendered.contains("refused whole"),
            "the refusal has to say the write set cost nothing: {rendered}"
        );
    }

    #[test]
    fn a_re_used_key_says_which_call_already_had_it() {
        let error = Error::idempotency(
            b"R-7",
            "price_product",
            "record_purchase",
            "it is not the request the log answered",
        );
        assert_eq!(error.kind, Kind::IdempotencyConflict);
        assert_eq!(error.kind.code(), "UAR055");
        assert_eq!(error.site, "transaction");
        let rendered = error.to_string();
        assert!(rendered.contains("\"R-7\""), "{rendered}");
        assert!(rendered.contains("record_purchase"), "{rendered}");
        assert!(rendered.contains("price_product"), "{rendered}");
        assert!(
            rendered.contains("Nothing was written"),
            "the refusal has to say it cost no version: {rendered}"
        );
    }

    #[test]
    fn every_kind_has_a_hint_that_says_what_to_do() {
        for kind in KINDS {
            let error = Error::new(kind, Loc::Whole, "transaction", "the detail");
            let diagnostic = error.diagnostic();
            let hint = diagnostic.hint.expect("every refusal says what to do");
            assert!(!hint.is_empty(), "{kind:?} hints at nothing");
            assert_eq!(diagnostic.code, kind.code());
            assert_eq!(diagnostic.severity, crate::diagnostic::Severity::Error);
        }
    }

    #[test]
    fn a_conflict_says_both_versions_and_what_was_at_stake() {
        let error = Error::conflict(7, 9, 4);
        let rendered = error.to_string();
        assert!(rendered.contains("UAR050"), "{rendered}");
        assert!(rendered.contains("7"), "{rendered}");
        assert!(rendered.contains("9"), "{rendered}");
        assert!(rendered.contains("4 record"), "{rendered}");
    }

    #[test]
    fn a_spliced_frame_names_both_beliefs_and_the_version_it_produced() {
        let error = Error::spliced(3, 1, 2, 4);
        let rendered = error.to_string();
        assert!(rendered.contains("UAR051"), "{rendered}");
        assert!(rendered.contains("version 3"), "{rendered}");
        assert!(rendered.contains("read from 1"), "{rendered}");
        assert!(rendered.contains("4 record"), "{rendered}");
        assert_eq!(error.kind, Kind::LogSpliced);
    }

    #[test]
    fn a_short_log_and_a_contended_one_are_refused_differently() {
        // Both mean the log is not what this transaction assumed. One says it is *behind*, which is a restored
        // backup; the other says two writers met in it, which is a spliced file. Retrying either is hopeless,
        // and a person needs to know which of the two they are holding.
        let short = Error::short(7, 5);
        assert_eq!(short.kind, Kind::LogShort);
        assert_eq!(short.kind.code(), "UAR053");
        let rendered = short.to_string();
        assert!(
            rendered.contains("read version 7") && rendered.contains("ends at 5"),
            "{rendered}"
        );

        let contended = Error::contended(7, 7, 5, 3);
        assert_eq!(contended.kind, Kind::LogSpliced);
        let rendered = contended.to_string();
        assert!(rendered.contains("UAR051"), "{rendered}");
        assert!(
            rendered.contains("built on 5") && rendered.contains("believed 7"),
            "{rendered}"
        );
        assert!(rendered.contains("3 record"), "{rendered}");
    }

    #[test]
    fn a_rollback_that_left_work_on_the_log_is_a_bug_here() {
        let error = Error::undo(4, 5, 2);
        assert_eq!(error.kind, Kind::UndoIncomplete);
        assert_eq!(error.kind.code(), "UAR054");
        assert!(!error.kind.is_caller_fault());
        assert_eq!(error.site, "rollback");
        let rendered = error.to_string();
        assert!(
            rendered.contains("2 record") && rendered.contains("version 5"),
            "{rendered}"
        );
    }

    #[test]
    fn a_tail_that_was_never_finished_is_refused_rather_than_written_past() {
        let error = Error::torn(7, 7, 3);
        assert_eq!(error.kind, Kind::LogSpliced);
        assert!(
            !error.kind.is_caller_fault(),
            "the file, not the caller, is the problem"
        );
        assert_eq!(error.site, "journal");
        let rendered = error.to_string();
        assert!(rendered.contains("UAR051"), "{rendered}");
        assert!(rendered.contains("never finished"), "{rendered}");
        assert!(rendered.contains("3 record"), "{rendered}");
    }

    #[test]
    fn asking_after_the_end_and_asking_with_no_window_are_the_same_code() {
        // Both are the caller using the engine in the wrong order, and both clear by asking correctly — so they
        // share UAR052 even though the sentences they need are different.
        let closed = Error::closed("transaction", "a commit");
        assert_eq!(closed.kind, Kind::NotOpen);
        assert!(closed.to_string().contains("already ended"), "{closed}");
        let unbracketed = Error::unbracketed("TX.BEGIN", 3);
        assert_eq!(unbracketed.kind, Kind::NotOpen);
        assert!(unbracketed.kind.is_caller_fault());
        let rendered = unbracketed.to_string();
        assert!(
            rendered.contains("3 record") && rendered.contains("TX.BEGIN"),
            "{rendered}"
        );
    }
}
