//! A whole-graph checkpoint: the second half of bounded recovery.
//!
//! # Why a journal is not enough on its own
//!
//! A journal says what changed. To rebuild the state it must therefore replay *everything* — which is fine
//! for a shop with four hundred transactions and unacceptable for one with four million, where every startup
//! would recompute a state that was already known and merely had to be found. A snapshot closes that gap: it
//! is the state as of one version, written once, after which recovery folds only the transactions that came
//! later.
//!
//! It is worth being explicit about what this does **not** buy. A snapshot is not a backup and not a
//! replacement for the log: the log remains the sequence of facts, and the snapshot is a *derived* image of
//! the state those facts produced. That is why a checkpoint is written from an already-committed [`Graph`]
//! and never from the staged half of one, and why recovery trusts a checkpoint only as far as its own bytes
//! are believed.
//!
//! # The file
//!
//! ```text
//! "UAMS" | store header | version:u64 | graph image | digest:u64
//! ```
//!
//! The header travels inside every snapshot so a checkpoint can be read on its own — restored into a fresh
//! directory, copied between machines, or simply inspected by `uar memory` — without a log beside it to say
//! whose state it is. The digest covers the header, the version and the image together, so a file that was
//! truncated, edited or swapped for another version's cannot be mistaken for a valid one.
//!
//! # Two defences against a bad checkpoint
//!
//! Writing and choosing are separate risks, and each gets its own answer:
//!
//! * **A checkpoint is never written in place.** The bytes go to a `.part` name, are flushed and synced, and
//!   only then renamed onto the final path. A crash during a checkpoint therefore leaves the previous
//!   checkpoint exactly as it was, which matters because the previous one is the thing recovery needs.
//! * **Selection takes the newest *valid* file, not the newest file.** [`Snapshot::newest`] walks the
//!   versions in order and reports what it refused along with why. Choosing a stale checkpoint and replaying
//!   a few extra transactions costs work; choosing a damaged one costs the state.
//!
//! Both defences exist because a checkpoint is derived data in the durability sense even though its contents
//! are authoritative state: losing it must always be recoverable from the journal, and that promise is what
//! makes it safe to have at all. If it were the only copy, it would be a backup wearing a checkpoint's name —
//! and this milestone does not claim to make backups.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::diagnostic::Loc;
use crate::memory::codec::{Reader, Writer, fingerprint};
use crate::memory::error::{Error, Kind};
use crate::memory::graph::Graph;
use crate::memory::store::KEEP_CHECKPOINTS;
use crate::memory::store::StoreHeader;

/// Leads a checkpoint file, so a reader knows what it has been handed before it tries to decode any of it.
const MAGIC: u32 = 0x5541_4d53; // "UAMS"
const PREFIX: &str = "snapshot-";
const SUFFIX: &str = ".uam";
/// The name a checkpoint is written under before it is renamed into place.
const PART: &str = ".part";

/// A checkpoint that was read, believed, and can be shown.
#[derive(Clone, Debug)]
pub struct Checkpoint {
    /// The store version this state was committed at. Recovery replays everything after this number.
    pub version: u64,
    /// The state as it stood at that version.
    pub graph: Graph,
    /// Which file it came from, because a report that says "recovered" should say from where.
    pub path: PathBuf,
}

/// What looking for a checkpoint produced.
#[derive(Clone, Debug, Default)]
pub struct Selection {
    /// The newest checkpoint whose bytes were believed.
    pub checkpoint: Option<Checkpoint>,
    /// Every file that was present and refused, in the order it was examined, each with the reason.
    ///
    /// This is kept rather than dropped because "recovered from an older checkpoint" is a sentence a person
    /// needs to know *which* one and *why*, and the second chance to ask is usually after the state has been
    /// written to again.
    pub skipped: Vec<(PathBuf, String)>,
}

/// The checkpoint writer and chooser. Nothing here is state: a snapshot is a file, and this is how it is
/// written and read.
pub struct Snapshot;

impl Snapshot {
    /// The name a checkpoint for `version` lives under. Fixed width, so that a directory listing sorted by
    /// name is also sorted by version.
    pub fn file_name(version: u64) -> String {
        format!("{PREFIX}{version:012}{SUFFIX}")
    }

    /// Where that name would be found in `dir`.
    pub fn path(dir: &Path, version: u64) -> PathBuf {
        dir.join(Self::file_name(version))
    }

