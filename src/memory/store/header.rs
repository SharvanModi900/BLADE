//! The persisted header and the layout-version facts a directory is checked against before its bytes are read.
//!
//! See the [`store`](super) module doc for why the ordering — refuse before interpreting — is the whole reason
//! this structure exists.

use crate::identity::{AppVersion, IDENTITY_SCHEME, SymbolId};
use crate::memory::codec::{Reader, Writer};
use crate::memory::error::{Error, Kind};

/// The on-disk layout this build writes. One number for the journal, the snapshot and the record grammar
/// together, because they are one design and a store must not be a mixture of two.
///
/// `2` because a commit frame now carries the version its writer believed ([`Frame::expects`](crate::memory::Frame::expects))
/// alongside the version it produced. That is an eight-byte-wider header in the middle of an existing frame,
/// which is not a change a version-1 reader can shrug off: it would read the expectation as a record count and
/// report damage as a graph. A store written under the older layout is therefore refused as unsupported rather
/// than half-read, and `tests/memory.rs` fires the refusal with a format number this build does not know.
///
/// `3` because the record grammar gained its seventh shape ([`Record::Executed`](crate::memory::Record::Executed)) and the header gained
/// [`StoreHeader::definition`]. Either change alone would force the bump, and each breaks the other way round in a
/// different manner: a version-2 reader meets tag `7` where a tag must be one of six and reports an intact frame
/// as damage, while a version-2 reader meets a header eight bytes longer than the one it expects and reports a
/// healthy directory as corrupt. Neither is a half-reading worth having, since the fact a key record carries —
/// *this request was already answered* — is precisely the fact a stale reader must not guess at. Stores written
/// under layout `2` are therefore refused as unsupported, exactly as layout `1`'s were; nothing here reinterprets
/// an older file, and `src/lifecycle/` is the layer that will own what happens to a directory a new build cannot
/// open. How long a key record is kept for is a separate question, and is asked in milestone 8F.
///
/// `4` because the record grammar gained its eighth shape ([`Record::Upgraded`](crate::memory::Record::Upgraded)): the fact that a store's schema
/// version moved. A version-3 reader meets tag `8` where a tag must be one of seven and reports an intact frame as
/// damage, and that is the right refusal here rather than merely a conservative one. The version a store is at is
/// now folded from its records, so a reader that could not see the step would compute the *created* version and
/// open a migrated store as though it had never moved — writing cells back under names the migration retired. A
/// store written under layout `3` is therefore refused as unsupported, exactly as `2`'s and `1`'s were.
pub const STORE_FORMAT: u32 = 4;

/// The first layout whose header carries [`StoreHeader::definition`], which is what
/// [`decode`](StoreHeader::decode) needs to tell an old file from a damaged one.
pub const FINGERPRINT_FORMAT: u32 = 3;

/// What a persisted state claims about where it came from.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct StoreHeader {
    /// The layout version. A store this build creates carries [`STORE_FORMAT`].
    pub format: u32,
    /// The application's identity: the fingerprint of its declaration path, not its display name.
    pub app: SymbolId,
    /// The schema version the state was **created** against. A store that has been migrated is at a later one,
    /// which its records say and this field does not: combine them with [`as_of`](StoreHeader::as_of).
    pub version: AppVersion,
    /// The fingerprinting scheme the identities inside were minted with.
    pub identity_scheme: u32,
    /// What the compiled definition looked like when the store was last written by someone who claimed it:
    /// a fingerprint over the whole [`dump`](crate::definition::ir::ApplicationIr::dump), bodies
    /// included. Zero means *nothing claimed*, which is what a store from before
    /// [`FINGERPRINT_FORMAT`] decodes to and what [`StoreHeader::of`] starts with — the caller that knows the
    /// definition fills it in, so a test or an embedding that does not care about it is never warned at.
    /// Compared as a warning and never as a refusal, for the reason the module doc states.
    pub definition: u64,
}

impl StoreHeader {
    /// The header for a store created now, by this build, for `app` at schema `version`.
    ///
    /// The definition fingerprint starts at zero because this function cannot know it: an identity over compiled
    /// behaviour is computed from an IR, and the IR belongs to a layer above the store. A caller that has one
    /// sets the field, which is what keeps `memory → definition` from becoming a dependency this module may not
    /// have.
    pub fn of(app: SymbolId, version: AppVersion) -> Self {
        StoreHeader {
            format: STORE_FORMAT,
            app,
            version,
            identity_scheme: IDENTITY_SCHEME,
            definition: 0,
        }
    }

