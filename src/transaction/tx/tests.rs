use std::path::Path;

use super::*;
use crate::dependency::{Basis, Part};
use crate::diagnostic::code;
use crate::execution::{Focus, Host};
use crate::identity::ObjId;
use crate::identity::fingerprint;
use crate::transaction::observed::Observation;

fn sym(text: &str) -> SymbolId {
    fingerprint(text)
}

fn scratch(tag: &str) -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let nth = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("uar-tx-{}-{tag}-{nth}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a directory to write a store into");
    dir
}

fn done(dir: &Path) {
    std::fs::remove_dir_all(dir).ok();
}

fn header() -> StoreHeader {
    StoreHeader::of(
        sym("shop.app"),
        crate::identity::AppVersion::parse("1.0.0").expect("a strict version"),
    )
}

fn product() -> SymbolId {
    sym("shop.unit.product")
}

fn at(text: &str) -> crate::identity::AppVersion {
    crate::identity::AppVersion::parse(text).expect("a strict version")
}

fn stock() -> SymbolId {
    sym("shop.prop.product.stock")
}

/// A store with one committed product holding three of something.
fn shelf(tag: &str) -> (PathBuf, Store) {
    let dir = scratch(tag);
    let mut store = Store::create(&dir, &header()).expect("an empty store");
    let obj = store.create(product());
    store.write(obj, stock(), Value::Int(3));
    store.commit().expect("one transaction");
    (dir, store)
}

/// A fresh handle on a committed directory, with one record staged by an activation that bracketed itself
/// the way a command's plan does. This is one *process*: two of these on one directory is the race.
fn staged(dir: &Path) -> (Store, Transaction) {
    let mut store = Store::open(dir, &header()).expect("the store the first writer committed");
    let mut tx = Transaction::open(&store);
    let obj = store.create(product());
    store.write(obj, stock(), Value::Int(9));
    tx.absorb(&[Trace::Began, Trace::Decided]);
    tx.conclude().expect("the activation is over");
    (store, tx)
}

#[test]
fn a_window_believes_the_version_the_store_acknowledges() {
    let (dir, store) = shelf("believe");
    let tx = Transaction::open(&store);
    assert_eq!(tx.believed(), 1);
    assert_eq!(tx.believed_bytes(), store.journal_bytes());
    assert!(
        tx.believed_bytes() > 0,
        "a log is longer than its own absence"
    );
    assert_eq!(tx.phase(), Phase::Open);
    assert!(tx.reads().is_empty());
    assert!(tx.movements().is_empty());
    assert_eq!(tx.caveat(), None);
    done(&dir);
}

#[test]
fn records_with_no_bracket_are_refused_before_the_log_is_asked() {
    let (dir, mut store) = shelf("unbracketed");
    let mut tx = Transaction::open(&store);
    let obj = store.create(product());
    store.write(obj, stock(), Value::Int(9));
    let error = tx
        .commit(&mut store, None)
        .expect_err("the write set was never opened as a transaction");
    let Failure::Refused(error) = error else {
        panic!("this is the transaction's own refusal, not the store's");
    };
    assert_eq!(error.kind, Kind::NotOpen);
    assert_eq!(error.kind.code(), "UAR052");
    assert!(error.kind.is_caller_fault());
    assert_eq!(
        store.version(),
        1,
        "the log was never consulted, let alone written"
    );
    assert_eq!(
        store.staged().len(),
        2,
        "the records are still there to be discarded"
    );
    done(&dir);
}

#[test]
fn a_query_needs_no_bracket_because_it_takes_no_version() {
    let (dir, mut store) = shelf("query");
    let mut tx = Transaction::open(&store);
    let receipt = tx
        .commit(&mut store, None)
        .expect("an empty write set is a legal commit");
    assert!(!receipt.wrote());
    assert_eq!(receipt.version, 1);
    assert_eq!(receipt.believed, 1);
    assert_eq!(
        store.commits(),
        1,
        "no frame was appended for a call that changed nothing"
    );
    done(&dir);
}

