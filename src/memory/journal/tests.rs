use super::*;
use crate::diagnostic::code;
use crate::identity::{AppVersion, ObjId, SymbolId, fingerprint};
use crate::memory::Scope;
use crate::memory::codec::crc32;
use crate::value::Value;
use std::io::Write;
use std::sync::atomic::{AtomicUsize, Ordering};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

/// Each test gets its own directory under the system temp root. Borrowing a crate for a directory name
/// is not worth a dependency, and a collision between two test threads would be a worse trade.
fn scratch(tag: &str) -> PathBuf {
    let nth = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("uar-journal-{}-{tag}-{nth}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("a scratch directory can be made");
    dir
}

fn sym(text: &str) -> SymbolId {
    fingerprint(text)
}

fn header() -> StoreHeader {
    StoreHeader::of(
        sym("shop.app"),
        AppVersion::parse("1.0.0").expect("a strict version"),
    )
}

fn obj(seq: u64) -> ObjId {
    ObjId::new(sym("shop.unit.product"), seq)
}

fn cell(seq: u64) -> Scope {
    Scope::Instance {
        obj: obj(seq),
        field: sym("shop.unit.product.name"),
    }
}

/// Open a fresh journal whose file sits at `dir/state.journal`.
fn create(tag: &str) -> (PathBuf, Journal) {
    let dir = scratch(tag);
    let journal = Journal::create(&path(&dir), &header()).expect("a new journal can be made");
    (dir, journal)
}

fn path(dir: &Path) -> PathBuf {
    dir.join("state.journal")
}

fn opens(file: &Path) -> Vec<Record> {
    let (_, replay) = Journal::attach(file, &header()).expect("the log opens");
    replay.all().cloned().collect()
}

#[test]
fn a_committed_log_comes_back_as_the_state_that_was_made() {
    let (dir, mut journal) = create("round");
    journal
        .commit(&[Record::create(obj(7))])
        .expect("the first commit");
    journal
        .commit(&[Record::create(obj(8)), Record::erase(obj(7))])
        .expect("the second commit");
    assert_eq!(journal.version(), 2);
    assert_eq!(journal.commits(), 2);
    drop(journal);

    let (_, replay) = Journal::attach(&path(&dir), &header()).expect("the log opens");
    assert_eq!(replay.commits(), 2);
    assert_eq!(replay.records(), 3);
    assert_eq!(replay.version, 2);
    assert_eq!(replay.torn, None, "a clean log says nothing about a tail");
    assert_eq!(
        replay.frames[1].records,
        vec![Record::create(obj(8)), Record::erase(obj(7))],
        "records keep the order they were staged in, which is what makes replay a fold"
    );
    assert_eq!(
        opens(&path(&dir)),
        vec![
            Record::create(obj(7)),
            Record::create(obj(8)),
            Record::erase(obj(7))
        ],
        "and the whole log reads back as one ordered sequence of facts"
    );
    fs::remove_dir_all(&dir).expect("scratch cleanup");
}

#[test]
fn a_frame_reports_what_it_cost_and_the_file_agrees() {
    let (dir, mut journal) = create("size");
    let before = journal.bytes();
    let written = journal
        .commit(&[Record::create(obj(1)), Record::set(cell(1), Value::Int(9))])
        .expect("a small commit");
    assert_eq!(
        usize::try_from(journal.bytes() - before).ok(),
        Some(written)
    );
    assert_eq!(
        fs::metadata(path(&dir)).expect("the log is there").len(),
        journal.bytes(),
        "the journal's own count is the file's length, so a report needs no second read"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_torn_tail_is_dropped_and_everything_before_it_is_kept() {
    let (dir, mut journal) = create("torn");
    journal
        .commit(&[Record::create(obj(1)), Record::create(obj(2))])
        .expect("one full commit");
    journal
        .commit(&[Record::create(obj(3))])
        .expect("two full commits");
    let good = journal.bytes();
    drop(journal);

    // The exact shape a crash leaves: a length that arrived, and then nothing else did.
    let file = path(&dir);
    fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .and_then(|mut handle| handle.write_all(&[9, 0, 0, 0, 2, 3, 0]))
        .expect("a half frame can be appended");
    assert!(fs::metadata(&file).expect("the log is there").len() > good);

    let (mut reopened, replay) = Journal::attach(&file, &header()).expect("the log opens");
    assert_eq!(replay.commits(), 2, "both acknowledged commits survive");
    assert_eq!(replay.version, 2);
    let why = replay.torn.expect("the accident is reported as an event");
    assert!(why.contains("never finished"), "{why}");
    assert_eq!(replay.good_bytes, good);
    assert_eq!(
        fs::metadata(&file).expect("the log is there").len(),
        reopened.bytes(),
        "recovery truncates the file it repaired, so the next open sees the same log"
    );
    // And the log is usable afterwards, which is the whole point of repairing rather than refusing.
    reopened
        .commit(&[Record::create(obj(4))])
        .expect("a commit after recovery");
    drop(reopened);
    let (_, again) = Journal::attach(&file, &header()).expect("the repaired log opens");
    assert_eq!(again.commits(), 3);
    assert_eq!(again.version, 3);
    assert_eq!(again.torn, None, "the repair was real rather than cosmetic");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_torn_tail_an_observer_reports_is_a_tail_it_left_standing() {
    // The rule `read` states, for a whole open: a probe must not destroy the bytes it was curious about.
    // `observe` differs from `attach` by the truncation and by nothing a report reads.
    let (dir, mut journal) = create("observed");
    journal
        .commit(&[Record::create(obj(1)), Record::create(obj(2))])
        .expect("one full commit");
    let good = journal.bytes();
    drop(journal);

    let file = path(&dir);
    fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .and_then(|mut handle| handle.write_all(&[9, 0, 0, 0, 2, 3, 0]))
        .expect("a half frame can be appended");
    let torn = fs::metadata(&file).expect("the log is there").len();
    assert!(torn > good, "the tail is bytes on the file, not a rumour");

    let (mut handle, replay) =
        Journal::observe(&file, &header()).expect("a reader reads the same log");
    assert_eq!(replay.commits(), 1, "the acknowledged half is believed");
    assert_eq!(replay.good_bytes, good);
    let why = replay.torn.expect("and the accident is reported");
    assert!(why.contains("never finished"), "{why}");
    assert_eq!(handle.bytes(), good, "the handle knows what the log proved");
    assert_eq!(
        fs::metadata(&file).expect("the log is there").len(),
        torn,
        "which is the whole of the promise: nothing was cut"
    );
    let error = handle
        .commit(&[Record::create(obj(3))])
        .expect_err("a handle that left a tail may not build on one");
    assert_eq!(error.kind, Kind::Unwritable);
    assert_eq!(
        fs::metadata(&file).expect("the log is still there").len(),
        torn,
        "and the refusal costs the log no byte either"
    );
    drop(handle);

    // The writer's opening settles the same tail, which is the difference the two functions exist to make.
    let (mut repaired, replay) = Journal::attach(&file, &header()).expect("the log opens");
    assert!(
        replay.torn.is_some(),
        "reported once more, precisely because it was still there"
    );
    assert_eq!(
        fs::metadata(&file).expect("the log is there").len(),
        good,
        "and truncated by the handle that was allowed to"
    );
    repaired
        .commit(&[Record::create(obj(3))])
        .expect("a commit after the repair");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_whole_frame_with_a_bad_checksum_is_refused_rather_than_skipped() {
    let (dir, mut journal) = create("crc");
    journal
        .commit(&[Record::create(obj(1))])
        .expect("first commit");
    let start = usize::try_from(journal.bytes()).expect("a small log");
    journal
        .commit(&[Record::create(obj(2))])
        .expect("second commit");
    drop(journal);

    let file = path(&dir);
    let mut raw = fs::read(&file).expect("the log can be read");
    // Damage one byte of the last frame's body and leave the checksum alone: the frame is whole and
    // disbelieved, which is the case recovery must never treat as a tail.
    raw[start + 5] ^= 0xff;
    fs::write(&file, raw).expect("the damage can be written");

    let error = Journal::attach(&file, &header())
        .expect_err("a whole frame that fails its checksum is damage, not a crash");
    assert_eq!(error.kind, Kind::RecordCorrupt);
    assert_eq!(error.kind.code(), code::MEM_RECORD_CORRUPT);
    assert!(error.detail.contains("checksum"), "{error}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_frame_that_lies_about_its_records_is_reported_as_a_digest_mismatch() {
    let (dir, mut journal) = create("digest");
    let start = usize::try_from(journal.bytes()).expect("a header-sized log");
    journal
        .commit(&[Record::create(obj(1)), Record::create(obj(2))])
        .expect("one commit to rewrite honestly-badly");
    drop(journal);

    // Change a record's tag, then repair the checksum so the frame looks whole. What is left for the
    // digest to catch is exactly what a checksum cannot: bytes that arrived and then changed.
    let file = path(&dir);
    let mut raw = fs::read(&file).expect("the log can be read");
    let frame = &mut raw[start..];
    let len = usize::try_from(u32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]))
        .expect("a sane length");
    frame[4 + COMMIT_HEAD] ^= 0x01;
    let crc = crc32(&frame[4..4 + len]).to_le_bytes();
    frame[4 + len..8 + len].copy_from_slice(&crc);
    fs::write(&file, raw).expect("the spliced frame can be written");

    let error =
        Journal::attach(&file, &header()).expect_err("a frame must hold the records it promised");
    assert_eq!(error.kind, Kind::DigestMismatch);
    assert_eq!(error.kind.code(), code::MEM_DIGEST_MISMATCH);
    assert!(error.detail.contains("digest"), "{error}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_spliced_log_that_runs_backwards_is_damage_and_not_a_rewind() {
    let (dir, mut journal) = create("order");
    journal
        .commit(&[Record::create(obj(1))])
        .expect("first commit");
    let start = usize::try_from(journal.bytes()).expect("a small log");
    journal
        .commit(&[Record::create(obj(2)), Record::create(obj(3))])
        .expect("second commit");
    drop(journal);

    // Renumber the second frame as version 1 and fix its checksum: only the ordering promise breaks,
    // which is what a splice that lost a frame looks like.
    let file = path(&dir);
    let mut raw = fs::read(&file).expect("the log can be read");
    let frame = &mut raw[start..];
    let len = usize::try_from(u32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]))
        .expect("a sane length");
    frame[5..13].copy_from_slice(&1u64.to_le_bytes());
    let crc = crc32(&frame[4..4 + len]).to_le_bytes();
    frame[4 + len..8 + len].copy_from_slice(&crc);
    fs::write(&file, raw).expect("the reordered frame can be written");

    let error = Journal::attach(&file, &header()).expect_err("commits are appended in order");
    assert_eq!(error.kind, Kind::RecordCorrupt);
    assert!(error.detail.contains("version"), "{}", error.detail);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_transaction_larger_than_a_frame_never_reaches_the_file() {
    let (dir, mut journal) = create("large");
    let file = path(&dir);
    let before = fs::metadata(&file).expect("the header is written").len();
    let big = Value::text("x".repeat(crate::memory::codec::MAX_BLOB).as_str());
    let records: Vec<Record> = (0..8)
        .map(|nth| {
            Record::set(
                Scope::Instance {
                    obj: obj(nth + 1),
                    field: sym("shop.unit.product.notes"),
                },
                big.clone(),
            )
        })
        .collect();
    let error = journal
        .commit(&records)
        .expect_err("eight megabytes is not one transaction");
    assert_eq!(error.kind, Kind::RecordTooLarge);
    assert_eq!(error.kind.code(), code::MEM_RECORD_TOO_LARGE);
    assert_eq!(journal.bytes(), before);
    assert_eq!(journal.version(), 0, "a refused commit is not counted");
    assert_eq!(
        fs::metadata(&file).expect("the log is there").len(),
        before,
        "and nothing of it reached the file, so the log is still readable"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn one_legal_field_always_fits_one_frame() {
    // The two limits have to agree with each other, or the smaller one is unreachable and the larger one
    // is a lie. A single value at the format's ceiling must be commitable.
    let (dir, mut journal) = create("fits");
    let big = Value::text("y".repeat(crate::memory::codec::MAX_BLOB).as_str());
    let record = Record::set(
        Scope::Instance {
            obj: obj(1),
            field: sym("shop.unit.product.notes"),
        },
        big,
    );
    journal
        .commit(std::slice::from_ref(&record))
        .expect("one legal field fits one frame");
    let file = path(&dir);
    drop(journal);
    assert_eq!(opens(&file), vec![record]);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_frame_claiming_more_than_the_limit_is_refused_without_being_read() {
    let (dir, journal) = create("greedy");
    let file = path(&dir);
    drop(journal);
    // A damaged length prefix must not become an allocation request. The bytes it claims need not exist.
    let mut raw = fs::read(&file).expect("the header is there");
    raw.extend_from_slice(&u32::MAX.to_le_bytes());
    fs::write(&file, raw).expect("the claim can be written");
    let error = Journal::attach(&file, &header()).expect_err("the claim is not believed");
    assert_eq!(error.kind, Kind::RecordTooLarge);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn an_empty_transaction_is_refused_because_it_would_commit_nothing() {
    let (dir, mut journal) = create("empty");
    let error = journal
        .commit(&[])
        .expect_err("a version must name a change, not a pause");
    assert_eq!(error.kind, Kind::RecordCorrupt);
    assert_eq!(journal.version(), 0);
    assert!(
        !error.kind.is_caller_fault(),
        "UAR036 is the log's own story"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn absence_cannot_be_carried_by_a_frame_either() {
    let (dir, mut journal) = create("missing");
    let before = journal.bytes();
    let smuggled = Record::set(cell(1), Value::List(vec![Value::Missing].into()));
    let error = journal
        .commit(&[smuggled])
        .expect_err("the record grammar refuses before the log sees it");
    assert_eq!(error.kind, Kind::ValueUnencodable);
    assert_eq!(journal.bytes(), before, "and nothing reached the file");
    assert_eq!(journal.version(), 0);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_log_that_is_not_a_journal_says_so_before_it_is_replayed() {
    let dir = scratch("notalog");
    let foreign = dir.join("other.journal");
    fs::write(&foreign, b"SQLite format 3").expect("another system's file can be placed here");
    let error = Journal::read_header(&foreign).expect_err("that is not our log");
    assert_eq!(error.kind, Kind::Unreadable);
    assert!(error.to_string().contains("magic"), "{error}");

    // Magic with nothing after it: not a torn transaction, but a log that never said who it belongs to.
    let bare = dir.join("bare.journal");
    fs::write(&bare, MAGIC.to_le_bytes()).expect("a headerless log can be placed here");
    let error = Journal::attach(&bare, &header()).expect_err("there is no header to believe");
    assert_eq!(error.kind, Kind::RecordCorrupt);

    let empty = dir.join("empty.journal");
    fs::write(&empty, []).expect("an empty file can be placed here");
    let error = Journal::attach(&empty, &header()).expect_err("an empty file is not a store");
    assert_eq!(error.kind, Kind::Unreadable);

    let gone = dir.join("absent.journal");
    let error = Journal::read_header(&gone).expect_err("a missing path is not a store either");
    assert_eq!(error.kind, Kind::Unreadable);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_stores_header_is_matched_on_open_and_every_mismatch_names_itself() {
    let dir = scratch("match");
    let file = path(&dir);
    let written = header();
    Journal::create(&file, &written).expect("a journal for shop");

    let cases = [
        (
            StoreHeader {
                app: sym("crm.app"),
                ..written.clone()
            },
            Kind::AppMismatch,
        ),
        (
            StoreHeader {
                format: written.format + 1,
                ..written.clone()
            },
            Kind::FormatUnsupported,
        ),
        (
            StoreHeader {
                version: AppVersion::parse("2.0.0").expect("a strict version"),
                ..written.clone()
            },
            Kind::VersionMismatch,
        ),
        (
            StoreHeader {
                identity_scheme: written.identity_scheme + 1,
                ..written.clone()
            },
            Kind::SchemeMismatch,
        ),
    ];
    for (claim, expected) in cases {
        let error = Journal::attach(&file, &claim)
            .expect_err("state cannot be opened as something it is not");
        assert_eq!(
            error.kind, expected,
            "{claim:?} was accepted as {written:?}"
        );
    }
    Journal::attach(&file, &written).expect("the store it is opens");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn creating_over_an_existing_log_is_a_refusal_not_an_overwrite() {
    let (dir, journal) = create("clobber");
    let file = path(&dir);
    let kept = journal.bytes();
    drop(journal);
    let error = Journal::create(&file, &header()).expect_err("the log holds a shop's history");
    assert_eq!(error.kind, Kind::Unwritable);
    assert_eq!(
        fs::metadata(&file).expect("the log is there").len(),
        kept,
        "and it is untouched"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_step_moves_the_version_the_log_is_at_without_rewriting_the_header() {
    // The whole claim of the design in one test: a migration is appended, so the file never passes through a
    // state where its header and its records disagree. Checked byte-for-byte, because *nothing* before the new
    // frame may move — a header rewrite would be the smallest case of a much larger broken promise.
    let (dir, mut journal) = create("upgrade");
    let created = header();
    let file = path(&dir);
    journal
        .commit(&[Record::create(obj(1))])
        .expect("an ordinary commit");
    assert_eq!(
        journal.reached(),
        created.version,
        "a log with no step is at the version it was created at"
    );
    let before = fs::read(&file).expect("the log can be read");
    let to = AppVersion::parse("1.1.0").expect("a strict version");
    journal
        .commit(&[
            Record::unset(cell(1)),
            Record::set(cell(1), Value::Int(4)),
            Record::upgraded(created.version, to),
        ])
        .expect("a migration rides one transaction, cells and step together");
    let after = fs::read(&file).expect("the log can be read");
    assert_eq!(
        &after[..before.len()],
        &before[..],
        "a migration appends, and a byte changed in the frames already written"
    );
    assert_eq!(journal.reached(), to);
    assert_eq!(
        journal.header().as_of(journal.reached()).version,
        to,
        "and the handle composes to what a reopen folds from the file"
    );
    assert_eq!(
        journal.header().version,
        created.version,
        "the handle still reports where the store came from"
    );
    drop(journal);

    // A reopen folds the same answer from the same frames, which is the only reason the header may stay put.
    let (again, replay) = Journal::attach(
        &file,
        &StoreHeader {
            version: to,
            ..created.clone()
        },
    )
    .expect("a migrated store opens as the version it reached");
    assert_eq!(
        again.reached(),
        to,
        "the reopened handle folds the step too"
    );
    assert_eq!(again.header().version, created.version);
    assert_eq!(replay.upgrades, vec![(created.version, to)]);
    assert_eq!(replay.reached(created.version), to);
    assert_eq!(
        replay.reached(to),
        to,
        "a step at the end is the answer, once"
    );
    assert_eq!(
        Journal::read_header(&file)
            .expect("the header still reads")
            .version,
        created.version,
        "what the file claims about its origin is unchanged"
    );
    assert_eq!(
        Journal::effective(&file).expect("the log says").version,
        to,
        "and what it is at is the header plus the steps"
    );
    // Every identity in the log survived the step, because the step moved no cell by itself.
    assert_eq!(
        replay.all().cloned().collect::<Vec<_>>(),
        vec![
            Record::create(obj(1)),
            Record::unset(cell(1)),
            Record::set(cell(1), Value::Int(4)),
            Record::upgraded(created.version, to),
        ]
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_migrated_store_refuses_the_definition_that_created_it() {
    // The refusal this design gives for free. After the step, a build still believing 1.0.0 cannot open the
    // store: the version a store holds is now the replayed one, so an old definition is stopped at the header
    // check rather than allowed to write cells the migration moved.
    let (dir, mut journal) = create("stale");
    let created = header();
    let to = AppVersion::parse("1.1.0").expect("a strict version");
    journal
        .commit(&[Record::upgraded(created.version, to)])
        .expect("a step is a record like any other");
    drop(journal);
    let error = Journal::attach(&path(&dir), &created)
        .expect_err("1.0.0 is no longer the version this store is at");
    assert_eq!(error.kind, Kind::VersionMismatch);
    // And it still opens as the application it belongs to: only the version moved.
    Journal::attach(
        &path(&dir),
        &StoreHeader {
            version: to,
            ..created.clone()
        },
    )
    .expect("the migrated store is readable");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn several_steps_leave_the_last_one_standing() {
    // A chain of migrations is the ordinary case after two releases, and the answer must be the destination
    // rather than the first step or the count of them.
    let (dir, mut journal) = create("chain");
    let at = |text: &str| AppVersion::parse(text).expect("a strict version");
    journal
        .commit(&[Record::upgraded(at("1.0.0"), at("1.1.0"))])
        .expect("the first step");
    journal
        .commit(&[Record::upgraded(at("1.1.0"), at("2.0.0"))])
        .expect("the second step");
    assert_eq!(journal.reached(), at("2.0.0"));
    assert_eq!(
        journal.header().as_of(journal.reached()).version,
        at("2.0.0"),
        "and not the sum of the steps"
    );
    drop(journal);
    let (_, replay) = Journal::attach(
        &path(&dir),
        &StoreHeader {
            version: at("2.0.0"),
            ..header()
        },
    )
    .expect("the chain opens at its end");
    assert_eq!(
        replay.upgrades,
        vec![(at("1.0.0"), at("1.1.0")), (at("1.1.0"), at("2.0.0"))],
        "a report can still name every step the store came through"
    );
    assert_eq!(replay.reached(at("1.0.0")), at("2.0.0"));
    fs::remove_dir_all(&dir).ok();
}