    /// Canonical bytes. Fixed-width fields, little-endian, no trailing padding — two processes that agree
    /// about the application agree about these bytes, which is what lets a digest mean anything.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Writer::new();
        out.u32(self.format);
        out.symbol(self.app);
        out.u32(self.version.major);
        out.u32(self.version.minor);
        out.u32(self.version.patch);
        out.u32(self.identity_scheme);
        out.u64(self.definition);
        out.take()
    }

    /// Decode a header, refusing anything that is not exactly one. A header with trailing bytes is damage,
    /// and reading it anyway would mean guessing which of two writers the rest of the file came from.
    ///
    /// One field is allowed to be absent rather than every field: `definition` is read only when the file
    /// claims a layout that had one. The length is what the rest of this function would otherwise be checking
    /// for, and a store from before [`FINGERPRINT_FORMAT`] is short by exactly that field — reporting it as
    /// unreadable would send a person to a recovery tool for a file that is fine, and would preempt the
    /// unsupported-format refusal that [`check`](StoreHeader::check) is equipped to give.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut src = Reader::new(bytes);
        let format = src.u32()?;
        let header = StoreHeader {
            format,
            app: src.symbol()?,
            version: AppVersion {
                major: src.u32()?,
                minor: src.u32()?,
                patch: src.u32()?,
            },
            identity_scheme: src.u32()?,
            definition: if format >= FINGERPRINT_FORMAT {
                src.u64()?
            } else {
                0
            },
        };
        if src.is_empty() { Some(header) } else { None }
    }

    /// This same claim, read at a version the state reached after it was written.
    ///
    /// Only `version` moves. The app, the scheme, the format and the definition fingerprint describe where the
    /// store came from, and a migration changes the belief about the version and nothing else. The receiver is
    /// untouched: this builds a comparison value and never a rewrite, which is the whole reason a step is a record
    /// rather than a header field.
    pub fn as_of(&self, version: AppVersion) -> StoreHeader {
        StoreHeader {
            version,
            ..self.clone()
        }
    }

    /// Whether the definition that wrote this header differs from the one asking about it.
    ///
    /// Two silences count as agreement. A store whose `definition` is zero was never told, and a caller whose
    /// expectation is zero is not claiming to know: warning on either would make the field a trap for anyone
    /// who has not opted into it. Only two different claims are a change.
    pub fn logic_changed(&self, expect: &StoreHeader) -> bool {
        self.definition != 0 && expect.definition != 0 && self.definition != expect.definition
    }

    /// Refuse this stored header unless it describes what `expect` believes.
    ///
    /// The order of the checks is the order of cost: a format this build cannot read makes the remaining
    /// fields uninterpretable, an identity scheme makes every symbol wrong, and only then do the app and its
    /// version get to disagree. Reporting a version mismatch for a file that was written by a different
    /// fingerprinting scheme would send a person to a migration tool when the answer is a different store.
    ///
    /// `definition` is absent from this list on purpose. A moved definition leaves a store that is still exactly as
    /// replayable as it was, so it belongs on a report ([`logic_changed`](StoreHeader::logic_changed)) and not in a
    /// refusal that would make an edited operation body unopenable.
    ///
    /// A migrated store reaches this already carrying the version it is at: the caller compares against
    /// [`as_of`](StoreHeader::as_of), so an old definition is refused after a migration exactly as it was refused
    /// before one. Nothing here knows a migration happened, which is what lets the log carry it.
    pub fn check(&self, expect: &StoreHeader) -> Result<(), Error> {
        if self.format != expect.format {
            return Err(mismatch(
                Kind::FormatUnsupported,
                "format",
                self.format.to_string(),
                expect.format.to_string(),
            ));
        }
        if self.identity_scheme != expect.identity_scheme {
            return Err(mismatch(
                Kind::SchemeMismatch,
                "identity scheme",
                self.identity_scheme.to_string(),
                expect.identity_scheme.to_string(),
            ));
        }
        if self.app != expect.app {
            return Err(mismatch(
                Kind::AppMismatch,
                "application",
                format!("{:x}", self.app),
                format!("{:x}", expect.app),
            ));
        }
        if self.version != expect.version {
            return Err(mismatch(
                Kind::VersionMismatch,
                "schema version",
                self.version.to_string(),
                expect.version.to_string(),
            ));
        }
        Ok(())
    }
}

fn mismatch(kind: Kind, field: &str, found: String, wanted: String) -> Error {
    Error::new(
        kind,
        crate::diagnostic::Loc::field(["store", "header", field]),
        "store",
        format!("the state says {field} {found}; this application is {wanted}"),
    )
}

/// The file a store's journal lives under, inside the store's directory.
pub const JOURNAL_FILE: &str = "state.uamj";

/// How many checkpoints a caller should keep when it has no opinion. Never one: with a single checkpoint there
/// is nothing to fall back to if the newest turns out to be the damaged one, and falling back is the only
/// reason a checkpoint is allowed to be disposable. [`Snapshot::prune`](crate::memory::Snapshot::prune) floors
/// whatever it is asked for at this number so a caller cannot get it wrong by accident.
pub const KEEP_CHECKPOINTS: usize = 2;