#[test]
fn a_transaction_that_committed_cannot_be_rolled_back() {
    let (dir, mut store) = shelf("twice");
    let mut tx = Transaction::open(&store);
    let obj = store.create(product());
    store.write(obj, stock(), Value::Int(4));
    tx.absorb(&[Trace::Began, Trace::Decided]);
    tx.commit(&mut store, None)
        .expect("the log still believed the same thing");
    let error = tx
        .rollback(&mut store)
        .expect_err("the records are durable now");
    assert_eq!(error.kind, Kind::NotOpen);
    assert!(error.to_string().contains("already ended"), "{error}");
    done(&dir);
}

#[test]
fn losing_a_race_is_refused_and_the_winner_is_untouched() {
    let (dir, _) = shelf("race");
    // Two handles on one directory, each having read version 1. That is the shape of the accident, since
    // nothing in this subsystem takes a lock.
    let (mut mine, mut tx) = staged(&dir);
    let (mut theirs, mut rival) = staged(&dir);
    tx.commit(&mut mine, None)
        .expect("the first transaction wins by being first");
    let error = match rival.commit(&mut theirs, None) {
        Err(Failure::Refused(error)) => error,
        other => panic!("the second cannot overwrite a change it never read, got {other:?}"),
    };
    assert_eq!(error.kind, Kind::VersionConflict);
    assert_eq!(error.kind.code(), "UAR050");
    assert!(error.kind.is_caller_fault(), "asking again can work");
    assert!(error.to_string().contains("read version 1"), "{error}");
    assert!(error.to_string().contains("holds 2"), "{error}");
    assert_eq!(mine.version(), 2, "the winner's own handle is what moved");
    assert_eq!(
        theirs.version(),
        1,
        "and the loser's is untouched, because the refusal wrote nothing"
    );
    assert_eq!(
        theirs.staged().len(),
        2,
        "its records are still staged, awaiting a discard"
    );
    done(&dir);
}

#[test]
fn a_refused_transaction_can_still_be_discarded() {
    let (dir, _) = shelf("discard");
    let (mut store, mut tx) = staged(&dir);
    let (mut rival_store, mut rival) = staged(&dir);
    rival
        .commit(&mut rival_store, None)
        .expect("one of them commits");
    let error = match tx.commit(&mut store, None) {
        Err(Failure::Refused(error)) => error,
        other => panic!("the second writer must be refused, got {other:?}"),
    };
    assert_eq!(error.kind, Kind::VersionConflict);
    assert_eq!(tx.phase(), Phase::Refused);
    let again = match tx.commit(&mut store, None) {
        Err(Failure::Refused(error)) => error,
        other => panic!("a refused transaction must not get a second frame, got {other:?}"),
    };
    assert_eq!(again.kind, Kind::NotOpen);
    assert_eq!(again.kind.code(), "UAR052");
    assert_eq!(
        tx.phase(),
        Phase::Refused,
        "and asking did not hand the belief back"
    );
    assert_eq!(
        tx.rollback(&mut store)
            .expect("a refused transaction may still be discarded"),
        2,
        "the records never became the log's, so they are still here to throw away"
    );
    assert!(store.is_clean());
    let after = Store::open(&dir, &header()).expect("the directory, read back");
    assert_eq!(
        after.commits(),
        2,
        "one from the shelf and one from the winner: the loser added nothing"
    );
    done(&dir);
}

#[test]
fn a_rollback_proves_the_store_came_back_to_the_version_it_read() {
    let (dir, mut store) = shelf("rollback");
    let mut tx = Transaction::open(&store);
    let obj = store.create(product());
    store.write(obj, stock(), Value::Int(7));
    tx.absorb(&[Trace::Began, Trace::Decided]);
    assert_eq!(
        tx.rollback(&mut store).expect("nothing reached the log"),
        2,
        "the two records are what was discarded"
    );
    assert_eq!(tx.phase(), Phase::RolledBack);
    assert_eq!(store.commits(), 1);
    assert!(store.is_clean());
    done(&dir);
}

