//! The validation: what the log acknowledges, against what this transaction believed.
//!
//! # The rule, and why it is a version rather than a comparison
//!
//! [`Journal::commit_as`](crate::memory::Journal::commit_as) writes the version a transaction believed into
//! the commit frame next to the version the log produced. A commit is therefore allowed when, and only when,
//! the file still holds the version the transaction read from:
//!
//! | what the probe finds | meaning | outcome |
//! |---|---|---|
//! | the log is the length this handle left it | nobody wrote since this transaction read | the records are appended |
//! | head ahead of the believed version | another writer's transaction is on the log | refused, [`Kind::VersionConflict`] |
//! | head behind it | the log was truncated or restored from a backup under this handle | refused, [`Kind::LogShort`] |
//! | head equal, but the frames deny the sequence | two transactions reasoned from one state and both wrote, or a second writer's unfinished frame is in the way | refused, [`Kind::LogSpliced`] |
//!
//! The last row needs more than a version. A file whose frame *count* disagrees with its version number has lost
//! a frame — edited, or restored from a partial backup — so the state it now describes is one no transaction
//! reasoned from. A file that stopped inside a frame has a second writer's unfinished bytes at the end: the
//! version they follow still stands, but appending after them would put this transaction's commit where the next
//! recovery refuses to read it. Both are [`Kind::LogSpliced`] rather than a lost race, because asking again
//! produces the same answer.
//!
//! It is a version check rather than a value comparison because **instance identities do not come from reads**.
//! [`Host::create`] hands back the next sequence for a unit, which is a fact
//! about the store's *history* that no recorded observation can capture: two transactions that read nothing,
//! each created one product, and neither value a read set could compare has changed. The first committer wins
//! because the log only ever acknowledges one state as current, and a loser learns it lost before it writes
//! rather than at the next recovery.
//!
//! # What the read set is for, then
//!
//! The version decides. The read set explains. A refusal that only said "the log moved from 7 to 9" leaves a
//! person to guess which of their facts went stale, so [`compare`] re-reads every recorded fact against the
//! state the log now holds and reports the ones that disagree — which is also the only place the read set can
//! be *tested* to be complete, since a fact the engine forgot to record shows up as a conflict nobody
//! mentions. Both happen on the refusing path only: a commit that found the log unmoved re-reads nothing, so
//! the check costs one metadata call on the way that matters and nothing on the common one.
//!
//! [`Host::create`]: crate::execution::Host

use std::fmt;
use std::fs;

use crate::diagnostic::Loc;
use crate::execution::Host;
use crate::identity::{ObjId, SymbolId};
use crate::memory::{Frame, Journal, Schema, Store, StoreHeader};
use crate::transaction::error::{Error, Kind};
use crate::transaction::observed::{Observation, ReadSet, Source};
use crate::value::Value;

/// Where a store's log stood at one instant, as a read-only probe saw it.
///
/// Only a log that has been *read* has a head: [`Standing::Unmoved`] means the file never left the state this
/// handle wrote, and no frame was decoded to find that out.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Head {
    /// The last version the log proved.
    pub version: u64,
    /// What the newest committed transaction says it read from. `None` when the log holds no transaction,
    /// which is a store at version 0 rather than a store with a missing frame.
    pub expects: Option<u64>,
    /// Commit frames on the log. A log one writer produced has exactly `version` of them, because
    /// [`Journal::create`](crate::memory::Journal::create) starts at zero and nothing prunes frames away — a
    /// checkpoint shortens replay by *starting* later, not by discarding earlier frames. A count that disagrees
    /// with the number is therefore a file with a hole in it.
    pub commits: usize,
    /// Whether the file stopped inside a frame. Those bytes were never acknowledged, so the version they follow
    /// still stands — but a frame appended after them would be dropped, together with this transaction, the
    /// next time the log is opened.
    pub torn: bool,
}