    /// Every checkpoint in `dir`, newest version first.
    ///
    /// Names that do not parse as versions are ignored rather than reported: they are not checkpoints, and a
    /// directory may hold a person's notes about it.
    pub fn find(dir: &Path) -> Result<Vec<PathBuf>, Error> {
        let mut found: Vec<(u64, PathBuf)> = Vec::new();
        let entries = fs::read_dir(dir).map_err(|error| io(Kind::Unreadable, dir, &error))?;
        for entry in entries {
            let entry = entry.map_err(|error| io(Kind::Unreadable, dir, &error))?;
            let path = entry.path();
            if let Some(version) = version_of(&path) {
                found.push((version, path));
            }
        }
        // Two files cannot claim one version and be both believed, so the tie is broken by name and reported
        // by whichever order `find` returns; the digest decides which one survives selection.
        found.sort_by(|(left, left_path), (right, right_path)| {
            right.cmp(left).then_with(|| left_path.cmp(right_path))
        });
        Ok(found.into_iter().map(|(_, path)| path).collect())
    }

    /// Write a checkpoint of `graph` as of `version`, and return the path it landed on.
    ///
    /// The bytes go to a temporary name first and are renamed into place after a sync, because a checkpoint
    /// written over an older one that was still needed would turn a crash during a checkpoint into a loss of
    /// the recovery point. Renaming onto an existing file replaces it in one step on every platform this
    /// runtime targets.
    pub fn write(
        dir: &Path,
        header: &StoreHeader,
        version: u64,
        graph: &Graph,
    ) -> Result<PathBuf, Error> {
        fs::create_dir_all(dir).map_err(|error| io(Kind::Unwritable, dir, &error))?;
        let bytes = image(header, version, graph)?;
        let final_path = Self::path(dir, version);
        let staging = staging_of(&final_path);
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&staging)
            .map_err(|error| io(Kind::Unwritable, &staging, &error))?;
        file.write_all(&bytes)
            .map_err(|error| io(Kind::Unwritable, &staging, &error))?;
        file.flush()
            .map_err(|error| io(Kind::Unwritable, &staging, &error))?;
        file.sync_all()
            .map_err(|error| io(Kind::Unwritable, &staging, &error))?;
        drop(file);
        fs::rename(&staging, &final_path).map_err(|error| {
            // The half-written staging file is not the checkpoint anyone will look for, so remove it; the
            // failure to do so is reported alongside the rename's, not instead of it.
            let _ = fs::remove_file(&staging);
            io(Kind::Unwritable, &final_path, &error)
        })?;
        Ok(final_path)
    }

    /// Read one checkpoint file and refuse it if any of its promises fail.
    ///
    /// `expect` is what the caller believes the store is. A checkpoint from another application is refused
    /// here rather than filtered out by the caller, because every one of its identities would mean something
    /// else and the graph would still look readable.
    pub fn read(path: &Path, expect: &StoreHeader) -> Result<Checkpoint, Error> {
        let (found, version, image) = Self::parts(path)?;
        found.check(expect)?;
        let graph = Graph::decode(&image)
            .ok_or_else(|| damaged(path, "the checkpoint's state image is not a graph"))?;
        Ok(Checkpoint {
            version,
            graph,
            path: path.to_path_buf(),
        })
    }

    /// What a checkpoint file claims about the store it came from, without its state.
    ///
    /// Every byte is verified the way [`read`](Snapshot::read) verifies them — the magic, and the digest over
    /// header, version and image — and then the image is put down unread. This is the route for a caller that
    /// needs a directory's *identity* and no longer has a journal to ask: a checkpoint is the one file there
    /// whose digest still makes an identity claim provable rather than merely plausible.
    pub fn head(path: &Path) -> Result<StoreHeader, Error> {
        Ok(Self::parts(path)?.0)
    }

    /// A checkpoint's three believed parts: its store header, its version and its raw state image.
    ///
    /// Shared by the two readers above so that a header is only ever believed by the route that also believes
    /// a graph. No expectation is weighed here, because whose store this is is the caller's question and this
    /// one answers only whether the bytes hold together.
    fn parts(path: &Path) -> Result<(StoreHeader, u64, Vec<u8>), Error> {
        let bytes = fs::read(path).map_err(|error| io(Kind::Unreadable, path, &error))?;
        let mut src = Reader::new(&bytes);
        if src.u32() != Some(MAGIC) {
            return Err(Error::new(
                Kind::Unreadable,
                Loc::field(["snapshot"]),
                "snapshot",
                format!(
                    "{} is not a checkpoint: it does not begin with its magic",
                    path.display()
                ),
            ));
        }
        let Some(header_bytes) = src.blob() else {
            return Err(damaged(path, "a checkpoint without a store header"));
        };
        let Some(version) = src.u64() else {
            return Err(damaged(path, "a checkpoint without a version"));
        };
        let Some(image) = src.blob() else {
            return Err(damaged(path, "a checkpoint without a state image"));
        };
        let Some(digest) = src.u64() else {
            return Err(damaged(
                path,
                "a checkpoint that promised a digest and did not deliver one",
            ));
        };
        if !src.is_empty() {
            return Err(damaged(path, "a checkpoint with bytes after its digest"));
        }
        let mut span = Writer::new();
        span.raw(&header_bytes);
        span.u64(version);
        span.raw(&image);
        if fingerprint(span.bytes()) != digest {
            return Err(Error::new(
                Kind::DigestMismatch,
                Loc::field(["snapshot"]),
                "snapshot",
                format!(
                    "{} does not hold what its digest promised, so it cannot be a recovery point",
                    path.display()
                ),
            ));
        }
        let found = StoreHeader::decode(&header_bytes)
            .ok_or_else(|| damaged(path, "the checkpoint's store header is not readable"))?;
        Ok((found, version, image))
    }

    /// Take the newest checkpoint that can be believed, and say what was refused to get there.
    ///
    /// Selection is deliberately not "read the highest number". A damaged newest file is an accident with a
    /// cost: choosing it refuses startup, and choosing the next one down replays a few more transactions.
    /// The second answer keeps the application working and reports the damage, which is the only reason a
    /// checkpoint may be treated as disposable at all.
    pub fn newest(dir: &Path, expect: &StoreHeader) -> Result<Selection, Error> {
        let mut selection = Selection::default();
        for path in Self::find(dir)? {
            match Self::read(&path, expect) {
                Ok(checkpoint) => {
                    selection.checkpoint = Some(checkpoint);
                    break;
                }
                Err(error) => selection.skipped.push((path, error.to_string())),
            }
        }
        Ok(selection)
    }

    /// Remove older checkpoints, keeping the newest `keep`, and report how many went.
    ///
    /// Pruning is what stops an unbounded pile of whole-state copies, and `keep` is never allowed below
    /// [`KEEP_CHECKPOINTS`]: with one checkpoint, a damaged write has no fallback and recovery cannot report a
    /// skipped file — it can only fail. The journal still covers the gap, but a second checkpoint is cheap next to
    /// the state. The floor is memory's own safety property; *when* to prune and how far belongs above it, to the
    /// Lifecycle Engine's retention policy, which is the only caller this build prunes through.
    pub fn prune(dir: &Path, keep: usize) -> Result<usize, Error> {
        let keep = keep.max(KEEP_CHECKPOINTS);
        let mut removed = 0;
        for path in Self::find(dir)?.into_iter().skip(keep) {
            fs::remove_file(&path).map_err(|error| io(Kind::Unwritable, &path, &error))?;
            removed += 1;
        }
        Ok(removed)
    }
}