#[test]
fn a_commit_inside_its_own_window_is_the_frameworks_own_bug_and_says_so() {
    let (dir, mut store) = shelf("selfcommit");
    let mut tx = Transaction::open(&store);
    let obj = store.create(product());
    store.write(obj, stock(), Value::Int(7));
    tx.absorb(&[Trace::Began, Trace::Decided]);
    // A coordinator that committed through the handle while a transaction was open has destroyed the state
    // the rollback would return to. Reporting that is the only honest answer.
    store
        .commit_as(tx.believed())
        .expect("the uncoordinated form still writes");
    let error = tx
        .rollback(&mut store)
        .expect_err("the version moved underneath the transaction");
    assert_eq!(error.kind, Kind::UndoIncomplete);
    assert_eq!(error.kind.code(), "UAR054");
    assert!(
        !error.kind.is_caller_fault(),
        "the log is the damaged thing"
    );
    done(&dir);
}

#[test]
fn a_window_over_an_empty_directory_believes_version_zero_and_commits() {
    let dir = scratch("fresh");
    let mut store = Store::create(&dir, &header()).expect("a store with no transactions");
    let mut tx = Transaction::open(&store);
    assert_eq!(tx.believed(), 0);
    let obj = store.create(product());
    store.write(obj, stock(), Value::Int(1));
    tx.absorb(&[Trace::Began, Trace::Decided]);
    let receipt = tx
        .commit(&mut store, None)
        .expect("nothing can be ahead of version 0");
    assert_eq!(receipt.version, 1);
    assert_eq!(receipt.believed, 0);
    assert!(receipt.wrote());
    assert_eq!(receipt.records, 2);
    assert!(receipt.frame_bytes > 0);
    assert_eq!(
        receipt.reads, 0,
        "the window was told nothing by the activation"
    );
    assert_eq!(receipt.derived, 0);
    done(&dir);
}

#[test]
fn a_refused_transaction_retries_against_the_version_the_log_now_holds() {
    // The hint on a conflict says to re-read and run again, so that remedy has to be reachable rather than
    // merely asserted. A fresh handle is what a fresh process is.
    let (dir, _) = shelf("retry");
    let (mut store, mut tx) = staged(&dir);
    let (mut rival_store, mut rival) = staged(&dir);
    rival
        .commit(&mut rival_store, None)
        .expect("the other writer gets there first");
    let failure = tx
        .commit(&mut store, None)
        .expect_err("and this one is refused");
    assert!(matches!(failure, Failure::Refused(_)));
    assert_eq!(failure.code(), "UAR050");
    assert!(
        failure.is_caller_fault(),
        "a lost race is the one refusal a retry clears"
    );
    let mut again = Store::open(&dir, &header()).expect("the winner's state, read back");
    assert_eq!(again.version(), 2);
    let mut retry = Transaction::open(&again);
    let obj = again.create(product());
    again.write(obj, stock(), Value::Int(11));
    retry.absorb(&[Trace::Began, Trace::Decided]);
    let receipt = retry
        .commit(&mut again, None)
        .expect("the retried transaction believed the version the log now holds");
    assert_eq!(receipt.version, 3);
    assert_eq!(receipt.believed, 2);
    done(&dir);
}

#[test]
fn a_promise_about_a_unique_value_is_kept_as_a_fact_about_the_committed_state() {
    let (dir, store) = shelf("unique");
    let mut tx = Transaction::open(&store);
    tx.promise_unique(&store, stock(), &Value::Int(3))
        .expect("the index answers for a stored field");
    assert_eq!(tx.reads().len(), 1);
    let Observation::Holders { saw, value, .. } = tx.reads().facts().next().expect("the promise")
    else {
        panic!("a predicate read was recorded");
    };
    assert_eq!(*value, Value::Int(3));
    assert_eq!(*saw, 1, "one product held it when the promise was made");
    // Asking for a value the format cannot carry is the store's refusal, not the transaction's.
    let unencodable = Value::Missing;
    assert!(tx.promise_unique(&store, stock(), &unencodable).is_err());
    assert_eq!(tx.reads().len(), 1, "and the failed ask added no fact");
    done(&dir);
}