impl Head {
    /// How the log stands relative to a transaction that read from `believed`.
    ///
    /// The frame arithmetic is checked here rather than deferred, because it is the one part of the file a
    /// version comparison cannot see: this transaction may hold the right number for the wrong reason. Frames
    /// deeper in the log are audited by [`history`], which is what `uar memory` runs.
    pub fn classify(&self, believed: u64) -> Option<Kind> {
        if self.version > believed {
            return Some(Kind::VersionConflict);
        }
        if self.version < believed {
            return Some(Kind::LogShort);
        }
        if self.torn || self.commits as u64 != self.version {
            return Some(Kind::LogSpliced);
        }
        // A coordinated writer states the version it read from, and the version it read from is the one the log
        // held — which for a log with no gap in it is exactly `version - 1`. Anything else is a frame that
        // believes a state this file never had.
        if self
            .expects
            .is_some_and(|expect| expect + 1 != self.version)
        {
            return Some(Kind::LogSpliced);
        }
        None
    }
}

/// Whether the log still holds the bytes the committing handle left there.
///
/// The two answers are deliberately different shapes, because they cost different things: deciding `Unmoved`
/// reads no frame, and so a healthy commit — the case that happens thousands of times — pays a metadata call
/// rather than a replay of everything the application has ever written.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Standing {
    /// The file is exactly as long as when this store's handle last acknowledged `believed`. Nothing was
    /// appended and nothing was truncated, so the belief the handle was built from still describes the file.
    Unmoved,
    /// The file is a different length, so what it now acknowledges was read out of it.
    Moved(Head),
}

/// What one committed transaction claimed about the state it reasoned from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Promise {
    /// The version the frame produced.
    pub version: u64,
    /// The version the frame believed before it wrote.
    pub expects: u64,
}

/// Every transaction on a log, as a sequence of beliefs.
///
/// Because a store never appends an empty write set, the versions a journal produces are consecutive from 1,
/// which makes the whole protocol auditable from the frames alone: transaction *n* must have expected *n-1*.
/// Anything else is two writers who each believed they were first, and the state the log now describes is the
/// one the second of them never saw.
pub fn history(frames: &[Frame]) -> Result<Vec<Promise>, Error> {
    let mut promises: Vec<Promise> = Vec::with_capacity(frames.len());
    for frame in frames {
        let expected = frame.version - 1;
        if frame.expects != expected {
            return Err(spliced(frame, expected));
        }
        if let Some(previous) = promises.last() {
            if frame.version != previous.version + 1 {
                return Err(spliced(frame, expected));
            }
        }
        promises.push(Promise {
            version: frame.version,
            expects: frame.expects,
        });
    }
    Ok(promises)
}

fn spliced(frame: &Frame, expected: u64) -> Error {
    let mut error = Error::spliced(frame.version, frame.expects, expected, frame.records.len());
    // Located by version rather than by byte offset, because [`Journal::read`](crate::memory::Journal::read)
    // hands back decoded frames and a person inspects a log with `uar memory`, which prints the same number.
    error.at = Loc::key(vec![
        crate::diagnostic::Key::name("journal"),
        crate::diagnostic::Key::name(format!("version {}", frame.version)),
    ]);
    error
}

/// How far one recorded fact disagrees with the state the log now holds.
#[derive(Clone, PartialEq, Debug)]
pub enum Movement {
    /// A cell. The field's declaration path is carried so a report can name `shop.prop.product.stock` instead
    /// of a 64-bit identity nobody reads.
    Cell {
        field: Box<str>,
        focus: crate::execution::Focus,
        was: Option<Value>,
        now: Option<Value>,
    },
    Existence {
        obj: ObjId,
        was: bool,
        now: bool,
    },
    Membership {
        unit: Box<str>,
        was: usize,
        now: usize,
    },
    Reach {
        relation: Box<str>,
        from: Option<ObjId>,
        was: usize,
        now: usize,
    },
    Edges {
        relation: Box<str>,
        was: usize,
        now: usize,
    },
    Holders {
        field: Box<str>,
        value: Value,
        was: usize,
        now: usize,
    },
}

