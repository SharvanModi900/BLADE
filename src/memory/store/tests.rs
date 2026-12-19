use super::*;
use crate::dependency::{Basis, Change, Part, Reach};
use crate::execution::host::{Cached, Focus, Host};
use crate::identity::{IDENTITY_SCHEME, SymbolId, fingerprint};
use crate::memory::codec::Writer;
use std::fs;
use std::io::Write;
use std::sync::atomic::{AtomicUsize, Ordering};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

fn scratch(tag: &str) -> PathBuf {
    let nth = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("uar-store-{}-{tag}-{nth}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("a scratch directory can be made");
    dir
}

fn header() -> StoreHeader {
    StoreHeader::of(
        fingerprint("shop.app"),
        AppVersion::parse("1.4.2").expect("a strict version"),
    )
}

#[test]
fn a_header_round_trips_through_the_exact_bytes() {
    let written = header();
    let bytes = written.encode();
    assert_eq!(StoreHeader::decode(&bytes), Some(written.clone()));
    assert_eq!(
        bytes,
        StoreHeader::decode(&bytes).expect("decodes").encode(),
        "the encoding is canonical: decoding then encoding again gives the same bytes"
    );
    assert_eq!(
        bytes.len(),
        4 + 8 + 12 + 4 + 8,
        "fixed-width fields, no padding — the last eight are the definition fingerprint"
    );
}

#[test]
fn a_header_that_is_not_exactly_a_header_is_refused() {
    let mut short = header().encode();
    short.pop();
    assert_eq!(StoreHeader::decode(&short), None);
    let mut long = header().encode();
    long.push(0);
    assert_eq!(
        StoreHeader::decode(&long),
        None,
        "trailing bytes are damage"
    );
    assert_eq!(StoreHeader::decode(&[]), None);
}

#[test]
fn two_builds_that_agree_about_the_application_agree_about_the_bytes() {
    // The point of canonical headers: a digest over a snapshot is only meaningful if the header is part
    // of what it covers and does not depend on whose platform wrote it.
    assert_eq!(
        header().encode(),
        StoreHeader::of(
            fingerprint("shop.app"),
            AppVersion::parse("1.4.2").expect("a strict version")
        )
        .encode()
    );
    assert_ne!(
        header().encode(),
        StoreHeader::of(
            fingerprint("shop.app"),
            AppVersion::parse("1.4.3").expect("a strict version")
        )
        .encode()
    );
}

#[test]
fn a_header_from_before_the_fingerprint_is_old_rather_than_unreadable() {
    // The distinction this file's whole diagnostic design rests on: a format this build does not write is
    // *unsupported*, which sends a person to a migration, while a header that does not decode is *damage*,
    // which sends them to a backup. Layout 2 was 28 bytes and the header is now 36, so reading the missing
    // eight as corruption would report a healthy old store as a broken one.
    let mut before = Writer::new();
    before.u32(FINGERPRINT_FORMAT - 1);
    before.symbol(fingerprint("shop.app"));
    let v = AppVersion::parse("1.4.2").expect("a strict version");
    before.u32(v.major);
    before.u32(v.minor);
    before.u32(v.patch);
    before.u32(IDENTITY_SCHEME);
    let bytes = before.take();
    assert_eq!(
        bytes.len(),
        4 + 8 + 12 + 4,
        "the layout that preceded the fingerprint"
    );
    let found = StoreHeader::decode(&bytes).expect("an old header is readable");
    assert_eq!(found.definition, 0, "and claims nothing it did not have");
    assert_eq!(found.format, FINGERPRINT_FORMAT - 1);
    let error = found
        .check(&header())
        .expect_err("which is still not a layout this build writes");
    assert_eq!(error.kind, Kind::FormatUnsupported);
}

#[test]
fn a_fingerprint_disagreement_warns_and_never_refuses() {
    // A *content* fingerprint, which is `codec`'s and not `identity`'s: this field describes bytes, not a
    // declaration path, and the two must not be mistaken for one another even in a test.
    let yesterday = crate::memory::codec::fingerprint(b"the shop as it compiled yesterday");
    let today = crate::memory::codec::fingerprint(b"the shop as it compiles today");
    let written = StoreHeader {
        definition: yesterday,
        ..header()
    };
    let asking = StoreHeader {
        definition: today,
        ..header()
    };
    assert!(
        written.logic_changed(&asking),
        "two different claims are a moved definition"
    );
    written
        .check(&asking)
        .expect("and the state is still openable, because nothing in it stopped making sense");
    // Two silences are not a disagreement: a store that was never told, and a caller that is not claiming.
    assert!(!header().logic_changed(&asking));
    assert!(!written.logic_changed(&header()));
    assert!(
        !asking.logic_changed(&asking),
        "the same definition did not change"
    );
}

#[test]
fn every_way_a_store_can_be_somebody_elses_names_itself() {
    let written = header();
    let cases = [
        (
            StoreHeader {
                format: 99,
                ..written.clone()
            },
            Kind::FormatUnsupported,
            "format",
        ),
        (
            StoreHeader {
                identity_scheme: 99,
                ..written.clone()
            },
            Kind::SchemeMismatch,
            "identity scheme",
        ),
        (
            StoreHeader {
                app: fingerprint("crm.app"),
                ..written.clone()
            },
            Kind::AppMismatch,
            "application",
        ),
        (
            StoreHeader {
                version: AppVersion::parse("2.0.0").expect("a strict version"),
                ..written.clone()
            },
            Kind::VersionMismatch,
            "schema version",
        ),
    ];
    for (found, expected, field) in cases {
        let error = found
            .check(&written)
            .expect_err("state cannot be opened as something it is not");
        assert_eq!(error.kind, expected, "{field} reported the wrong promise");
        assert!(
            error.detail.contains(field),
            "the report must name the field that disagreed: {}",
            error.detail
        );
    }
    written.check(&written).expect("a store is itself");
}

#[test]
fn a_wrong_scheme_is_refused_before_a_wrong_version_is_even_considered() {
    // Both are true of this header, and the one that matters first is the scheme: with identities
    // minted differently, every symbol in the file means something else, so the version comparison
    // would be comparing two different applications' numbers.
    let found = StoreHeader {
        identity_scheme: IDENTITY_SCHEME + 1,
        version: AppVersion::parse("9.9.9").expect("a strict version"),
        ..header()
    };
    let error = found.check(&header()).expect_err("two mismatches at once");
    assert_eq!(error.kind, Kind::SchemeMismatch);
}

// ---- the durable store ----

fn product() -> SymbolId {
    fingerprint("shop.unit.product")
}

fn customer() -> SymbolId {
    fingerprint("shop.unit.customer")
}

fn sku() -> SymbolId {
    fingerprint("shop.unit.product.prop.sku")
}

fn price() -> SymbolId {
    fingerprint("shop.unit.product.prop.price")
}

fn wishlist() -> SymbolId {
    fingerprint("shop.rel.wishlist")
}

fn bought() -> SymbolId {
    fingerprint("shop.rel.bought")
}

fn rank() -> SymbolId {
    fingerprint("shop.rel.wishlist.prop.rank")
}

/// A property the seed shop never writes.
fn name() -> SymbolId {
    fingerprint("shop.unit.product.prop.name")
}

/// An operation identity, which no record but a key one names: a key says which command was asked, and a
/// command is an operation rather than a unit.
fn purchase() -> SymbolId {
    fingerprint("shop.operation.record_purchase")
}

fn quantity() -> SymbolId {
    fingerprint("shop.operation.record_purchase.in.quantity")
}

fn total() -> SymbolId {
    fingerprint("shop.operation.record_purchase.out.total")
}

/// A store with one committed product and one committed customer.
fn opened(tag: &str) -> (PathBuf, Store) {
    let dir = scratch(tag);
    let mut store = Store::create(&dir, &header()).expect("a store can be initialized");
    let mug = store.create(product());
    let ann = store.create(customer());
    store.write(mug, sku(), Value::text("MUG-1"));
    store.connect(wishlist(), ann, mug);
    store
        .commit()
        .expect("and one transaction can be committed");
    (dir, store)
}

#[test]
fn a_committed_store_comes_back_as_the_exact_state_that_was_made() {
    let (dir, store) = opened("restart");
    let wanted = store.digest().expect("a committed state is digestible");
    let version = store.version();
    drop(store);
    // A second `open` is a second process: nothing is inherited but the bytes.
    let mut back = Store::open(&dir, &header()).expect("the store reopens");
    assert_eq!(back.version(), version);
    assert_eq!(
        back.digest().expect("the recovered state is digestible"),
        wanted,
        "recovery returns the state that was committed, not a near copy of it"
    );
    assert!(
        back.is_clean(),
        "a fresh process starts with nothing staged"
    );
    let mug = ObjId::new(product(), 1);
    let ann = ObjId::new(customer(), 1);
    assert_eq!(
        back.field(Focus::Instance(mug), sku()),
        Some(Value::text("MUG-1"))
    );
    assert_eq!(back.reach(Some(ann), wishlist()), vec![mug]);
    assert_eq!(back.state().objects(), 2);
    // And the identity a spent sequence protects is still spent after the restart.
    assert_eq!(
        back.create(product()).seq,
        2,
        "the recovered store does not reissue number 1"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_read_sees_the_activations_own_work_before_any_of_it_is_durable() {
    let (dir, mut store) = opened("read-your-writes");
    let cup = store.create(product());
    store.write(cup, price(), Value::decimal(999, 2));
    let bo = store.create(customer());
    store.connect(bought(), bo, cup);
    assert!(
        store.exists(cup),
        "the instance the call made is visible to it"
    );
    assert_eq!(
        store.field(Focus::Instance(cup), price()),
        Some(Value::decimal(999, 2))
    );
    assert_eq!(store.reach(Some(bo), bought()), vec![cup]);
    assert_eq!(Host::edges(&store, bought()), vec![(bo, cup)]);
    assert_eq!(
        Host::members(&store, product()),
        vec![ObjId::new(product(), 1), cup],
        "in creation order, as the state keeps it"
    );
    assert_eq!(store.version(), 1, "and none of it has taken a version");
    assert_eq!(
        store.state().objects(),
        2,
        "the committed half still holds the shop it started with"
    );
    assert!(
        store.indexes().sources(bought(), cup).is_empty(),
        "the derived answers describe the committed state, which is why they cannot be consulted here"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn an_uncommitted_activation_leaves_nothing_in_the_file() {
    let (dir, mut store) = opened("uncommitted");
    let bytes = store.journal_bytes();
    let commits = store.commits();
    let cup = store.create(product());
    store.write(cup, sku(), Value::text("CUP-1"));
    drop(store);
    let back = Store::open(&dir, &header()).expect("reopening");
    assert_eq!(
        back.version(),
        1,
        "the process that never committed took no version with it"
    );
    assert_eq!(back.commits(), commits);
    assert_eq!(back.journal_bytes(), bytes, "the file never heard about it");
    assert!(!back.exists(cup));
    assert_eq!(back.state().objects(), 2);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn aborting_discards_the_write_set_and_a_never_committed_identity_is_reusable() {
    let (dir, mut store) = opened("abort");
    let cup = store.create(product());
    store.write(cup, sku(), Value::text("CUP-1"));
    store.write(ObjId::new(product(), 1), price(), Value::decimal(10, 0));
    assert_eq!(
        store.staged().len(),
        3,
        "a create, a set on it, and a set on the old one"
    );
    assert_eq!(store.abort(), 3, "and all three are thrown away");
    assert!(store.is_clean());
    assert_eq!(
        store.working().objects(),
        2,
        "the working half is the committed one again"
    );
    assert_eq!(
        store.field(Focus::Instance(ObjId::new(product(), 1)), price()),
        Some(Value::Missing),
        "including a value the call wrote and never committed"
    );
    let again = store.create(product());
    assert_eq!(
        again, cup,
        "a sequence that never became a fact is the one sequence this store may hand out twice"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn an_erase_that_took_links_down_is_written_as_the_links_and_not_as_a_rule() {
    let (dir, mut store) = opened("cascade");
    let mug = ObjId::new(product(), 1);
    let ann = ObjId::new(customer(), 1);
    store.connect(bought(), ann, mug);
    store.write_edge(wishlist(), ann, mug, rank(), Value::Int(7));
    store
        .commit()
        .expect("two relations now join the same pair");
    store.erase(mug);
    assert_eq!(
        store.staged().last(),
        Some(&Record::erase(mug)),
        "the erase is the last thing said, after everything it cost"
    );
    let links = &store.staged()[..store.staged().len() - 1];
    assert!(links.contains(&Record::unlink(wishlist(), ann, mug)));
    assert!(links.contains(&Record::unlink(bought(), ann, mug)));
    assert_eq!(
        links.len(),
        2,
        "and nothing else: the attribute went with its edge"
    );
    let wanted = store
        .working
        .digest()
        .expect("the state after the erase is digestible");
    store.commit().expect("the cascade is durable");
    drop(store);
    let back = Store::open(&dir, &header()).expect("and recovers");
    assert_eq!(back.digest().expect("a state is digestible"), wanted);
    assert!(!back.exists(mug));
    assert!(Host::edges(&back, wishlist()).is_empty());
    assert_eq!(back.commits(), 3);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_log_records_what_changed_and_not_what_was_asked() {
    let (dir, mut store) = opened("minimal");
    let mug = ObjId::new(product(), 1);
    let ann = ObjId::new(customer(), 1);
    store.write(mug, price(), Value::decimal(1250, 2));
    store.write(mug, price(), Value::decimal(1250, 2));
    assert_eq!(
        store.staged(),
        &[Record::set(
            Scope::Instance {
                obj: mug,
                field: price()
            },
            Value::decimal(1250, 2),
        )],
        "asking twice for one value is one fact"
    );
    store.write(mug, name(), Value::Missing);
    assert_eq!(
        store.staged().len(),
        1,
        "clearing a cell that was never written is not an event, and `Set(Missing)` is not a record"
    );
    store.write(mug, price(), Value::Missing);
    assert_eq!(
        store.staged(),
        &[
            Record::set(
                Scope::Instance {
                    obj: mug,
                    field: price()
                },
                Value::decimal(1250, 2),
            ),
            Record::unset(Scope::Instance {
                obj: mug,
                field: price()
            }),
        ],
        "12.50 arriving and then going is two facts, in the order they happened"
    );
    assert_eq!(
        store.working().cells(),
        1,
        "and the state ends where the records leave it"
    );
    store.connect(wishlist(), ann, mug);
    assert_eq!(
        store.staged().len(),
        2,
        "linking an edge that already exists is not a fact either"
    );
    store.connect(bought(), ann, mug);
    store.connect(bought(), ann, mug);
    store.disconnect(bought(), ann, mug);
    store.disconnect(bought(), ann, mug);
    assert_eq!(
        store.staged()[2..],
        [
            Record::link(bought(), ann, mug),
            Record::unlink(bought(), ann, mug)
        ],
        "a link and its removal are both facts; doing either of them twice is not"
    );
    assert_eq!(
        store.working().links(),
        1,
        "and only the seed shop's wish survives"
    );
    store.commit().expect("a replayable write set commits");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn committing_nothing_costs_no_version_and_no_frame() {
    let (dir, mut store) = opened("empty-commit");
    let bytes = store.journal_bytes();
    assert_eq!(
        store.commit().expect("a read-only activation may commit"),
        store.version(),
        "and it is told the version it already had"
    );
    assert_eq!(
        store.journal_bytes(),
        bytes,
        "the log holds no frame for nothing"
    );
    assert_eq!(store.commits(), 1);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_mutation_that_forgot_to_journal_itself_is_refused_before_the_log_is_written() {
    // The bug this catches is a store's own, not the application's: a code path that changed the state
    // without staging a record. Committing it would produce a file that replays to something else.
    let (dir, mut store) = opened("unjournalled");
    let cup = Host::create(&mut store.working, product());
    Host::write(&mut store.working, cup, sku(), Value::text("CUP-1"));
    let error = store
        .commit()
        .expect_err("an empty write set over a drifted state is not a no-op");
    assert_eq!(error.kind, Kind::DigestMismatch);
    assert!(
        error.detail.contains("0 staged record"),
        "the report has to say how far the staging was short: {}",
        error.detail
    );
    assert_eq!(store.version(), 1, "nothing was acknowledged");
    assert_eq!(store.commits(), 1);
    drop(store);
    let back = Store::open(&dir, &header()).expect("and the directory still opens as what it was");
    assert_eq!(
        back.state().objects(),
        2,
        "the mistake stays inside the process that made it"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_checkpoint_shortens_recovery_without_changing_what_comes_back() {
    let (dir, mut store) = opened("checkpoint");
    for nth in 1..=4 {
        let obj = store.create(product());
        store.write(obj, price(), Value::Int(nth));
        store.commit().expect("a transaction per product");
    }
    let checkpointed = store.version();
    store
        .checkpoint()
        .expect("a checkpoint of the committed state lands");
    for nth in 5..=7 {
        let obj = store.create(product());
        store.write(obj, price(), Value::Int(nth));
        store.commit().expect("and more transactions after it");
    }
    let wanted = store.digest().expect("a state is digestible");
    let commits = store.commits();
    drop(store);
    let back = Store::open(&dir, &header()).expect("recovery starts from the checkpoint");
    assert_eq!(back.digest().expect("and ends at the same state"), wanted);
    assert_eq!(
        back.commits(),
        commits,
        "the log still holds every transaction"
    );
    assert_eq!(back.recovery().checkpoint_version, checkpointed);
    assert_eq!(
        back.recovery().replayed,
        3,
        "five transactions were already inside the image: only the last three were folded"
    );
    assert_eq!(back.version(), 8, "seven commits after the initial one");
    assert!(
        back.indexes().is_current(back.version()),
        "and the indexes were rebuilt at that version"
    );
    // The same directory with the checkpoint removed replays everything, which is the number it bought.
    for path in Snapshot::find(&dir).expect("the checkpoint can be listed") {
        fs::remove_file(path).expect("and removed");
    }
    let mut whole = Store::open(&dir, &header()).expect("the log alone is a complete history");
    assert_eq!(whole.digest().expect("and the same state"), wanted);
    assert_eq!(
        whole.recovery().replayed,
        commits,
        "which is what a checkpoint is for"
    );
    assert!(whole.recovery().replayed_from_the_beginning());
    assert_eq!(
        whole.recovery().records,
        4 + (commits - 1) * 2,
        "the first transaction carried four records and every later one a create and a write"
    );
    // And a store that came back from the log may checkpoint again, keeping a fallback beside it.
    whole
        .checkpoint()
        .expect("the reopened store may checkpoint");
    Snapshot::write(&dir, whole.header(), 7, whole.state())
        .expect("an older one can sit beside it");
    assert_eq!(Snapshot::find(&dir).expect("both are listed").len(), 2);
    assert_eq!(
        whole
            .prune(KEEP_CHECKPOINTS)
            .expect("keeping two is not a deletion"),
        0,
        "nothing is old yet"
    );
    assert_eq!(
        whole.prune(1).expect("and the floor refuses to leave one"),
        0,
        "one checkpoint has no fallback, which is why asking for one keeps two"
    );
    assert_eq!(Snapshot::find(&dir).expect("still two").len(), 2);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_checkpoint_ahead_of_its_log_is_refused_rather_than_repaired() {
    let (dir, store) = opened("ahead");
    // A checkpoint from a longer life of the same application, dropped beside a log that never saw it.
    Snapshot::write(&dir, store.header(), 9, store.state()).expect("the file can be placed");
    drop(store);
    let error = Store::open(&dir, &header()).expect_err("two histories are not one store");
    assert_eq!(error.kind, Kind::VersionMismatch);
    assert!(
        error.detail.contains("not one history"),
        "and the report says what cannot be reconciled: {}",
        error.detail
    );
    // Choosing the older valid checkpoint instead would discard committed transactions, so `audit` refuses
    // too rather than reporting a state that is quietly missing facts.
    Store::audit(&dir, &header()).expect_err("the same refusal, read-only");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn two_writers_without_a_coordinator_are_detected_rather_than_merged() {
    // The claim excludes another *process*, and deliberately not another handle in this one: `Store` is
    // `Clone`, so two handles of one store are the ordinary case and only the version chain can tell them
    // apart. Two frames claiming one version therefore make the log unreadable rather than quietly
    // interleaved — which is what this test builds, and what `tests/lock.rs` shows a second process cannot.
    let (dir, mut first) = opened("two-writers");
    let mut second = first.clone();
    first.create(product());
    second.create(customer());
    first.commit().expect("the first writer commits");
    second.commit().expect("and nothing stopped the second");
    drop(first);
    drop(second);
    let error = Store::open(&dir, &header()).expect_err("the log now numbers two commits as one");
    assert_eq!(error.kind, Kind::RecordCorrupt);
    assert!(
        error.detail.contains("follows committed version"),
        "the report names the ordering rule that broke: {}",
        error.detail
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_transaction_that_never_finished_is_dropped_and_the_committed_half_survives() {
    let (dir, store) = opened("torn");
    let wanted = store.digest().expect("a state is digestible");
    let bytes = store.journal_bytes();
    drop(store);
    let path = Store::journal_path(&dir);
    // A frame header whose body never arrived, which is what a crash between the write and the sync leaves.
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .expect("the log can be appended to");
    file.write_all(&[7, 0, 0, 0, 2, 2, 0, 0, 0, 0, 0, 0, 0])
        .expect("half a commit");
    drop(file);
    let back = Store::open(&dir, &header())
        .expect("recovery is not stopped by a tail it never acknowledged");
    assert_eq!(
        back.digest().expect("and the state is the committed one"),
        wanted
    );
    assert_eq!(back.commits(), 1);
    assert!(
        back.recovery().torn.is_some(),
        "the accident is reported rather than quietly repaired"
    );
    assert_eq!(
        fs::metadata(&path).expect("the log can be measured").len(),
        bytes,
        "and the bytes that could not be read are gone, so the next open does not see them twice"
    );
    fs::remove_dir_all(&dir).ok();
}

/// Append the bytes a crash leaves: a frame header whose body never arrived.
fn leave_half_a_commit(dir: &Path) -> (Vec<u8>, Vec<u8>) {
    let path = Store::journal_path(dir);
    let honest = fs::read(&path).expect("the log is readable");
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .expect("the log can be appended to");
    file.write_all(&[7, 0, 0, 0, 2, 2, 0, 0, 0, 0, 0, 0, 0])
        .expect("half a commit");
    drop(file);
    let torn = fs::read(&path).expect("the tail is on the file");
    assert!(torn.len() > honest.len(), "the tail is bytes, not a rumour");
    (honest, torn)
}

#[test]
fn a_shared_open_reports_a_torn_tail_and_writes_no_byte_of_it() {
    let (dir, store) = opened("shared-torn");
    let wanted = store.digest().expect("a committed state is digestible");
    drop(store);
    let (honest, torn) = leave_half_a_commit(&dir);

    let reading = Store::open_shared(&dir, &header())
        .expect("a reader is not stopped by a tail nobody acknowledged");
    assert_eq!(reading.commits(), 1, "the acknowledged half is believed");
    assert_eq!(
        reading
            .digest()
            .expect("and the state is the committed one"),
        wanted
    );
    let said = reading
        .recovery()
        .torn
        .as_deref()
        .expect("the accident is reported rather than hidden");
    assert!(said.contains("remains of a transaction"), "{said}");
    assert!(said.contains("left in place"), "{said}");
    assert_eq!(
        fs::read(Store::journal_path(&dir)).expect("the log is readable"),
        torn,
        "which is the whole promise: a handle opened to report a store changed neither the state nor the \
             bytes that could not be read"
    );
    assert_eq!(
        reading.journal_bytes(),
        honest.len() as u64,
        "and what it counts as the log is what the log proved"
    );
    drop(reading);

    // The writing opening still repairs, so the difference between the two handles is the claim and not the
    // mood of the file.
    let writing = Store::open(&dir, &header())
        .expect("recovery is not stopped by a tail it never acknowledged");
    let said = writing
        .recovery()
        .torn
        .as_deref()
        .expect("reported, because it was there to find");
    assert!(
        !said.contains("left in place"),
        "a writer does not say that: {said}"
    );
    assert_eq!(
        fs::read(Store::journal_path(&dir)).expect("the log is readable"),
        honest,
        "and the bytes that could not be read went with the handle that may remove them"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn an_audit_reports_a_torn_tail_and_leaves_it_for_a_writer() {
    // The offline report `uar memory` prints. Its claim is a reader's, so every one of its numbers is
    // re-derived from bytes it must not have altered — including the bytes of an unfinished transaction.
    let (dir, store) = opened("audit-torn");
    let wanted = store.digest().expect("a committed state is digestible");
    drop(store);
    let (honest, torn) = leave_half_a_commit(&dir);

    let audit = Store::audit(&dir, &header())
        .expect("an audit is not stopped by a tail nobody acknowledged");
    assert_eq!(audit.commits, 1);
    assert_eq!(audit.version, 1);
    assert_eq!(
        audit.digest().expect("the audited state digests"),
        wanted,
        "the state reported is the state the log proved"
    );
    let said = audit
        .recovery
        .torn
        .as_deref()
        .expect("and the accident is in the report");
    assert!(said.contains("remains of a transaction"), "{said}");
    assert!(said.contains("left in place"), "{said}");
    assert_eq!(
        audit.journal_bytes,
        honest.len() as u64,
        "the report's byte count is the acknowledged log, and the tail it names is still on the file"
    );
    assert_eq!(
        fs::read(Store::journal_path(&dir)).expect("the log is readable"),
        torn,
        "showing a directory what it holds does not change it"
    );

    // A report is not a hold: the writer that arrives afterwards gets in and settles the tail itself.
    let writing = Store::open(&dir, &header()).expect("the audit released what it read");
    assert!(
        writing.recovery().torn.is_some(),
        "and it still found the accident the audit reported"
    );
    assert_eq!(
        fs::read(Store::journal_path(&dir)).expect("the log is readable"),
        honest,
        "repaired where repairing is allowed"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn derived_answers_are_rebuilt_on_open_and_never_written() {
    let (dir, store) = opened("indexes");
    let before = store.indexes().digest().expect("an index is digestible");
    let mug = ObjId::new(product(), 1);
    let ann = ObjId::new(customer(), 1);
    assert_eq!(store.indexes().targets(wishlist(), ann), vec![mug]);
    assert_eq!(store.indexes().sources(wishlist(), mug), vec![ann]);
    assert_eq!(
        store
            .indexes()
            .holders(sku(), &Value::text("MUG-1"))
            .expect("a lookup key"),
        vec![mug]
    );
    let mut names: Vec<String> = fs::read_dir(&dir)
        .expect("the directory can be listed")
        .map(|entry| {
            entry
                .expect("an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    assert_eq!(
        names,
        vec![
            JOURNAL_FILE.to_string(),
            crate::memory::LOCK_FILE.to_string()
        ],
        "the log is the only state this store has written: a stored index would have to be trusted, and the \
             claim beside it holds no state at all"
    );
    drop(store);
    let mut back = Store::open(&dir, &header()).expect("and reopening builds them again");
    assert_eq!(back.indexes().digest().expect("the same answers"), before);
    back.verify()
        .expect("which agree with the state they were derived from");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_scheduler_asks_the_store_which_links_exist_and_not_what_they_mean() {
    // The one edge milestone 6 opened, seen from the memory side: dependency's trait, answered by the
    // committed half — and by the index rather than by a scan, which is what makes the answer cheap.
    let (dir, store) = opened("reach");
    let mug = ObjId::new(product(), 1);
    let ann = ObjId::new(customer(), 1);
    let seen: &dyn Reach = &store;
    assert_eq!(seen.targets(wishlist(), ann), vec![mug]);
    assert_eq!(seen.sources(wishlist(), mug), vec![ann]);
    assert_eq!(seen.edges(wishlist()), vec![(ann, mug)]);
    assert_eq!(seen.members(customer()), vec![ann]);
    // A second handle stages an edge the log has never seen. A schedule must not be told about it, or a
    // discarded activation would have dropped answers that are still perfectly true of the state.
    let mut writer = Store::open(&dir, &header()).expect("the same directory again");
    let ghost = writer.create(product());
    writer.connect(wishlist(), ann, ghost);
    assert_eq!(
        writer.targets(wishlist(), ann),
        vec![mug],
        "the index describes the acknowledged version, not this handle's intentions"
    );
    assert_eq!(
        Reach::members(&writer, product()),
        vec![mug],
        "and neither does the graph of instances"
    );
    assert_eq!(
        Reach::members(&store, product()),
        vec![mug],
        "which is the same answer the untouched handle gives"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_directory_is_claimed_before_any_of_its_state_is_read() {
    let (dir, _store) = opened("claimed");
    let crm = StoreHeader::of(
        fingerprint("crm.app"),
        AppVersion::parse("1.4.2").expect("a strict version"),
    );
    let error = Store::open(&dir, &crm).expect_err("another application's state is not this one's");
    assert_eq!(error.kind, Kind::AppMismatch);
    Store::matches(&dir, &header()).expect("and the right application is told so without a replay");
    Store::matches(&dir, &crm).expect_err("and the wrong one is refused");
    Store::create(&dir, &header()).expect_err("initializing over a store that exists is a refusal");
    // A directory with no log contradicts nothing, which is what lets a caller choose to initialize.
    let fresh = scratch("fresh");
    Store::matches(&fresh, &crm).expect("nothing is there to disagree with");
    Store::open(&fresh, &header())
        .expect_err("but opening one that is not a store is still a refusal");
    fs::remove_dir_all(&fresh).ok();
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_directory_can_be_read_without_being_used() {
    let (dir, mut store) = opened("audit");
    let cup = store.create(product());
    store.write(cup, price(), Value::decimal(50, 0));
    store.commit().expect("a second transaction");
    let audit = Store::audit(&dir, &header()).expect("auditing needs no live store");
    assert_eq!(audit.version, 2);
    assert_eq!(audit.commits, 2);
    assert_eq!(
        audit.records, 6,
        "the seed shop's four records, then this transaction's create and write"
    );
    assert_eq!(audit.journal_bytes, store.journal_bytes());
    assert_eq!(audit.state.objects(), 3);
    assert_eq!(audit.counts(), (3, 1, 2, 0));
    assert_eq!(
        audit.digest().expect("the audited state is digestible"),
        store.digest().expect("and is the state being served")
    );
    assert!(audit.recovery.replayed_from_the_beginning());
    assert_eq!(audit.header, store.header().clone());
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn starting_an_application_means_whichever_case_the_directory_is_in() {
    let dir = scratch("open-or-create");
    let fresh = Store::open_or_create(&dir, &header()).expect("a missing store is initialized");
    assert_eq!(fresh.version(), 0);
    drop(fresh);
    let mut again = Store::open_or_create(&dir, &header()).expect("and an existing one is opened");
    again.create(product());
    again.commit().expect("one fact");
    drop(again);
    let third = Store::open_or_create(&dir, &header()).expect("opened rather than started over");
    assert_eq!(third.version(), 1);
    assert_eq!(third.state().objects(), 1);
    assert_eq!(third.commits(), 1);
    fs::remove_dir_all(&dir).ok();
}

// ---- milestone 6: the answers the store holds and never computes ----

fn available() -> Observer {
    Observer::Derived(fingerprint("shop.prop.product.available"))
}

/// A basis over one committed cell, in the shape a caller that evaluated something would hand back.
fn basis_on(obj: ObjId, field: SymbolId, saw: Option<Value>) -> Basis {
    let mut basis = Basis::new();
    basis.push(Part::cell(field, obj, saw));
    basis
}

#[test]
fn the_record_alphabet_becomes_the_change_alphabet() {
    // The mapping is this subsystem's whole new knowledge, so it is asserted on one record of each kind
    // rather than on a count: which variant each one lands on is the claim.
    let mug = ObjId::new(product(), 1);
    let ann = ObjId::new(customer(), 1);
    let records = vec![
        Record::create(mug),
        Record::set(
            Scope::Instance {
                obj: mug,
                field: sku(),
            },
            Value::text("MUG-1"),
        ),
        Record::link(wishlist(), ann, mug),
        Record::set(
            Scope::Edge {
                relation: wishlist(),
                from: ann,
                to: mug,
                field: rank(),
            },
            Value::Int(2),
        ),
        Record::unset(Scope::Instance {
            obj: mug,
            field: price(),
        }),
        Record::unlink(wishlist(), ann, mug),
        Record::erase(mug),
    ];
    let mut got: Vec<Change> = Store::delta(&records).changes().to_vec();
    got.sort_unstable();
    let mut want = vec![
        Change::Member { obj: mug },
        Change::Edge {
            relation: wishlist(),
            from: ann,
            to: mug,
        },
        Change::Cell {
            field: sku(),
            obj: mug,
        },
        Change::Cell {
            field: price(),
            obj: mug,
        },
        Change::Attribute {
            field: rank(),
            relation: wishlist(),
            from: ann,
            to: mug,
        },
    ];
    want.sort_unstable();
    assert_eq!(
        got, want,
        "seven records, five changes: the create and the erase are one membership, the link and the unlink \
             are one edge, and a link is no membership change for either end"
    );
    assert_eq!(
        got.iter()
            .filter(|change| matches!(change, Change::Cell { .. }))
            .count(),
        2,
        "the only cells are the two the records wrote: an erase of a row that held them adds none, because \
             the unlink before it carries every declared reach into the row"
    );
    assert!(
        Store::delta(&[]).is_empty(),
        "a transaction that changed nothing invalidated nothing"
    );
}

#[test]
fn an_answer_survives_a_commit_that_moved_nothing_behind_it_and_dies_at_one_that_did() {
    let dir = scratch("answer-basis");
    let mut store = Store::create(&dir, &header()).expect("a store");
    let mug = store.create(product());
    store.write(mug, sku(), Value::text("MUG-1"));
    store.commit().expect("one product");
    assert!(
        store.answers().is_empty(),
        "a state this process committed has no answers until something evaluates one"
    );
    let at = store.version();
    store
        .note_answer(
            available(),
            Held::instance(mug),
            Entry::new(
                Value::Int(1),
                basis_on(mug, sku(), Some(Value::text("MUG-1"))),
                at,
            ),
        )
        .expect("an answer at an acknowledged version");
    // A second row arrives. Nothing about this one's basis moved, so the answer is still an answer.
    let ann = store.create(customer());
    let commit = store
        .commit_as(store.version())
        .expect("and the write set is a transaction");
    assert_eq!(
        commit.changes.changes(),
        [Change::Member { obj: ann }],
        "the receipt says what became durable in the alphabet a caller settles a cache with"
    );
    assert!(
        matches!(store.answer_at(available(), mug), Answer::Serve(_)),
        "an unrelated commit must not cost a recomputation, which is the defect this milestone removes"
    );
    assert_eq!(store.answers().hits(), 1);
    // Now the cell it was read from moves for real.
    store.write(mug, sku(), Value::text("MUG-2"));
    store.commit().expect("the same row, renamed");
    let moved = match store.answer_at(available(), mug) {
        Answer::Stale(moved) => *moved,
        other => panic!("the answer should have been refused, not {other:?}"),
    };
    assert_eq!(moved.observer, available());
    assert_eq!(
        moved.was,
        Part::cell(sku(), mug, Some(Value::text("MUG-1")))
    );
    assert_eq!(
        moved.now,
        Part::cell(sku(), mug, Some(Value::text("MUG-2")))
    );
    assert!(
        store.answers().is_empty(),
        "a refused answer is dropped rather than left on file to be found again"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_refused_or_undone_write_expires_no_answer() {
    // The milestone-6 counterpart of "a refusal appended nothing", proven at the layer a refusal happens:
    // a basis is re-asked of `committed`, so a staged write that never became a state cannot invalidate an
    // answer — and neither can one that was discarded.
    let dir = scratch("abort-answers");
    let mut store = Store::create(&dir, &header()).expect("a store");
    let mug = store.create(product());
    store.write(mug, sku(), Value::text("MUG-1"));
    store.commit().expect("one product");
    let at = store.version();
    let bytes = store.journal_bytes();
    store
        .note_answer(
            available(),
            Held::instance(mug),
            Entry::new(
                Value::Int(1),
                basis_on(mug, sku(), Some(Value::text("MUG-1"))),
                at,
            ),
        )
        .expect("acknowledged");
    store.write(mug, sku(), Value::text("MUG-2"));
    assert!(
        matches!(store.answer_at(available(), mug), Answer::Serve(_)),
        "a read of the working half is not a change to the state the answer describes"
    );
    assert_eq!(store.abort(), 1, "the staged write set is discarded");
    assert!(
        matches!(store.answer_at(available(), mug), Answer::Serve(_)),
        "and the answer it would have spoiled is still served"
    );
    assert_eq!(
        store.journal_bytes(),
        bytes,
        "nothing of this reached the log"
    );
    assert_eq!(store.answers().dropped(), 0);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn an_answer_about_a_version_the_log_has_not_proved_is_refused() {
    let dir = scratch("answer-uncommitted");
    let mut store = Store::create(&dir, &header()).expect("a store");
    let mug = store.create(product());
    store.write(mug, sku(), Value::text("MUG-1"));
    store.commit().expect("one product");
    let ahead = store.version() + 1;
    let error = store
        .note_answer(
            available(),
            Held::instance(mug),
            Entry::new(
                Value::Int(1),
                basis_on(mug, sku(), Some(Value::text("MUG-1"))),
                ahead,
            ),
        )
        .expect_err(
            "a version the log has not acknowledged describes a state that may never exist",
        );
    assert_eq!(error.kind, crate::dependency::Kind::AnswerUncommitted);
    assert_eq!(
        error.kind.code(),
        crate::diagnostic::code::DEP_ANSWER_UNCOMMITTED
    );
    assert!(
        error.kind.is_caller_fault(),
        "the only dependency failure that is the caller's ordering mistake"
    );
    assert!(store.answers().is_empty(), "a refusal caches nothing");
    // Make the version real, and the same answer becomes acceptable.
    store.create(product());
    store.commit().expect("version 2");
    let at = store.version();
    assert_eq!(at, ahead);
    store
        .note_answer(
            available(),
            Held::instance(mug),
            Entry::new(
                Value::Int(1),
                basis_on(mug, sku(), Some(Value::text("MUG-1"))),
                at,
            ),
        )
        .expect("and now the log has proved the version it was computed at");
    assert_eq!(store.answers().len(), 1);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn one_call_proves_both_derived_structures_and_names_the_band_that_failed() {
    let dir = scratch("verify-both");
    let mut store = Store::create(&dir, &header()).expect("a store");
    let mug = store.create(product());
    store.write(mug, sku(), Value::text("MUG-1"));
    store.commit().expect("one product");
    let at = store.version();
    store
        .note_answer(
            available(),
            Held::instance(mug),
            Entry::new(
                Value::Int(1),
                basis_on(mug, sku(), Some(Value::text("MUG-1"))),
                at,
            ),
        )
        .expect("acknowledged");
    store
        .verify()
        .expect("indexes and answers alike agree with the state");
    // Reach past the store's own write path so the log is right and the cache is wrong — the only way to
    // make change tracking fail on purpose, which is what UAR062 exists to catch.
    let mut broken = store.state().clone();
    Host::write(&mut broken, mug, sku(), Value::text("MUG-3"));
    store.committed = broken;
    let failure = match store.verify() {
        Err(failure) => failure,
        Ok(()) => panic!("an answer whose basis moved must not verify"),
    };
    assert_eq!(failure.code(), crate::diagnostic::code::DEP_ANSWER_STALE);
    assert!(
        matches!(failure, Integrity::Reactive(_)),
        "a dependency code is reported as a dependency failure and not as a memory one"
    );
    assert!(
        !failure.is_caller_fault(),
        "the caller cannot repair this build's change tracking"
    );
    assert!(
        !store.answers().holds(available(), Held::instance(mug)),
        "verifying refused the answer out of the region as well as out loud"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_store_answers_a_derived_read_through_the_host_contract() {
    // The engine never names this file, so what it can get from a store is only what `Host` can say: served,
    // stale, absent — and a boolean for an answer it offers up.
    let dir = scratch("host-answers");
    let mut store = Store::create(&dir, &header()).expect("a store");
    let mug = store.create(product());
    store.write(mug, sku(), Value::text("MUG-1"));
    store.commit().expect("one product");
    let held = Held::instance(mug);
    assert_eq!(
        Host::answer(&mut store, available(), held),
        Cached::Absent,
        "nothing has been evaluated here yet"
    );
    assert!(
        Host::note_answer(
            &mut store,
            available(),
            held,
            Value::Int(1),
            basis_on(mug, sku(), Some(Value::text("MUG-1"))),
        ),
        "an answer computed inside an activation is computed at an acknowledged version by construction"
    );
    let version = store.version();
    assert_eq!(
        Host::answer(&mut store, available(), held),
        Cached::Served {
            value: Value::Int(1),
            at: version
        },
        "and the served answer says which version it was true at"
    );
    store.write(mug, sku(), Value::text("MUG-2"));
    store.commit().expect("the basis moves");
    assert_eq!(
        Host::answer(&mut store, available(), held),
        Cached::Stale,
        "the store refuses its own answer without the engine asking it to"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn nothing_derived_survives_an_open() {
    let dir = scratch("reopen-answers");
    let mut store = Store::create(&dir, &header()).expect("a store");
    let mug = store.create(product());
    store.write(mug, sku(), Value::text("MUG-1"));
    store.commit().expect("one product");
    let at = store.version();
    store
        .note_answer(
            available(),
            Held::instance(mug),
            Entry::new(
                Value::Int(1),
                basis_on(mug, sku(), Some(Value::text("MUG-1"))),
                at,
            ),
        )
        .expect("acknowledged");
    let bytes = store.journal_bytes();
    assert_eq!(store.answers().len(), 1);
    drop(store);
    let mut back = Store::open(&dir, &header()).expect("the state comes back");
    assert!(
        back.answers().is_empty(),
        "and the answers do not: nothing here was ever written, so there is nothing to read back"
    );
    assert_eq!(
        back.journal_bytes(),
        bytes,
        "holding an answer took no byte in the log"
    );
    assert!(back.verify().is_ok(), "and an empty region verifies");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_committed_key_is_answered_from_the_log_and_a_staged_one_is_not() {
    let dir = scratch("key-ledger");
    let mut store = Store::create(&dir, &header()).expect("a store");
    let mug = store.create(product());
    store.write(mug, sku(), Value::text("MUG-1"));
    store.commit().expect("one product");
    assert!(
        store.keys().is_empty(),
        "nothing has been a command yet, and an empty ledger is the honest answer"
    );
    let key = Record::executed(
        b"R-7",
        purchase(),
        vec![(sku(), Value::text("MUG-1")), (quantity(), Value::Int(2))],
        vec![(total(), Value::decimal(2500, 2))],
    );
    store.note_executed(key.clone());
    assert_eq!(
        store.staged().first(),
        Some(&key),
        "the key leads the frame it was written into"
    );
    assert!(
        store.proven(b"R-7").expect("the log is readable").is_none(),
        "a key that was only staged has answered nothing"
    );
    store.commit().expect("and now it is durable");
    assert_eq!(
        store.keys().len(),
        1,
        "the commit folded its own records in"
    );
    let proven = store
        .proven(b"R-7")
        .expect("the log is readable")
        .expect("the commit wrote the key");
    assert_eq!(proven.operation, purchase());
    assert_eq!(
        proven.outputs,
        vec![(total(), Value::decimal(2500, 2))],
        "the answer comes back as the log holds it, arguments included"
    );
    let bytes = store.journal_bytes();
    drop(store);
    let mut back = Store::open(&dir, &header()).expect("the state comes back");
    assert_eq!(
        back.keys().len(),
        1,
        "and the ledger with it — rebuilt from the log, which is the only place it was ever stored"
    );
    assert!(back.proven(b"R-7").expect("readable").is_some());
    assert_eq!(
        back.journal_bytes(),
        bytes,
        "asking a key took no byte, which is what makes a retry free"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_key_another_writer_committed_is_answered_from_the_file_and_not_from_wishful_memory() {
    // The stale-handle case, which is the one a key cache kept in a process would have got wrong: this
    // handle's ledger was built before the other commit, so it has to notice the log moved and read it.
    let (dir, mut mine) = opened("other-writer-key");
    let version = mine.version();
    let mut theirs = Store::open(&dir, &header()).expect("the same directory opens twice");
    theirs.note_executed(Record::executed(
        b"R-1",
        purchase(),
        Vec::new(),
        vec![(total(), Value::decimal(100, 2))],
    ));
    theirs.commit().expect("and one of them may write");
    assert!(
        mine.keys().is_empty(),
        "this handle has not read that commit into its ledger yet"
    );
    let proven = mine
        .proven(b"R-1")
        .expect("the log is readable")
        .expect("but the file held the answer, and said so");
    assert_eq!(proven.operation, purchase());
    assert_eq!(mine.keys().len(), 1, "and the ledger is the file's now");
    assert_eq!(
        mine.version(),
        version,
        "without this handle adopting the version it read: a key answer must not hide a stale writer, \
             which is what the isolation refusal is for"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---- Stage 5.5: the verified post-graph is the published graph ----

/// Finding `B`, Stage 5.5: a commit folds and verifies a post-graph and then publishes *that* graph, rather
/// than cloning `working` a second time. The published `committed` half is therefore the very graph the
/// verification accepted — equal to a from-scratch recomputation of `fold(committed, staged)` — and the
/// derived indexes describe exactly it.
#[test]
fn a_commit_publishes_the_verified_graph_not_a_second_copy_of_working() {
    let (dir, mut store) = opened("publish-reuse");
    let mug = ObjId::new(product(), 1);
    store.write(mug, price(), Value::decimal(1999, 2));
    // The full recomputation, made here independently of the commit: fold the staged write set onto a copy
    // of the committed state. This is exactly the graph `verify_staged` builds and now hands back.
    let mut expected = store.state().clone();
    expected
        .fold_all(store.staged())
        .expect("the staged records replay onto the committed state");
    let wanted = expected.digest().expect("a recomputed state is digestible");
    let before = store
        .state()
        .digest()
        .expect("the committed state is digestible");
    assert_ne!(wanted, before, "the write must actually move the state");

    let version = store.commit().expect("the write commits");

    // The published committed half equals the recomputation, not a second copy of `working`.
    assert_eq!(
        store.state().digest().expect("committed is digestible"),
        wanted,
        "the committed state is the verified post-graph"
    );
    assert_eq!(store.version(), version);
    // The invariant the two-graph model rests on survives publication: `working` still agrees with `committed`.
    assert_eq!(
        store.working().digest().expect("working is digestible"),
        wanted,
        "the working half and the published half did not drift"
    );
    // The derived answers describe the published graph and are current with it.
    let rebuilt =
        Indexes::build(store.state(), version).expect("a fresh rebuild of the published state");
    assert_eq!(
        store.indexes(),
        &rebuilt,
        "the index is a rebuild of the very graph that was published"
    );
    assert!(
        store.verify().is_ok(),
        "and the whole store verifies after publication"
    );
    fs::remove_dir_all(&dir).ok();
}

/// If `verify_staged` refuses, nothing below it runs: the committed half does not move, the log gains no
/// frame, and the write set survives for a retry or an abort. Reaching past the write path — mutating
/// `working` without staging a record — is the only way to make the proof fire, and it is the condition it
/// exists to catch.
#[test]
fn a_verification_failure_publishes_nothing_and_appends_no_frame() {
    let (dir, mut store) = opened("verify-fail");
    let mug = ObjId::new(product(), 1);
    let committed = store
        .state()
        .digest()
        .expect("the committed state is digestible");
    let version = store.version();
    let bytes = store.journal_bytes();
    store.write(mug, price(), Value::decimal(500, 2));
    Host::write(&mut store.working, mug, name(), Value::text("UNRECORDED"));

    let error = store
        .commit()
        .expect_err("a state its write set cannot produce must refuse the commit");
    assert_eq!(error.kind, Kind::DigestMismatch, "{error}");
    assert_eq!(
        error.kind.code(),
        crate::diagnostic::code::MEM_DIGEST_MISMATCH
    );
    // The proof runs before the append and before publication, so neither the file nor the committed half moved.
    assert_eq!(
        store.state().digest().expect("committed still digestible"),
        committed,
        "a refused verification published no graph"
    );
    assert_eq!(store.version(), version, "and took no version");
    assert_eq!(
        store.journal_bytes(),
        bytes,
        "the log holds no frame for a refused commit"
    );
    assert!(
        !store.staged().is_empty(),
        "the write set survives for a retry"
    );
    fs::remove_dir_all(&dir).ok();
}

/// The publication line sits *after* `journal.commit_as`, so a failed append — here, a device that cannot be
/// written because the log file is gone — short-circuits before the new committed graph is ever installed.
/// A reader still sees only the old, durable state.
#[test]
fn a_failed_append_publishes_nothing() {
    let (dir, mut store) = opened("append-fail");
    let mug = ObjId::new(product(), 1);
    let committed = store
        .state()
        .digest()
        .expect("the committed state is digestible");
    let version = store.version();
    store.write(mug, price(), Value::decimal(700, 2));
    let staged = store.staged().len();
    fs::remove_file(Store::journal_path(&dir)).expect("the journal file can be removed");

    let error = store
        .commit()
        .expect_err("an append that cannot reach the device must fail the commit");
    assert_eq!(error.kind, Kind::Unwritable, "{error}");
    assert_eq!(
        store.state().digest().expect("committed still digestible"),
        committed,
        "a failed append published no new state"
    );
    assert_eq!(
        store.version(),
        version,
        "no version was taken from a failed append"
    );
    assert_eq!(
        store.staged().len(),
        staged,
        "the write set is retained for a retry"
    );
    fs::remove_dir_all(&dir).ok();
}

/// The reused post-graph replays identically from the log alone: the transaction carried a `Record::Executed`
/// — which folds as a no-op — and a reopen still reproduces exactly the state that was published, key included.
#[test]
fn the_reused_graph_reopens_as_the_same_state_including_a_key_record() {
    let (dir, mut store) = opened("reuse-reopen");
    let mug = ObjId::new(product(), 1);
    let ann = ObjId::new(customer(), 1);
    store.write(mug, price(), Value::decimal(1500, 2));
    store.connect(bought(), ann, mug);
    store.note_executed(Record::executed(
        b"R-9",
        purchase(),
        vec![(sku(), Value::text("MUG-1"))],
        vec![(total(), Value::decimal(1500, 2))],
    ));
    store
        .commit()
        .expect("a transaction with an idempotency key commits");
    let published = store.digest().expect("the published state is digestible");
    drop(store);

    let mut back = Store::open(&dir, &header()).expect("the directory reopens");
    assert_eq!(
        back.digest().expect("a full replay reproduces the state"),
        published,
        "replaying the log yields exactly the graph publication reused"
    );
    assert!(
        back.proven(b"R-9").expect("the log is readable").is_some(),
        "the key rode the same frame and survived reopen"
    );
    assert_eq!(back.commits(), 2);
    fs::remove_dir_all(&dir).ok();
}

/// The empty-write-set short-circuit is untouched by the reuse: `verify_staged` still runs (its returned
/// graph is simply dropped), and a commit that staged nothing takes no version and writes no frame.
#[test]
fn a_commit_of_nothing_after_reuse_still_takes_no_version() {
    let (dir, mut store) = opened("reuse-empty");
    let mug = ObjId::new(product(), 1);
    store.write(mug, price(), Value::decimal(10, 2));
    let version = store.commit().expect("one write commits");
    let bytes = store.journal_bytes();

    let again = store.commit().expect("a commit of nothing is a no-op");
    assert_eq!(again, version, "and took no version");
    assert_eq!(store.journal_bytes(), bytes, "the log is unchanged");
    assert_eq!(
        store.state().digest().expect("committed is digestible"),
        store.working().digest().expect("working is digestible"),
        "the halves still agree after an empty commit"
    );
    fs::remove_dir_all(&dir).ok();
}