#[test]
fn judging_does_not_take_the_right_to_commit() {
    let (dir, mut store) = shelf("judge");
    let mut tx = Transaction::open(&store);
    let obj = store.create(product());
    store.write(obj, stock(), Value::Int(5));
    tx.absorb(&[Trace::Began, Trace::Decided]);
    let verdict = tx.judge(&store, None).expect("the probe is not a decision");
    assert!(verdict.is_committable());
    assert_eq!(verdict.at(), 1);
    assert!(
        !verdict.replayed() && verdict.head().is_none(),
        "an untouched log was answered by its length, which is the whole point of the probe"
    );
    assert_eq!(tx.phase(), Phase::Concluded, "looking is not committing");
    tx.commit(&mut store, None)
        .expect("and the commit is still available");
    done(&dir);
}

#[test]
fn a_record_of_the_write_set_is_not_a_fact_the_transaction_read() {
    // The transcript is the engine's, and it records answers. A coordinator that absorbed a transcript and
    // then staged a write must not find the new value in its own read set, or a conflict would be reported
    // against a fact nobody was told.
    let (dir, mut store) = shelf("own");
    let mut tx = Transaction::open(&store);
    let obj = store.create(product());
    store.write(obj, stock(), Value::Int(9));
    tx.absorb(&[
        Trace::Began,
        Trace::field(Focus::Instance(obj), stock(), Some(Value::Int(3))),
    ]);
    assert_eq!(tx.reads().len(), 1);
    assert_eq!(tx.reads().authoritative_reads(), 1);
    let failure = tx
        .commit(&mut store, None)
        .expect_err("TX.COMMIT never retired");
    assert_eq!(failure.code(), "UAR052");
    assert!(
        tx.reads().cells().count() >= 1,
        "the read set survived the refusal"
    );
    done(&dir);
}

/// A derived answer, named as the definition would name it, that the tests below cache and refuse.
fn worth() -> Observer {
    Observer::Derived(sym("shop.derived.worth"))
}

/// The shelf's one committed product, taken by identity rather than by position.
fn shelved(store: &Store) -> ObjId {
    let mut objs = Host::members(store, product());
    assert_eq!(objs.len(), 1, "the shelf was built with one product");
    objs.pop().expect("which one")
}

/// What that answer was computed from: one cell, seen as the committed state still holds it.
fn basis(obj: ObjId) -> Basis {
    let mut basis = Basis::new();
    basis.push(Part::cell(stock(), obj, Some(Value::Int(3))));
    basis
}

#[test]
fn an_answer_offered_through_a_window_waits_for_the_version_the_log_acknowledges() {
    // UAR064 reaches a caller *here*, through the transaction, because this is where a coordinator is
    // reasoning about a version that does not exist yet.
    let (dir, mut store) = shelf("uncommitted");
    let obj = shelved(&store);
    let mut tx = Transaction::open(&store);
    let extra = store.create(product());
    store.write(extra, stock(), Value::Int(4));
    tx.absorb(&[Trace::Began, Trace::Decided]);
    let entry = Entry::new(Value::Int(3), basis(obj), tx.believed() + 1);
    let failure = tx
        .note_answer(&mut store, worth(), Held::instance(obj), entry.clone())
        .expect_err("the version this window hopes to produce is not a state the log holds");
    assert!(matches!(failure, Failure::Reactive(_)));
    assert_eq!(failure.code(), "UAR064");
    assert_eq!(
        failure.band(),
        Some("dependency"),
        "and the band names the engine to go and fix"
    );
    assert!(
        failure.is_caller_fault(),
        "caching early is an ordering mistake, which is what a retry is for"
    );
    assert_eq!(
        store.answers().len(),
        0,
        "a refused cache write holds no answer"
    );
    let receipt = tx
        .commit(&mut store, None)
        .expect("nothing else wrote to this directory");
    assert_eq!(receipt.version, 2);
    tx.note_answer(&mut store, worth(), Held::instance(obj), entry)
        .expect("the same answer, one commit later, is the state's own");
    assert_eq!(store.answers().len(), 1);
    assert!(
        store.answer_at(worth(), obj).is_serve(),
        "and it serves, because no cell behind its basis moved while the window was open"
    );
    done(&dir);
}