impl fmt::Display for Movement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Movement::Cell {
                field,
                focus,
                was,
                now,
            } => write!(
                f,
                "{field} of {} was read as {}, the log says {}",
                focus.describe(),
                say(was.as_ref()),
                say(now.as_ref())
            ),
            Movement::Existence { obj, was, now } => write!(
                f,
                "instance {obj} was read as {}, the log says it is {}",
                if *was { "there" } else { "absent" },
                if *now { "there" } else { "absent" }
            ),
            Movement::Membership { unit, was, now } => {
                write!(f, "{unit} was read holding {was} instances, it holds {now}")
            }
            Movement::Reach {
                relation,
                from,
                was,
                now,
            } => write!(
                f,
                "{relation} from {} was read reaching {was}, it reaches {now}",
                from.map_or("anywhere".to_string(), |obj| obj.to_string())
            ),
            Movement::Edges { relation, was, now } => {
                write!(f, "{relation} was read holding {was} edges, it holds {now}")
            }
            Movement::Holders {
                field,
                value,
                was,
                now,
            } => write!(
                f,
                "{field} = {} was read held by {was} instance(s), it is held by {now}",
                value.render()
            ),
        }
    }
}

fn say(value: Option<&Value>) -> String {
    match value {
        None => "nothing (the store refused to answer)".to_string(),
        Some(Value::Missing) => "absent".to_string(),
        Some(other) => other.render(),
    }
}

/// Re-read every fact a transaction recorded against the state a store now holds, and report the ones that
/// disagree.
///
/// Derived answers are deliberately skipped, for the reason given in
/// [`observed`](super::observed): a conclusion is validated through the authoritative cells it was computed
/// from, and those are in the same read set. Marking a derived fact as conflicted while its inputs agreed
/// would report a race that did not happen.
pub fn compare(reads: &mut ReadSet, now: &Store, schema: Option<&Schema>) -> Vec<Movement> {
    let graph = now.state();
    let mut moved = Vec::new();
    // The snapshot is taken because `compare` both reads the set and marks it; two borrows of one
    // ReadSet would not be allowed, and a copy of the handful of facts that disagree is what the report
    // needs anyway.
    let facts: Vec<Observation> = reads.facts().cloned().collect();
    for fact in facts {
        let disagree = match &fact {
            Observation::Cell {
                focus,
                field,
                saw,
                source,
            } => {
                if *source == Source::Derived {
                    continue;
                }
                let current = graph.field(*focus, *field);
                if &current == saw {
                    None
                } else {
                    Some(Movement::Cell {
                        field: name(schema, *field),
                        focus: *focus,
                        was: saw.clone(),
                        now: current,
                    })
                }
            }
            Observation::Exists { obj, saw } => {
                let current = graph.exists(*obj);
                (current != *saw).then_some(Movement::Existence {
                    obj: *obj,
                    was: *saw,
                    now: current,
                })
            }
            Observation::Members { unit, saw, .. } => {
                let current = graph.members(*unit);
                (current.len() != *saw).then_some(Movement::Membership {
                    unit: name(schema, *unit),
                    was: *saw,
                    now: current.len(),
                })
            }
            Observation::Reach {
                from,
                relation,
                saw,
                ..
            } => {
                let current = graph.reach(*from, *relation);
                (current.len() != *saw).then_some(Movement::Reach {
                    relation: name(schema, *relation),
                    from: *from,
                    was: *saw,
                    now: current.len(),
                })
            }
            Observation::Edges { relation, saw, .. } => {
                let current = graph.edges(*relation);
                (current.len() != *saw).then_some(Movement::Edges {
                    relation: name(schema, *relation),
                    was: *saw,
                    now: current.len(),
                })
            }
            Observation::Holders {
                field, value, saw, ..
            } => {
                // A predicate read is an index answer, so it is re-asked of the index rather than of the
                // graph: that is the same lookup, against the state the log now holds.
                let Ok(holders) = now.indexes().holders(*field, value) else {
                    continue;
                };
                (holders.len() != *saw).then_some(Movement::Holders {
                    field: name(schema, *field),
                    value: value.clone(),
                    was: *saw,
                    now: holders.len(),
                })
            }
        };
        if let Some(movement) = disagree {
            reads.mark(&fact);
            moved.push(movement);
        }
    }
    moved
}