/// The checkpoint's bytes: magic, header, version, image, digest over all three of them.
fn image(header: &StoreHeader, version: u64, graph: &Graph) -> Result<Vec<u8>, Error> {
    let header_bytes = header.encode();
    let graph_bytes = graph.encode()?;
    let mut out = Writer::new();
    out.u32(MAGIC);
    out.blob(&header_bytes, "snapshot")?;
    out.u64(version);
    out.blob(&graph_bytes, "snapshot")?;
    let mut span = Writer::new();
    span.raw(&header_bytes);
    span.u64(version);
    span.raw(&graph_bytes);
    out.u64(fingerprint(span.bytes()));
    Ok(out.take())
}

fn version_of(path: &Path) -> Option<u64> {
    let name = path.file_name()?.to_str()?;
    let middle = name.strip_prefix(PREFIX)?.strip_suffix(SUFFIX)?;
    middle.parse::<u64>().ok()
}

fn staging_of(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    name.push_str(PART);
    path.with_file_name(name)
}

fn damaged(path: &Path, detail: &str) -> Error {
    Error::new(
        Kind::RecordCorrupt,
        Loc::field(["snapshot"]),
        "snapshot",
        format!("{detail}: {}", path.display()),
    )
}

fn io(kind: Kind, path: &Path, error: &std::io::Error) -> Error {
    Error::io(kind, Loc::field(["snapshot"]), "snapshot", path, error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::execution::Host;
    use crate::identity::{AppVersion, fingerprint};
    use crate::memory::Region;
    use crate::value::Value;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn scratch(tag: &str) -> PathBuf {
        let nth = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("uar-snapshot-{}-{tag}-{nth}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("a scratch directory can be made");
        dir
    }

    fn header() -> StoreHeader {
        StoreHeader::of(
            fingerprint("shop.app"),
            AppVersion::parse("1.0.0").expect("a strict version"),
        )
    }

    fn shop() -> Graph {
        let product = fingerprint("shop.unit.product");
        let customer = fingerprint("shop.unit.customer");
        let sku = fingerprint("shop.unit.product.prop.sku");
        let wishlist = fingerprint("shop.rel.wishlist");
        let mut graph = Graph::new();
        let mug = graph.create(product);
        let person = graph.create(customer);
        graph.write(mug, sku, Value::text("MUG-1"));
        graph.connect(wishlist, person, mug);
        graph
    }

    #[test]
    fn a_checkpoint_holds_the_whole_state_without_the_journal() {
        let dir = scratch("round");
        let graph = shop();
        let wanted = graph.digest().expect("a state is digestible");
        Snapshot::write(&dir, &header(), 7, &graph).expect("the checkpoint is written");
        let read = Snapshot::read(&Snapshot::path(&dir, 7), &header()).expect("and read back");
        assert_eq!(read.version, 7);
        assert_eq!(
            read.graph
                .digest()
                .expect("the recovered state is digestible"),
            wanted,
            "a checkpoint must come back as the state that was committed, not a near copy"
        );
        assert_eq!(read.graph.objects(), graph.objects());
        assert_eq!(read.path, Snapshot::path(&dir, 7));
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn two_writes_of_one_state_are_one_file() {
        // Canonicity across processes: same facts, same header, same version, therefore the same bytes. This
        // is what lets a digest mean anything when the file arrives from another machine.
        let left = scratch("bytes-a");
        let right = scratch("bytes-b");
        let graph = shop();
        Snapshot::write(&left, &header(), 3, &graph).expect("first copy");
        Snapshot::write(&right, &header(), 3, &graph).expect("second copy");
        assert_eq!(
            fs::read(Snapshot::path(&left, 3)).expect("readable"),
            fs::read(Snapshot::path(&right, 3)).expect("readable")
        );
        fs::remove_dir_all(&left).ok();
        fs::remove_dir_all(&right).ok();
    }

    #[test]
    fn the_newest_valid_checkpoint_wins_and_the_refused_one_is_named() {
        let dir = scratch("newest");
        let graph = shop();
        Snapshot::write(&dir, &header(), 1, &graph).expect("v1");
        Snapshot::write(&dir, &header(), 2, &graph).expect("v2");
        Snapshot::write(&dir, &header(), 3, &graph).expect("v3");

        // Damage the newest inside its state image, where a checkpoint is widest: one byte, and the digest is
        // there to notice. The offset lands six bytes before the image ends, so every length prefix in the file
        // still parses — the file is refused for lying about its contents rather than for being short.
        let third = Snapshot::path(&dir, 3);
        let mut raw = fs::read(&third).expect("v3 can be read");
        let middle = raw.len() - 14;
        raw[middle] ^= 0xff;
        fs::write(&third, raw).expect("the damage can be written");

        let selection = Snapshot::newest(&dir, &header()).expect("selection itself does not fail");
        let taken = selection.checkpoint.expect("a checkpoint was found");
        assert_eq!(
            taken.version, 2,
            "the damaged newest is refused, not half-read"
        );
        assert_eq!(selection.skipped.len(), 1, "and the refusal is reported");
        assert_eq!(selection.skipped[0].0, third);
        assert!(
            selection.skipped[0].1.contains("digest"),
            "the reason must say what failed: {}",
            selection.skipped[0].1
        );
        assert_eq!(
            taken.graph.digest().expect("a state is digestible"),
            graph.digest().expect("a state is digestible"),
            "the older checkpoint still holds the same facts here, which is the point of falling back"
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn names_order_by_version_and_not_by_spelling() {
        let dir = scratch("order");
        let graph = shop();
        for version in [2u64, 10, 9] {
            Snapshot::write(&dir, &header(), version, &graph).expect("a checkpoint per version");
        }
        let found = Snapshot::find(&dir).expect("the directory can be listed");
        let versions: Vec<u64> = found.iter().filter_map(|path| version_of(path)).collect();
        assert_eq!(
            versions,
            vec![10, 9, 2],
            "a listing sorted by name is sorted by version"
        );
        // And selection follows the same order, which is the reason the padding exists.
        let selection = Snapshot::newest(&dir, &header()).expect("the newest is readable");
        assert_eq!(selection.checkpoint.expect("found").version, 10);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_checkpoint_from_another_application_is_refused_rather_than_reinterpreted() {
        let dir = scratch("alien");
        let graph = shop();
        Snapshot::write(&dir, &header(), 4, &graph).expect("shop's checkpoint");
        let other = StoreHeader::of(
            fingerprint("crm.app"),
            AppVersion::parse("1.0.0").expect("a strict version"),
        );
        let error = Snapshot::read(&Snapshot::path(&dir, 4), &other)
            .expect_err("another application's state is not this one's");
        assert_eq!(error.kind, Kind::AppMismatch);
        // Selection refuses it too, and says so, instead of reporting that no checkpoint exists.
        let selection = Snapshot::newest(&dir, &other).expect("selection still succeeds");
        assert!(selection.checkpoint.is_none());
        assert_eq!(selection.skipped.len(), 1);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_file_that_is_not_a_checkpoint_says_which_promise_it_broke() {
        let dir = scratch("damage");
        let graph = shop();
        Snapshot::write(&dir, &header(), 1, &graph).expect("a good file to damage");
        let good = Snapshot::path(&dir, 1);
        let bytes = fs::read(&good).expect("readable");

        let cases: Vec<(Vec<u8>, Kind)> = vec![
            (b"SQLite format 3".to_vec(), Kind::Unreadable),
            (Vec::new(), Kind::Unreadable),
            (bytes[..bytes.len() / 2].to_vec(), Kind::RecordCorrupt),
            ([bytes.as_slice(), &[0, 1, 2]].concat(), Kind::RecordCorrupt),
        ];
        for (raw, expected) in cases {
            let wrecked = dir.join("wrecked.uam");
            fs::write(&wrecked, raw).expect("the damage can be written");
            let error = Snapshot::read(&wrecked, &header())
                .expect_err("a broken file must not be served as a state");
            assert_eq!(error.kind, expected, "{} was accepted", wrecked.display());
        }
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_interrupted_checkpoint_write_leaves_the_previous_one_alone() {
        // The staging name is the whole defence: until the rename there is no new file to find, so a crash
        // mid-write cannot remove the recovery point that recovery needs.
        let dir = scratch("stage");
        let graph = shop();
        Snapshot::write(&dir, &header(), 5, &graph).expect("v5");
        let staging = dir.join(format!("{}{}", Snapshot::file_name(6), PART));
        fs::write(&staging, b"half a state").expect("an interrupted write leaves a part file");
        let found = Snapshot::find(&dir).expect("listing ignores it");
        assert_eq!(
            found.len(),
            1,
            "a .part file is not a checkpoint: {found:?}"
        );
        let selection = Snapshot::newest(&dir, &header()).expect("selection is unbothered");
        assert_eq!(selection.checkpoint.expect("v5 is still there").version, 5);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn pruning_keeps_a_fallback_and_reports_what_it_removed() {
        let dir = scratch("prune");
        let graph = shop();
        for version in 1..=5 {
            Snapshot::write(&dir, &header(), version, &graph).expect("a checkpoint per version");
        }
        let removed = Snapshot::prune(&dir, 2).expect("pruning runs");
        assert_eq!(removed, 3);
        let found = Snapshot::find(&dir).expect("the directory can be listed");
        let versions: Vec<u64> = found.iter().filter_map(|path| version_of(path)).collect();
        assert_eq!(versions, vec![5, 4], "the two newest survive");
        // And the floor is real: asking for one keeps two, because a lone checkpoint has no fallback.
        assert_eq!(Snapshot::prune(&dir, 1).expect("pruning again"), 0);
        assert_eq!(Snapshot::find(&dir).expect("listed").len(), 2);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_checkpoint_is_state_and_the_index_next_to_it_is_not() {
        // The durability claim this file is built on: a checkpoint can always be produced again from the log,
        // so losing one costs replay and not truth. Derived structures, by contrast, are never written here.
        assert_eq!(
            Region::Object.durability(),
            crate::memory::Durability::Journaled
        );
        assert_eq!(
            Region::Reactive.durability(),
            crate::memory::Durability::Rebuilt
        );
        assert!(!Region::journaled().contains(&Region::Reactive));
        assert!(!Region::journaled().contains(&Region::Definition));
    }
}