#[test]
fn a_refused_commit_and_a_rollback_invalidate_no_answer() {
    // The milestone-6 counterpart of "a refusal appended nothing", and the reason the cache may stay lazy.
    // A rival's write touched a different product, so the honest answer is that the loser's work expired
    // nothing — a sweep keyed on "a commit happened" would be wrong here, and is the approximation this
    // milestone exists to remove.
    let (dir, mut store) = shelf("refuse");
    let obj = shelved(&store);
    store
        .note_answer(
            worth(),
            Held::instance(obj),
            Entry::new(Value::Int(3), basis(obj), store.version()),
        )
        .expect("an answer at the acknowledged version is cacheable");
    let (mut theirs, mut rival) = staged(&dir);
    rival
        .commit(&mut theirs, None)
        .expect("the other handle gets there first");
    let mut loser = Transaction::open(&store);
    let other = store.create(product());
    store.write(other, stock(), Value::Int(6));
    loser.absorb(&[Trace::Began, Trace::Decided]);
    let failure = match loser.commit(&mut store, None) {
        Err(failure) => failure,
        Ok(receipt) => {
            panic!("the log moved past this window, so it must be refused: {receipt:?}")
        }
    };
    assert!(matches!(failure, Failure::Refused(_)));
    assert_eq!(failure.band(), Some("transaction"));
    assert_eq!(
        loser.changes(),
        None,
        "a refused window has no change set, because it made nothing durable"
    );
    assert_eq!(
        loser
            .rollback(&mut store)
            .expect("a refused transaction may still be discarded"),
        2
    );
    assert_eq!(
        store.answers().len(),
        1,
        "the losing window's records were never the state, so they expired no answer"
    );
    assert!(
        store.answer_at(worth(), obj).is_serve(),
        "and it is still true of the state this handle holds"
    );
    done(&dir);
}

#[test]
fn each_arm_reports_the_band_of_the_engine_that_refused() {
    // Three arms, three subsystems, and a report that must not send a reader to the wrong file. The mapping is
    // checked against the bands themselves rather than against this enum's shape, so an arm that started
    // reporting another engine's code would fail here instead of in a log a person reads.
    let (dir, mut store) = shelf("bands");
    let refused = Failure::Refused(Error::conflict(1, 2, 1));
    let mut tx = Transaction::open(&store);
    let stored = Failure::Store(
        tx.promise_unique(&store, stock(), &Value::Missing)
            .expect_err("the store will not index what it cannot encode"),
    );
    let obj = shelved(&store);
    let hoped = store.version() + 1;
    let reactive = tx
        .note_answer(
            &mut store,
            worth(),
            Held::instance(obj),
            Entry::new(Value::Int(3), basis(obj), hoped),
        )
        .expect_err("a version the log has not proved");
    assert_eq!(refused.band(), Some("transaction"));
    assert_eq!(refused.code(), "UAR050");
    assert_eq!(stored.band(), Some("memory"));
    assert_eq!(reactive.band(), Some("dependency"));
    assert_eq!(reactive.code(), "UAR064");
    for failure in [&refused, &stored, &reactive] {
        let reported = failure.code();
        let owners = [code::TRANSACTION, code::MEMORY, code::DEPENDENCY]
            .iter()
            .filter(|band| band.contains(&reported))
            .count();
        assert_eq!(
            owners, 1,
            "{reported} is reserved by exactly one engine, and this one says which: {failure}"
        );
        assert!(
            failure.diagnostic().to_string().contains(reported),
            "a report prints the code, not just the sentence"
        );
    }
    // The delta the plan promised a receipt would carry: what the frame made durable, in the change alphabet.
    assert_eq!(tx.changes(), None, "this window has committed nothing yet");
    let extra = store.create(product());
    store.write(extra, stock(), Value::Int(8));
    tx.absorb(&[Trace::Began, Trace::Decided]);
    let receipt = tx
        .commit(&mut store, None)
        .expect("the log still believes what this window read");
    assert_eq!(
        receipt.changes.len(),
        2,
        "one instance came into being and one cell moved: {:?}",
        receipt.changes
    );
    assert_eq!(
        tx.changes(),
        Some(&receipt.changes),
        "the window keeps the set it handed the receipt"
    );
    done(&dir);
}