/// What the log said about one transaction's belief, and how much of the read set agrees with it.
///
/// Three answers and not two, because a caller must route them differently: [`Kind::is_caller_fault`] separates
/// the transaction that simply lost a race from a log that cannot be trusted, and the middle case is the only
/// one where retrying is the remedy.
#[derive(Clone, PartialEq, Debug)]
pub enum Verdict {
    /// The log still holds the version this transaction read from, and its newest frame names that version as
    /// the one it built on. The write set may be appended.
    Intact {
        /// The version the transaction believed, which the log agrees it holds.
        at: u64,
        /// Whether the answer needed the frames read rather than the file's length asked. `false` is the common
        /// case, and a report that counts probes wants to know how expensive this one was.
        replayed: bool,
    },
    /// A later transaction is on the log. `moved` is the part of the read set the newer state contradicts, and
    /// it is empty in two different cases that a report must not confuse: a transaction that read nothing, and
    /// one whose every fact survived. Neither is evidence that committing is safe — the version decided this.
    Superseded { head: Head, moved: Vec<Movement> },
    /// The log is shorter than this transaction's belief, or its frames deny the sequence their version numbers
    /// claim. Either way the file and this process disagree about what happened, and the transaction's records
    /// are not the thing at fault.
    Unsound { head: Head, kind: Kind },
}

impl Verdict {
    pub fn is_committable(&self) -> bool {
        matches!(self, Verdict::Intact { .. })
    }

    /// The head the probe found, or `None` when the log's length answered for it and no frame was read.
    pub fn head(&self) -> Option<Head> {
        match self {
            Verdict::Intact { .. } => None,
            Verdict::Superseded { head, .. } | Verdict::Unsound { head, .. } => Some(*head),
        }
    }

    /// The version the log acknowledges right now.
    pub fn at(&self) -> u64 {
        match self {
            Verdict::Intact { at, .. } => *at,
            Verdict::Superseded { head, .. } | Verdict::Unsound { head, .. } => head.version,
        }
    }

    /// Whether deciding this verdict had to replay the log.
    pub fn replayed(&self) -> bool {
        matches!(self, Verdict::Intact { replayed: true, .. })
    }

    /// The facts that moved, so a caller can print them without matching on the verdict.
    pub fn moved(&self) -> &[Movement] {
        match self {
            Verdict::Superseded { moved, .. } => moved,
            _ => &[],
        }
    }

    /// The refusal this verdict requires, or `None` when the transaction may commit. `records` is the size of
    /// the write set, which the verdict cannot know and a report must say.
    pub fn refusal(&self, believed: u64, records: usize) -> Option<Error> {
        match self {
            Verdict::Intact { .. } => None,
            Verdict::Superseded { head, .. } => {
                Some(Error::conflict(believed, head.version, records))
            }
            Verdict::Unsound { head, kind } => Some(match kind {
                Kind::LogShort => Error::short(believed, head.version),
                Kind::LogSpliced => {
                    if head.torn {
                        Error::torn(head.version, believed, records)
                    } else {
                        Error::contended(
                            head.version,
                            believed,
                            head.expects.unwrap_or(believed),
                            records,
                        )
                    }
                }
                // The other kinds are not a verdict about a log; they cannot come from a probe.
                _ => Error::conflict(believed, head.version, records),
            }),
        }
    }
}

/// Decide what the log permits, and — when the answer is no — use the read set to say what went stale.
///
/// `now` is the state as the log holds it, which the caller can only supply by reading the directory again; it
/// is `None` when that read failed or was not attempted. A refusal never depends on it, because the version
/// decides and the read set only explains: a transaction that cannot be told which of its facts moved is still
/// refused, and still correctly so.
pub fn decide(
    believed: u64,
    standing: Standing,
    reads: &mut ReadSet,
    now: Option<&Store>,
    schema: Option<&Schema>,
) -> Verdict {
    let head = match standing {
        Standing::Unmoved => {
            return Verdict::Intact {
                at: believed,
                replayed: false,
            };
        }
        Standing::Moved(head) => head,
    };
    match head.classify(believed) {
        None => Verdict::Intact {
            at: head.version,
            replayed: true,
        },
        Some(Kind::VersionConflict) => Verdict::Superseded {
            head,
            moved: now.map_or_else(Vec::new, |witness| compare(reads, witness, schema)),
        },
        Some(kind) => Verdict::Unsound { head, kind },
    }
}