#[test]
fn an_authored_window_brackets_itself_and_still_loses_a_race() {
    // A migration has no activation to bracket it: no plan runs, so no `TX.BEGIN` or `TX.COMMIT` ever reaches a
    // transcript. `authored` retires that one requirement, and the test's second half is that it retires no
    // other — a window that declared its own bracket still cannot write over a version it never read.
    let (dir, mut store) = shelf("authored");
    let from = header().version;
    let to = at("1.1.0");
    // The same write set through an ordinary window is refused, which is the rule being excepted.
    let mut plain = Transaction::open(&store);
    let stray = store.create(product());
    store.write(stray, stock(), Value::Int(1));
    let error = plain
        .commit(&mut store, None)
        .expect_err("nothing bracketed these records");
    assert_eq!(error.code(), "UAR052");
    assert_eq!(
        plain
            .rollback(&mut store)
            .expect("the refusal appended nothing"),
        2,
        "and the write set is still there to discard"
    );
    // A second handle on the same directory, believing the same version: two processes, neither of which
    // knows about the other. Nothing in this subsystem takes a lock, so the race has to be lost out loud.
    let mut theirs = Store::open(&dir, &header()).expect("the same directory, read again");
    let mut tx = Transaction::authored(&store);
    let obj = store.create(product());
    store.write(obj, stock(), Value::Int(7));
    store.note_upgraded(from, to);
    let receipt = tx
        .commit(&mut store, None)
        .expect("an authored window may commit what it declared");
    assert_eq!(
        receipt.records, 3,
        "the step rides the frame of the cells it followed"
    );
    assert_eq!(
        receipt.changes.len(),
        2,
        "a step moved no fact an answer could have read: {:?}",
        receipt.changes
    );
    assert_eq!(store.version(), 2);
    assert_eq!(
        store.header().version,
        to,
        "the handle is at the version its log now records"
    );
    // The loser staged its own step from the same belief and arrives second.
    let mut rival = Transaction::authored(&theirs);
    let obj = theirs.create(product());
    theirs.write(obj, stock(), Value::Int(3));
    theirs.note_upgraded(from, to);
    let failure = match rival.commit(&mut theirs, None) {
        Err(Failure::Store(error)) => error,
        other => panic!("a second migrater must not append a second step, got {other:?}"),
    };
    // The refusal arrives from the memory engine rather than the transaction one, and that is the truer
    // sentence: the log is no longer at a version this caller's definition can name, so the remedy is to
    // start over — where startup now classifies the store as current — and not to retry this write set.
    assert_eq!(failure.kind, crate::memory::Kind::VersionMismatch);
    assert_eq!(failure.kind.code(), "UAR035");
    assert!(
        failure.kind.is_caller_fault(),
        "the caller's definition is the thing that has to catch up"
    );
    assert_eq!(
        theirs.commits(),
        1,
        "the loser appended nothing, step included"
    );
    assert_eq!(
        theirs.version(),
        1,
        "and its handle still believes version 1"
    );
    assert_eq!(
        rival
            .rollback(&mut theirs)
            .expect("a refused step may still be discarded"),
        3,
        "its records are still staged, awaiting the discard"
    );
    drop(store);
    let reopened = Store::open(
        &dir,
        &StoreHeader {
            version: to,
            ..header()
        },
    )
    .expect("the migrated store opens as the version it reached");
    assert_eq!(reopened.commits(), 2);
    assert_eq!(reopened.header().version, to);
    Store::open(&dir, &header())
        .expect_err("and a definition still at the created version is refused");
    done(&dir);
}