/// A declaration path for a report, or the identity when no definition was loaded to ask.
fn name(schema: Option<&Schema>, id: SymbolId) -> Box<str> {
    let Some(schema) = schema else {
        return Box::<str>::from(id.short().as_str());
    };
    // Cells are named by path, since two units may declare the same property. A unit or relation is named by
    // its declaration instead, which is the difference between "wishlist was read holding 1 edge" and a hex
    // identity — and a person retrying a lost transaction has to be able to read the sentence.
    if let Some(declared) = schema.field(id) {
        return declared.path.clone();
    }
    schema
        .concept(id)
        .map_or_else(|| Box::<str>::from(id.short().as_str()), Box::<str>::from)
}

/// What a store's log acknowledges, without repairing its tail.
///
/// `believed_bytes` is what [`Store::journal_bytes`] reported when the transaction opened — the length of the
/// file this handle's own commits produced. Since a journal is only ever written by `append`, a file still that
/// long is a file nobody else touched, and the answer costs one metadata call rather than a replay.
///
/// Read-only on purpose. [`Journal::attach`](crate::memory::Journal::attach) truncates a torn tail, which is
/// the right thing for an open and the wrong thing for a probe: a transaction that was merely checking whether
/// it may commit must not be able to destroy bytes it has not been given permission to touch. A tail this probe
/// finds unfinished is therefore reported ([`Head::torn`]) rather than repaired, and the transaction using the
/// answer is refused — appending after bytes the next recovery will drop would lose a commit that was earned.
///
/// [`Store::journal_bytes`]: crate::memory::Store::journal_bytes
pub fn probe(
    dir: &std::path::Path,
    header: &StoreHeader,
    believed_bytes: u64,
) -> Result<Standing, crate::memory::Error> {
    let path = Store::journal_path(dir);
    let standing = fs::metadata(&path)
        .map(|meta| meta.len())
        .map_err(|error| {
            crate::memory::Error::io(
                crate::memory::Kind::Unreadable,
                crate::diagnostic::Loc::Whole,
                "journal",
                &path,
                &error,
            )
        })?;
    if standing == believed_bytes {
        return Ok(Standing::Unmoved);
    }
    let replay = Journal::read(&path, header)?;
    let last = replay.frames.last();
    Ok(Standing::Moved(Head {
        version: replay.version,
        expects: last.map(|frame| frame.expects),
        commits: replay.commits(),
        torn: replay.torn.is_some(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::Record;
    use crate::memory::Scope;
    use crate::value::Value;

    fn sym(text: &str) -> SymbolId {
        crate::identity::fingerprint(text)
    }

    #[test]
    fn a_head_equal_to_the_believed_version_is_a_clean_commit() {
        let head = head(7, Some(6));
        assert_eq!(head.classify(7), None);
    }

    #[test]
    fn a_head_ahead_is_a_race_and_a_head_behind_is_a_restored_log() {
        // The two are opposite accidents and must not share a code: one clears by running again, the other
        // means somebody put different bytes in this directory.
        assert_eq!(head(9, Some(8)).classify(7), Some(Kind::VersionConflict));
        assert!(Kind::VersionConflict.is_caller_fault());
        assert_eq!(head(5, Some(4)).classify(7), Some(Kind::LogShort));
        assert!(!Kind::LogShort.is_caller_fault());
    }

    #[test]
    fn a_head_that_agrees_on_the_number_but_not_on_the_belief_is_a_spliced_log() {
        // The version is right and the newest frame still says it built on 5, which a log holding 7 cannot have
        // had happen twice. The version alone cannot see that; the expectation written by the winner can.
        let head = head(7, Some(5));
        assert_eq!(head.classify(7), Some(Kind::LogSpliced));
        assert!(!Kind::LogSpliced.is_caller_fault());
    }

    #[test]
    fn a_log_missing_a_frame_denies_its_own_sequence() {
        // Version 3 with two frames on it means a frame went out of the middle, so the state the log describes
        // was never produced by the transactions it holds. The version number alone looks healthy here, which is
        // why a probe counts frames as well as reading the last one.
        let hole = Head {
            commits: 2,
            ..head(3, Some(2))
        };
        assert_eq!(hole.classify(3), Some(Kind::LogSpliced));
    }

    #[test]
    fn a_second_writers_unfinished_tail_is_refused_rather_than_written_past() {
        // The version the tail follows is still acknowledged, so a version check would pass. Appending after
        // bytes the next open truncates would lose this commit while reporting it durable.
        let torn = Head {
            torn: true,
            ..head(7, Some(6))
        };
        assert_eq!(torn.classify(7), Some(Kind::LogSpliced));
        assert!(
            !head(7, Some(6)).torn,
            "and a log that ended on a whole frame is not refused for it"
        );
    }

    fn head(version: u64, expects: Option<u64>) -> Head {
        Head {
            version,
            expects,
            // A healthy log of one writer has one frame per version it produced.
            commits: version as usize,
            torn: false,
        }
    }

    #[test]
    fn a_log_that_committed_nothing_believes_version_zero() {
        let head = head(0, None);
        assert_eq!(head.classify(0), None);
        assert_eq!(head.classify(3), Some(Kind::LogShort));
    }

    #[test]
    fn every_consecutive_transaction_believed_the_version_before_it() {
        let frames = vec![frame(1, 0, 2), frame(2, 1, 1), frame(3, 2, 4)];
        let promises = history(&frames).expect("one writer, in order");
        assert_eq!(
            promises,
            vec![
                Promise {
                    version: 1,
                    expects: 0
                },
                Promise {
                    version: 2,
                    expects: 1
                },
                Promise {
                    version: 3,
                    expects: 2
                },
            ]
        );
    }

    #[test]
    fn two_transactions_that_believed_the_same_version_are_refused_as_one_log() {
        let frames = vec![frame(1, 0, 1), frame(2, 0, 1)];
        let error =
            history(&frames).expect_err("the second writer believed version 0 was current twice");
        assert_eq!(error.kind, Kind::LogSpliced);
        assert_eq!(error.kind.code(), "UAR051");
        let rendered = error.to_string();
        assert!(rendered.contains("version 2"), "{rendered}");
        assert!(rendered.contains("read from 0"), "{rendered}");
    }

    #[test]
    fn a_gap_in_the_sequence_is_the_same_accident_seen_from_the_other_side() {
        // Version 4 following version 2 means a frame went missing, so whatever 4 believed was not the state.
        let frames = vec![frame(2, 1, 1), frame(4, 3, 1)];
        let error = history(&frames).expect_err("a log cannot skip a version it produced");
        assert_eq!(error.kind, Kind::LogSpliced);
    }

    fn frame(version: u64, expects: u64, records: usize) -> Frame {
        Frame {
            version,
            expects,
            records: (0..records)
                .map(|nth| {
                    Record::set(
                        Scope::Instance {
                            obj: ObjId::new(sym("shop.unit.product"), nth as u64 + 1),
                            field: sym("shop.prop.product.stock"),
                        },
                        Value::Int(nth as i64 + 1),
                    )
                })
                .collect(),
        }
    }

    #[test]
    fn a_log_that_never_moved_is_answered_by_its_length() {
        let (dir, store) = store("still");
        let believed = store.journal_bytes();
        assert_eq!(
            probe(&dir, store.header(), believed).expect("a log this handle wrote is readable"),
            Standing::Unmoved,
            "nobody appended, so the head this handle already holds stands"
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_log_that_grew_is_read_and_the_reader_that_did_not_write_is_the_one_refused() {
        let (dir, store) = store("grew");
        let mut rival = Store::open(&dir, store.header()).expect("the same directory");
        rival.create(sym("shop.unit.product"));
        rival.commit().expect("a second transaction on the log");
        let Standing::Moved(head) = probe(&dir, store.header(), store.journal_bytes())
            .expect("the file is whole, just longer")
        else {
            panic!("the log outgrew what this handle left there, so a head had to be read");
        };
        assert_eq!(head.version, 2);
        assert_eq!(head.expects, Some(1), "the winner stated what it read from");
        assert_eq!(
            head.commits, 2,
            "one frame per version, which is a healthy sequence"
        );
        assert!(!head.torn);
        assert_eq!(head.classify(1), Some(Kind::VersionConflict));
        assert_eq!(
            head.classify(2),
            None,
            "and a transaction that read 2 may build on it"
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_truncated_tail_is_a_moved_log_that_no_longer_believes_the_same_version() {
        // Somebody else's crash leaves bytes that were never acknowledged. The version they follow still stands,
        // so the length alone would let this commit through — and the frame it appends would be lost.
        let (dir, store) = store("torn");
        let path = Store::journal_path(&dir);
        let bytes = fs::read(&path).expect("the log the store wrote");
        fs::write(&path, &bytes[..bytes.len() - 3]).expect("a frame that stops mid-body");
        let Standing::Moved(head) = probe(&dir, store.header(), store.journal_bytes() + 999)
            .expect("an unfinished tail is still a log that can be asked")
        else {
            panic!("the file is shorter than the length believed, so the frames were read");
        };
        assert!(head.torn, "and the probe says so rather than repairing it");
        assert_eq!(head.classify(head.version), Some(Kind::LogSpliced));
        // The repair belongs to the open, which is allowed to truncate; a probe must not have touched anything.
        assert_eq!(
            fs::metadata(&path).expect("still there").len(),
            bytes.len() as u64 - 3
        );
        fs::remove_dir_all(&dir).ok();
    }

    /// A store directory holding exactly one committed transaction.
    fn store(tag: &str) -> (std::path::PathBuf, Store) {
        static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let nth = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("uar-isolation-{}-{tag}-{nth}", std::process::id()));
        fs::create_dir_all(&dir).expect("a directory to write a store into");
        let header = StoreHeader::of(
            sym("shop.app"),
            crate::identity::AppVersion::parse("1.0.0").expect("a strict version"),
        );
        let mut store = Store::create(&dir, &header).expect("an empty store");
        store.create(sym("shop.unit.product"));
        store.commit().expect("one transaction");
        (dir, store)
    }

    #[test]
    fn a_movement_names_the_declaration_and_both_answers() {
        let sku = sym("shop.unit.product");
        let movement = Movement::Cell {
            field: Box::from("shop.prop.product.stock"),
            focus: crate::execution::Focus::Instance(ObjId::new(sku, 4)),
            was: Some(Value::Int(3)),
            now: Some(Value::Int(5)),
        };
        let rendered = movement.to_string();
        assert!(rendered.contains("shop.prop.product.stock"), "{rendered}");
        assert!(rendered.contains("3"), "{rendered}");
        assert!(rendered.contains("5"), "{rendered}");

        let set = Movement::Membership {
            unit: Box::from("shop.unit.product"),
            was: 4,
            now: 6,
        };
        let rendered = set.to_string();
        assert!(rendered.contains("4 instances"), "{rendered}");
        assert!(rendered.contains("6"), "{rendered}");

        let predicate = Movement::Holders {
            field: Box::from("shop.prop.product.sku"),
            value: Value::text("SKU-1"),
            was: 0,
            now: 1,
        };
        let rendered = predicate.to_string();
        assert!(
            rendered.contains("held by 0 instance") && rendered.contains("held by 1"),
            "{rendered}"
        );
        assert!(rendered.contains("SKU-1"), "{rendered}");

        // Absence and unanswerability are different sentences, because they are different facts.
        let refused = Movement::Cell {
            field: Box::from("shop.prop.product.stock"),
            focus: crate::execution::Focus::Whole,
            was: None,
            now: Some(Value::Missing),
        };
        let rendered = refused.to_string();
        assert!(rendered.contains("refused"), "{rendered}");
        assert!(rendered.contains("absent"), "{rendered}");
    }
}
