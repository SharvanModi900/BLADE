//! Bringing a store up: the one place that decides what a directory is, relative to a definition.
//!
//! # Why a decision needs an owner
//!
//! Three commands meet a directory — `run` acts on one, `ui` paints one, `memory` describes one — and each of
//! them used to ask the same four questions in its own order, in its own words, with its own copy of the storage
//! format number. Two of those copies were reachable from each other and the third was a function in the command
//! line, which is how a CLI ends up knowing `STORE_FORMAT`: nobody asked the wrong question, they each asked it
//! once.
//!
//! The questions themselves are cheap. What was never cheap is *agreeing*: a `run` that opened a store a `memory`
//! would have refused is a tool that contradicts its own reports, and the contradiction only shows up in a
//! directory someone has already written into. So the header construction, the classification and the ordering of
//! the conditions now live here, and a command reads one verdict off one call.
//!
//! # The six conditions, and the order they are weighed in
//!
//! | condition | verdict | who refuses |
//! |---|---|---|
//! | no journal at the path | `Fresh` | nobody — [`Opening::create`] decides whether the caller may make one |
//! | format this build cannot read | `Refused` | the Memory Engine (`UAR032`), or lifecycle itself (`UAR080`) when a migration was asked for |
//! | a different identity scheme | `Refused` | the Memory Engine (`UAR033`) |
//! | another application's directory | `Refused` | the Memory Engine (`UAR034`) |
//! | a schema version that moved | `Migrate` or `Refused` | this module when a migration is declared for exactly that pair, the Memory Engine (`UAR035`) when it is not |
//! | all four agree | `Current` | — |
//!
//! The order is not free. A store can be another application's *and* at an unreadable format at once, and which
//! finding a person hears first changes what they go and fix. The order below is the order
//! [`StoreHeader::check`](crate::memory::StoreHeader::check) has always used — grammar before meaning, meaning
//! before identity, identity before version — because the bytes have to be readable before anything else can be
//! said about them. This module's tests pin one row per pair, and `tests/lifecycle.rs` drives the same decisions
//! through real directories from a second process, so reordering this is a decision a reader of the diff sees
//! rather than a drift nobody notices.
//!
//! # What lifecycle refuses itself
//!
//! Four things, and all four are about a migration: being asked to carry a store across a storage format
//! (`UAR080`), a declared rename that does not name one concept (`UAR081`), a rename this build cannot move state
//! along (`UAR082`), and a step that completed into a state the definition does not authorise (`UAR083`). Every
//! other refusal here is carried ([`Failure::Store`]) with the Memory Engine's code and sentence intact, for the
//! reason given in [`error`](super::error) — including the one a version difference becomes when *no* migration was
//! declared for that pair, which stays `UAR035`: an undeclared change of identity is refused rather than
//! half-read, exactly as it was before this engine existed.
//!
//! [`classify`] therefore weighs the version a store *reached* and not the one its header states, which is the
//! whole design of [`migrate`]: a migration appends a record instead of rewriting the bytes above
//! it, so the only header a verdict can be read from is the effective one. A store already carried therefore
//! answers `Current`, and a second attempt writes nothing.

use std::path::Path;

use crate::definition::ir::ApplicationIr;
use crate::diagnostic::Loc;
use crate::identity::AppVersion;
use crate::lifecycle::AliasTable;
use crate::lifecycle::activation::{Activation, SnapshotPolicy};
use crate::lifecycle::error::{Error, Failure, Kind};
use crate::lifecycle::migrate;
use crate::memory::{Access, Journal, STORE_FORMAT, Schema, Store, StoreHeader, fingerprint};

/// What a store must claim about itself for this definition to touch it.
///
/// The only place in this repository that combines [`STORE_FORMAT`] with a definition, which is what the command
/// line used to do twice. The identity scheme comes from the *definition* rather than from this build's constant
/// — that is the whole point of the field: a state written under another scheme is exactly the accident the header
/// exists to catch, and comparing a file against whatever the build happens to be doing would make the check agree
/// with itself.
///
/// `definition` is a fingerprint of the canonical dump (units, relations, constraints, signatures, and the bodies
/// since milestone 8), so a state can say afterwards whether the program that wrote it behaved as this one does.
/// It is computed here rather than in the store because a fingerprint over an IR needs the IR, and `memory` may
/// not reach into `definition`.
pub fn expect(ir: &ApplicationIr) -> StoreHeader {
    StoreHeader {
        format: STORE_FORMAT,
        app: ir.app.id,
        version: ir.app.version,
        identity_scheme: ir.identity_scheme,
        definition: fingerprint(ir.dump().as_bytes()),
    }
}

/// What the caller is prepared to do about the directory it pointed at.
///
/// Two flags, because the two things a command can be asked of a store are independent: whether it may make one,
/// and whether it may carry one across a version. A command line does not combine them freely — `uar run` acts,
/// `uar ui` and `uar memory` report — which is why this is an `Opening` with two named values rather than two
/// arguments at a call site.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Opening {
    /// Initialize the directory when no journal is in it. The commands that act can afford this; the ones that
    /// report a state cannot, because quietly making an empty store is how a tool ends up certifying a mistake as
    /// an empty answer.
    pub create: bool,
    /// The caller is willing to migrate the store's version, which from 8E means *will*: [`Opening::ACT`] carries
    /// a store across a step the definition declares. Two outcomes depend on the flag. A version difference
    /// becomes the verdict `migrated` instead of the store's `UAR035` refusal, and an unreadable format is refused
    /// as *unmigratable* rather than as *unsupported*, because the caller asked for something no migration can do.
    /// A command that only reports a state sets neither, and so cannot move a cell by reading it.
    pub migrate: bool,
}

impl Opening {
    /// A command that will change the state: it may initialize an empty directory, and it carries the store across
    /// a declared step when the definition states one.
    pub const ACT: Opening = Opening {
        create: true,
        migrate: true,
    };
    /// A command that reports a state. It refuses to make one.
    pub const READ: Opening = Opening {
        create: false,
        migrate: false,
    };

    /// The claim this ask takes on the directory, which is the difference between two commands being able to run
    /// at once and not.
    ///
    /// A caller that may initialize or carry is a caller that writes, and a write is what a claim exists to
    /// serialize; one that does neither is reporting, and reports may be several at once. Derived from the two
    /// flags rather than stored beside them because a third value nobody weighed would be a way for `create` and
    /// the claim to disagree.
    pub fn access(&self) -> Access {
        if self.create || self.migrate {
            Access::Exclusive
        } else {
            Access::Shared
        }
    }
}

/// What a directory turned out to be, once it was weighed against a definition.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Verdict {
    /// Nothing was there to disagree with. The commands that act initialize; the ones that report never see this
    /// verdict, because they refuse an absent store rather than describing it.
    Fresh,
    /// The store is this application's, at this build's format, under this definition's schema and scheme.
    Current,
    /// The log reached a version the definition has a declared way to be carried to. Produced only for an exact
    /// `(from, to)` a definition states: an *undeclared* change stays a refusal, because reading a store through a
    /// migration nobody wrote is how a rename becomes silent data loss. The pair is the verdict's whole content —
    /// the step itself is re-walked by [`startup`], which is the half that spends it.
    Migrate { from: AppVersion, to: AppVersion },
    /// The directory contradicts the definition, or cannot be read at all. The refusal is carried rather than
    /// paraphrased, so the same contradiction reported by two commands arrives as one sentence.
    Refused(Failure),
}

impl Verdict {
    /// The word every report prints for this verdict. One vocabulary across three commands is the point of the
    /// enum, so the words live beside it instead of being spelled out at each call site.
    pub fn word(&self) -> &'static str {
        match self {
            Verdict::Fresh => "fresh",
            Verdict::Current => "current",
            Verdict::Migrate { .. } => "migrated",
            Verdict::Refused(_) => "refused",
        }
    }

    /// Whether the state may be handed to an activation: this build, this application, this schema.
    pub fn is_current(&self) -> bool {
        matches!(self, Verdict::Current)
    }
}

/// What a directory's header says, judged against a definition.
///
/// `stored` is the store's **effective** header — [`Journal::effective`](crate::memory::Journal::effective), or the
/// copy [`Store::open`](crate::memory::Store::open) folds for itself — and not the raw one. A migration moves the
/// version a store is at without rewriting the bytes at the head of the file, so the created version is what a
/// *refusal* is about and the reached version is what a *verdict* is about: handed the created header, this
/// function offers a step to a store that has already been carried. Nothing here reads a file, which is why the
/// fold is the caller's.
pub fn classify(stored: &StoreHeader, ir: &ApplicationIr, ask: Opening) -> Verdict {
    let expect = expect(ir);
    // One call holds the ordering of the four conditions, because `check` is the code that has always applied them
    // and a second spelling of the same comparisons is exactly how two commands start disagreeing.
    let Err(error) = stored.check(&expect) else {
        return Verdict::Current;
    };
    // The migration ask turns "these bytes cannot be read" into "no migration reads these bytes", which is a
    // different remedy: one says use the build that reads this format, the other says a declared migration was
    // never going to be the answer. Every other refusal keeps the store's own code and wording.
    if ask.migrate && error.kind == crate::memory::Kind::FormatUnsupported {
        return Verdict::Refused(Failure::Lifecycle(Error::new(
            Kind::FormatUnmigratable,
            Loc::field(["store", "header", "format"]),
            "migration",
            format!(
                "the state is written in format {}, which this build cannot read; this application is format \
                 {STORE_FORMAT}, and no migration reaches across that gap",
                stored.format
            ),
        )));
    }
    // A version difference is the one refusal a definition can answer, and the alias table decides which of the
    // three answers is true: nothing declared for the pair, which leaves the store's `UAR035` untouched; a step
    // declared that names two concepts or none this build can move, which is lifecycle's own refusal; or a step
    // that can be walked. Only the last may produce a verdict, because a verdict is something `startup` then
    // carries state across.
    if ask.migrate && error.kind == crate::memory::Kind::VersionMismatch {
        return match AliasTable::walk(ir, stored.version, expect.version) {
            None => Verdict::Refused(Failure::Store(error)),
            Some(Err(refusal)) => Verdict::Refused(Failure::Lifecycle(refusal)),
            Some(Ok(_)) => Verdict::Migrate {
                from: stored.version,
                to: expect.version,
            },
        };
    }
    Verdict::Refused(Failure::Store(error))
}

/// A store that came up, and everything this build decided about it on the way.
///
/// Built only by [`startup`], which is what makes the guarantee worth having as a type: a caller holding an
/// `Opened` holds a store whose header was classified and whose state was checked against the schema beside it.
/// There is no constructor that skips either step.
///
/// The store travels with the [`Schema`] it was authorised against rather than beside it, because the two
/// questions — does this log replay, and does this definition permit what the log stored — are answered about the
/// same pair. A caller that committed against a different reading of the definition than the one that opened the
/// store would have two answers to keep straight, so the pairing is a type here rather than a comment.
/// The store, the schema and the verdict, so a failing report can name all three. `Debug` and not `Clone`: an
/// `Opened` is a handle on a directory, and copying it would copy the claim that this process holds it.
#[derive(Debug)]
pub struct Opened {
    store: Store,
    schema: Schema,
    verdict: Verdict,
    /// The one difference between a store and a definition that is reported rather than refused. A record names a
    /// cell and never an instruction, so a body that changed leaves the log exactly as readable as it was; what
    /// differs is what a call computes from it. See
    /// [`MEM_LOGIC_CHANGED`](crate::diagnostic::code::MEM_LOGIC_CHANGED).
    logic_changed: bool,
    snapshot: SnapshotPolicy,
}

impl Opened {
    /// The store, as recovery left it and before this process changes it.
    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn store_mut(&mut self) -> &mut Store {
        &mut self.store
    }

    /// Open the bracket one call runs inside, over the store this engine brought up.
    ///
    /// The only route from a classified store to a transaction window, which is what makes the route auditable:
    /// a write set that reached a file went through a store whose header lifecycle weighed, and it is judged by
    /// the same reading of the definition that let it open. See [`activation`](super::activation) for what the
    /// bracket promises.
    pub fn activate(&mut self) -> Activation<'_> {
        let store = &mut self.store;
        let schema = &self.schema;
        Activation::begin(store, schema)
    }

    /// The reading of the definition this store was authorised against.
    pub fn schema(&self) -> &Schema {
        &self.schema
    }

    pub fn verdict(&self) -> &Verdict {
        &self.verdict
    }

    /// The verdict, in the one word every report prints.
    pub fn word(&self) -> &'static str {
        self.verdict.word()
    }

    /// Whether this command found nothing at the path and made it a store.
    pub fn is_fresh(&self) -> bool {
        matches!(self.verdict, Verdict::Fresh)
    }

    /// Whether the state was last written by a definition that compiled differently. A warning, and the only
    /// difference between a store and a definition that lifecycle reports instead of refusing.
    pub fn logic_changed(&self) -> bool {
        self.logic_changed
    }

    pub fn snapshot(&self) -> SnapshotPolicy {
        self.snapshot
    }

    /// What recovery had to do to reach the state, which every command reports and none of them interprets.
    pub fn recovered(&self) -> &crate::memory::Recovery {
        self.store.recovery()
    }

    /// The version the log acknowledges.
    pub fn version(&self) -> u64 {
        self.store.version()
    }

    /// Hand the store over, keeping the schema that authorised it in the same hand.
    pub fn into_parts(self) -> (Store, Schema) {
        (self.store, self.schema)
    }

    fn new(store: Store, schema: Schema, verdict: Verdict, expect: &StoreHeader) -> Self {
        Opened {
            logic_changed: store.header().logic_changed(expect),
            store,
            schema,
            verdict,
            snapshot: SnapshotPolicy::CURRENT,
        }
    }
}

/// Bring a store up for this definition, deciding what the directory is before reading a record of it.
///
/// `ask` is honoured rather than guessed: [`Opening::ACT`] initializes an empty directory and carries a store
/// across a declared step, [`Opening::READ`] refuses both. The verdict is reached from the header *before* the log
/// is replayed, so a store belonging to another application is refused without interpreting a single record
/// against identities the file has no business supplying.
///
/// The ask also decides the claim: an actor takes the store's exclusive claim, which refuses every other process,
/// and a reporter takes the shared one, which coexists with other reporters and refuses only a writer. A directory
/// another process is holding is therefore refused here as [`UAR047`](crate::diagnostic::code::MEM_STORE_LOCKED)
/// and never read as a store whose header happens to still parse.
pub fn startup(ir: &ApplicationIr, dir: &Path, ask: Opening) -> Result<Opened, Failure> {
    let expect = expect(ir);
    let schema = Schema::of(ir);
    let access = ask.access();
    if !Store::journal_path(dir).exists() {
        // Nothing was there to contradict the definition, because nothing was there. What that is *worth* is the
        // caller's ask rather than a fact about the path.
        if ask.create {
            let store = Store::create(dir, &expect)?;
            store.check_against(&schema).map_err(Failure::Store)?;
            return Ok(Opened::new(store, schema, Verdict::Fresh, &expect));
        }
        // A command that reports a state refuses an absent store, and the refusal is the Memory Engine's sentence
        // about a directory with no journal rather than one written here. A journal that appeared a moment
        // earlier opens, and `Store::open` has by then weighed the header this function would have weighed.
        return opened_at(dir, &expect, &schema, Verdict::Current, access);
    }
    // The effective header: the created one with the version the log's own steps reached folded in. A verdict
    // about a version can only be weighed against that, and the fold is `memory`'s — scanning frames is reading a
    // file, which this module does through the engines below it and never by hand.
    let stored = Journal::effective(&Store::journal_path(dir))?;
    match classify(&stored, ir, ask) {
        // The refusal arrives without a replay: an unreadable or contradicted header is settled from the few
        // bytes at the head of the file, and interpreting the records past them is the thing being refused.
        Verdict::Refused(failure) => Err(failure),
        Verdict::Migrate { from, to } => match AliasTable::walk(ir, from, to) {
            Some(Ok(table)) => {
                carried(ir, dir, &schema, &expect, &Step { from, to, table }, access)
            }
            // The two arms below restate `classify`'s decision instead of making a new one. The table is walked
            // from the same borrowed definition and the same pair it was walked from a moment ago, so it cannot
            // come out differently; re-walking it here is the price of keeping `Verdict` a report rather than a
            // handle on the alias engine's data, and refusing is the price of not panicking in a command line.
            Some(Err(refusal)) => Err(Failure::Lifecycle(refusal)),
            // Nothing declared for the pair after all, which is settled exactly the way an undeclared version
            // always was: opening at the version the definition declares fails with the store's own `UAR035`, and
            // could only succeed against a store that needed no step at all.
            None => opened_at(dir, &expect, &schema, Verdict::Current, access),
        },
        verdict => opened_at(dir, &expect, &schema, verdict, access),
    }
}

/// Open, authorise and hand over a store that is already at the version `expect` declares.
fn opened_at(
    dir: &Path,
    expect: &StoreHeader,
    schema: &Schema,
    verdict: Verdict,
    access: Access,
) -> Result<Opened, Failure> {
    // The one place the ask becomes a claim. Both calls replay the same log and check the same header; what
    // differs is whether the handle that comes back is permitted to change the directory it read.
    let store = match access {
        Access::Exclusive => Store::open(dir, expect),
        Access::Shared => Store::open_shared(dir, expect),
    }?;
    // The directory replaying and the definition authorising it are separate questions, and a store is handed
    // over only once both have answered yes: a log that replays byte-perfectly under a schema that no longer
    // permits what the log stored is a state this application must not act on.
    store.check_against(schema).map_err(Failure::Store)?;
    Ok(Opened::new(store, schema.clone(), verdict, expect))
}

/// The declared step a `Migrate` verdict spends: the pair it walks, and the aliases that walk resolved.
///
/// One value rather than three arguments, because a step is never half-known — a pair without the table it
/// resolved to is a version number and an intention, which is exactly what `classify` already refused to act on.
struct Step {
    from: AppVersion,
    to: AppVersion,
    table: AliasTable,
}

/// Spend a `Migrate` verdict: carry the store the one declared step, then read the answer back off the file.
///
/// The re-open is not politeness. `Store::open` folds the log to decide what version it is holding, so opening at
/// `expect` afterwards succeeds *because the record is there* — which is the difference between a migration and a
/// header rewrite, and the reason a caller of `startup` is handed a store whose own belief matches the definition.
fn carried(
    ir: &ApplicationIr,
    dir: &Path,
    schema: &Schema,
    expect: &StoreHeader,
    step: &Step,
    access: Access,
) -> Result<Opened, Failure> {
    // Opened as the version the log reached, because that is the version the store is at: asking for `expect`
    // here would be a migration that begins by refusing the directory it was invited into. And opened for
    // writing, whatever the ask: a migration commits, so a shared claim would be refused by the store itself.
    let mut store = Store::open(dir, &expect.as_of(step.from))?;
    migrate::carry(ir, &mut store, schema, &step.table)?;
    // The re-open happens *before* this handle goes, so the claim is held across the whole handover. The registry
    // counts the second entry against the first and the same operating-system handle carries the directory, so
    // there is no moment in which a stranger could claim it — and the re-open is still the one that has to
    // believe the file rather than the handle it is dropping, which is why the migration is read back at all.
    let reopened = opened_at(
        dir,
        expect,
        schema,
        Verdict::Migrate {
            from: step.from,
            to: step.to,
        },
        access,
    )?;
    drop(store);
    Ok(reopened)
}

#[cfg(test)]
mod tests {
    //! The conditions, and the single order they are weighed in.
    //!
    //! `tests/lifecycle.rs` gets its contradictions from bytes on disk, which costs a directory per row. Here the
    //! header is a struct, so every pair can be held at once — and a pair is the case that matters: two engines
    //! disagreeing about which contradiction a caller hears first is how one store ends up refused three ways.

    use super::*;
    use crate::diagnostic::code;

    /// The smallest definition that compiles to an application identity, a schema version and an identity scheme,
    /// which is everything [`expect`] reads. Written out rather than read from `tests/fixtures`, because a unit
    /// test of this ordering must not be broken by a file another suite edits.
    const SOURCE: &str = r#"{
      "format": "uar/1",
      "app": { "name": "lifecycle", "version": "1.4.2" },
      "units": [
        { "name": "thing", "properties": [ { "name": "label", "type": "text(8)", "required": true } ] }
      ]
    }"#;

    /// The same application one version later, stating the step that carries `label`'s cells to `caption`. The
    /// definition `Verdict::Migrate` is about: one name moved, nothing else did.
    const CARRIED: &str = r#"{
      "format": "uar/1",
      "app": { "name": "lifecycle", "version": "1.5.0" },
      "units": [
        { "name": "thing", "properties": [ { "name": "caption", "type": "text(8)", "required": true } ] }
      ],
      "migrations": [
        { "from": "1.4.2", "to": "1.5.0",
          "renames": [ { "from": "thing.label", "to": "thing.caption" } ] }
      ]
    }"#;

    /// A step that states an alias with two meanings: `label` renames to `caption` while `label` is still
    /// declared by the version it renames into, so a cell under either name has two possible histories.
    const AMBIGUOUS: &str = r#"{
      "format": "uar/1",
      "app": { "name": "lifecycle", "version": "1.5.0" },
      "units": [
        { "name": "thing", "properties": [
          { "name": "caption", "type": "text(8)", "required": true },
          { "name": "label", "type": "text(8)", "required": false }
        ] }
      ],
      "migrations": [
        { "from": "1.4.2", "to": "1.5.0",
          "renames": [ { "from": "thing.label", "to": "thing.caption" } ] }
      ]
    }"#;

    /// A step that renames a unit, which is the scope limit approval R3 records: `ObjId` embeds the unit symbol,
    /// so carrying the step would mean minting an identity per instance and a mapping no declaration states.
    const UNCARRIABLE: &str = r#"{
      "format": "uar/1",
      "app": { "name": "lifecycle", "version": "1.5.0" },
      "units": [
        { "name": "item", "properties": [ { "name": "label", "type": "text(8)", "required": true } ] }
      ],
      "migrations": [
        { "from": "1.4.2", "to": "1.5.0", "renames": [ { "from": "thing", "to": "item" } ] }
      ]
    }"#;

    /// Compile one of the definitions above, refusing to test a verdict against a document that did not build.
    fn compiled(source: &str) -> ApplicationIr {
        let (ir, diagnostics) = crate::compile_verbose(source);
        assert!(
            !diagnostics.has_errors(),
            "the definition every row is weighed against has to compile: {:?}",
            diagnostics.items()
        );
        ir.expect("a definition with no errors produces an IR")
    }

    fn definition() -> ApplicationIr {
        compiled(SOURCE)
    }

    /// A version spelled in one of the definitions above.
    fn at(text: &str) -> AppVersion {
        AppVersion::parse(text).expect("a version this file's own definitions declare")
    }

    /// One way a stored header can disagree with the definition asking about it, in the order
    /// [`check`](crate::memory::StoreHeader::check) weighs them.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum Lie {
        Format,
        Scheme,
        App,
        Version,
    }

    impl Lie {
        fn apply(self, stored: &mut StoreHeader) {
            match self {
                // One past the layout this build writes: the closest thing to a real old or future store that a
                // test can name without pretending to know what the next format holds.
                Lie::Format => stored.format = STORE_FORMAT + 1,
                Lie::Scheme => stored.identity_scheme += 1,
                Lie::App => stored.app = crate::identity::fingerprint("someone.elses.app"),
                Lie::Version => stored.version.patch += 1,
            }
        }

        /// The code the Memory Engine reports for this contradiction, which is the code lifecycle must carry.
        fn code(self) -> &'static str {
            match self {
                Lie::Format => code::MEM_FORMAT_UNSUPPORTED,
                Lie::Scheme => code::MEM_SCHEME_MISMATCH,
                Lie::App => code::MEM_APP_MISMATCH,
                Lie::Version => code::MEM_VERSION_MISMATCH,
            }
        }
    }

    /// The four conditions, in the order the header settles them.
    const ORDER: [Lie; 4] = [Lie::Format, Lie::Scheme, Lie::App, Lie::Version];

    /// A header this build would have written, changed only as the row says. Named rather than called `stored`
    /// so a test can bind its result to the word the type uses.
    fn claims(ir: &ApplicationIr, lies: impl Fn(&mut StoreHeader)) -> StoreHeader {
        let mut stored = expect(ir);
        lies(&mut stored);
        stored
    }

    fn judged(stored: &StoreHeader, ir: &ApplicationIr, ask: Opening) -> Verdict {
        // The header a caller hands over is always an effective one, so the created version and the reached one
        // are the same number here; `classify` takes the folded header and not the two halves.
        classify(stored, ir, ask)
    }

    #[test]
    fn a_store_that_agrees_on_every_field_is_current() {
        let ir = definition();
        let agreed = expect(&ir);
        let verdict = judged(&agreed, &ir, Opening::READ);
        assert!(verdict.is_current(), "{verdict:?}");
        assert_eq!(verdict.word(), "current");
    }

    #[test]
    fn each_condition_refuses_alone_and_lifecycle_borrows_the_stores_words() {
        // The carried arm is the design, so it is asserted per condition rather than once: lifecycle reports the
        // store's code *and* the store's sentence, because two commands that describe one file differently are
        // the failure this module exists to prevent.
        let ir = definition();
        for lie in ORDER {
            let stored = claims(&ir, |stored| lie.apply(stored));
            let Verdict::Refused(failure) = judged(&stored, &ir, Opening::READ) else {
                panic!("{lie:?} alone was accepted");
            };
            assert_eq!(failure.code(), lie.code(), "{lie:?}");
            assert_eq!(
                failure.band(),
                Some("memory"),
                "{lie:?} is the store's finding"
            );
            assert!(
                matches!(failure, Failure::Store(_)),
                "{lie:?} was renamed as lifecycle's own: {failure}"
            );
            let straight = stored
                .check(&expect(&ir))
                .expect_err("the row contradicts the definition by construction");
            assert_eq!(
                failure.diagnostic(),
                straight.diagnostic(),
                "{lie:?}: a carried refusal paraphrased the store"
            );
        }
    }

    #[test]
    fn a_store_can_be_wrong_twice_and_only_the_earlier_condition_is_heard() {
        // One row per pair, which is the whole risk of moving a decision: the same bytes, judged by code that
        // once lived in three commands, must still produce one finding. The winner is always the earlier `Lie`,
        // because a format that cannot be read leaves nothing to say about the application inside it.
        let ir = definition();
        for (index, before) in ORDER.into_iter().enumerate() {
            for after in ORDER.into_iter().skip(index + 1) {
                let stored = claims(&ir, |stored| {
                    before.apply(stored);
                    after.apply(stored);
                });
                let Verdict::Refused(failure) = judged(&stored, &ir, Opening::READ) else {
                    panic!("{before:?} and {after:?} together were accepted");
                };
                assert_eq!(
                    failure.code(),
                    before.code(),
                    "{before:?} and {after:?} both disagree: {failure}"
                );
            }
        }
    }

    #[test]
    fn a_migration_ask_renames_only_the_format_refusal() {
        // Asking for a migration changes what a caller may be told about a layout this build cannot read: not
        // "use the build that reads it" but "no migration reaches that gap", which is lifecycle's own decision and
        // therefore its own code. Every other contradiction is about *meaning*, and a migration ask says nothing
        // about whether one was declared, so the store keeps those refusals.
        let ir = definition();
        let ask = Opening {
            create: true,
            migrate: true,
        };
        let stored = claims(&ir, |stored| Lie::Format.apply(stored));
        let Verdict::Refused(failure) = judged(&stored, &ir, ask) else {
            panic!("an unreadable layout was accepted because someone offered to migrate it");
        };
        assert_eq!(failure.code(), code::LIF_FORMAT_UNMIGRATABLE);
        assert_eq!(failure.band(), Some("lifecycle"));
        assert!(
            matches!(failure, Failure::Lifecycle(_)),
            "lifecycle disowned its own refusal: {failure}"
        );
        assert_eq!(
            failure.diagnostic().location,
            Loc::field(["store", "header", "format"]),
            "{failure}"
        );
        assert!(
            !failure.is_caller_fault(),
            "no order of asking reads bytes this build cannot: {failure}"
        );
        for lie in [Lie::Scheme, Lie::App, Lie::Version] {
            // `definition()` states no migration, so even a version difference stays the store's finding under a
            // migration ask: the ask opens the question, and only the document answers it. The declared case is
            // the test below.
            let stored = claims(&ir, |stored| lie.apply(stored));
            let Verdict::Refused(failure) = judged(&stored, &ir, ask) else {
                panic!("{lie:?} alone was accepted");
            };
            assert_eq!(failure.code(), lie.code(), "{lie:?} under a migration ask");
            assert!(
                matches!(failure, Failure::Store(_)),
                "{lie:?} was reported as lifecycle's own decision"
            );
        }
    }

    #[test]
    fn a_declared_step_turns_a_version_difference_into_a_verdict() {
        let ir = compiled(CARRIED);
        let behind = claims(&ir, |stored| stored.version = at("1.4.2"));
        // A command that reports a state still cannot move one: the same bytes, the same definition, asked
        // differently, are the store's refusal. `migrate` is the whole difference between the two commands.
        let Verdict::Refused(quiet) = judged(&behind, &ir, Opening::READ) else {
            panic!("a read-only ask was handed a store to migrate");
        };
        assert_eq!(quiet.code(), code::MEM_VERSION_MISMATCH);
        assert!(
            matches!(quiet, Failure::Store(_)),
            "an undeclared-to-the-caller step became lifecycle's own: {quiet}"
        );
        // A command that acts is told which step the definition states, and by nothing else.
        let verdict = judged(&behind, &ir, Opening::ACT);
        assert_eq!(
            verdict,
            Verdict::Migrate {
                from: at("1.4.2"),
                to: at("1.5.0")
            },
            "a declared step was not offered"
        );
        assert_eq!(verdict.word(), "migrated");
        // The row the record design exists for. A store created at 1.4.2 by a definition that has since moved on
        // (`definition: 0`: it claims nothing about what it compiled) whose log reached 1.5.0 is at home — the
        // effective header is all `classify` reads, and it no longer mentions 1.4.2 anywhere. A second `startup`
        // therefore answers `current` and appends nothing, which is what "repeated migration is a no-op" means.
        let settled = StoreHeader {
            definition: 0,
            ..expect(&ir)
        };
        assert!(
            judged(&settled, &ir, Opening::ACT).is_current(),
            "a carried store was offered its own step again, which is a migration that never ends"
        );
        // And a step declared for another pair is no step for this one. Carrying a chain would be this build
        // deciding that several sentences are one transaction; the missing half belongs to the author.
        let adrift = claims(&ir, |stored| stored.version = at("1.3.0"));
        let Verdict::Refused(lost) = judged(&adrift, &ir, Opening::ACT) else {
            panic!("a version with no declared step was carried: {adrift:?}");
        };
        assert_eq!(lost.code(), code::MEM_VERSION_MISMATCH);
        assert_eq!(lost.band(), Some("memory"));
    }

    #[test]
    fn a_declared_alias_with_two_meanings_is_refused_before_the_state_is_read() {
        let ir = compiled(AMBIGUOUS);
        let behind = claims(&ir, |stored| stored.version = at("1.4.2"));
        let Verdict::Refused(failure) = judged(&behind, &ir, Opening::ACT) else {
            panic!("an ambiguous alias was accepted, or a state was moved to decide it wasn't");
        };
        assert_eq!(failure.code(), code::LIF_ALIAS_AMBIGUOUS);
        assert_eq!(failure.band(), Some("lifecycle"));
        assert!(
            matches!(failure, Failure::Lifecycle(_)),
            "a decision of the alias table was carried as the store's: {failure}"
        );
        assert!(
            failure.is_caller_fault(),
            "the remedy is a different sentence in the definition: {failure}"
        );
        assert!(failure.to_string().contains("label"), "{failure}");
        // The refusal's location is the author's own line, which is only true because the table keeps where the
        // step was written — a refusal about a name has to point at the name, not at the directory.
        assert_eq!(
            failure.diagnostic().location,
            Loc::field(["migrations", "0", "renames", "0"]),
            "{failure}"
        );
    }

    #[test]
    fn a_unit_rename_is_refused_because_an_instance_identity_embeds_its_unit() {
        let ir = compiled(UNCARRIABLE);
        let behind = claims(&ir, |stored| stored.version = at("1.4.2"));
        let Verdict::Refused(failure) = judged(&behind, &ir, Opening::ACT) else {
            panic!("a unit rename was carried, which would have minted new identities");
        };
        assert_eq!(failure.code(), code::LIF_RENAME_UNSUPPORTED);
        assert_eq!(failure.band(), Some("lifecycle"));
        assert!(failure.is_caller_fault());
        assert!(failure.diagnostic().hint.is_some());
        // Scope before ambiguity: a step that cannot run at all must not be reported as a naming problem the
        // author could fix by writing the renames in a different order.
        assert!(failure.to_string().contains("identit"), "{failure}");
    }

    #[test]
    fn nothing_produces_a_migration_that_the_definition_has_not_declared() {
        // Sixteen header shapes — every subset of the four contradictions — under all three asks, weighed against
        // a definition stating no migration. The exhaustive form is the point: a verdict that moves state may
        // only come from a sentence in the document, so no combination of a wrong header and a willing caller
        // may produce one. `CARRIED` is the definition that does, and the test below is that half.
        let ir = definition();
        for mask in 0..16u32 {
            for ask in [
                Opening::ACT,
                Opening::READ,
                Opening {
                    create: true,
                    migrate: true,
                },
            ] {
                let stored = claims(&ir, |stored| {
                    for (index, lie) in ORDER.into_iter().enumerate() {
                        if mask & (1 << index) != 0 {
                            lie.apply(stored);
                        }
                    }
                });
                let verdict = judged(&stored, &ir, ask);
                assert!(
                    !matches!(verdict, Verdict::Migrate { .. }),
                    "{mask:#06b} under {ask:?} migrated without a declaration: {verdict:?}"
                );
                if mask == 0 {
                    assert!(verdict.is_current(), "{ask:?} refused an agreeing store");
                } else {
                    assert!(
                        matches!(verdict, Verdict::Refused(_)),
                        "a contradicted store was handed to a caller: {verdict:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn the_header_asked_for_states_this_build_and_this_definition() {
        // The one place the storage format number meets a definition, so the four claims it combines are worth
        // reading off the values rather than trusting a struct literal: a header built from another app's
        // identity, version or scheme cannot be the one this definition opens.
        let ir = definition();
        let want = expect(&ir);
        assert_eq!(want.format, STORE_FORMAT);
        assert_eq!(want.app, ir.app.id);
        assert_eq!(want.version, ir.app.version);
        assert_eq!(want.identity_scheme, ir.identity_scheme);
        // The fingerprint is of the canonical dump, so it is a claim about behaviour: the same source re-read
        // gives the same number, and it is never the zero that means "nothing claimed".
        assert_eq!(want.definition, expect(&definition()).definition);
        assert_ne!(want.definition, 0, "a definition was stated, not assumed");
    }

    #[test]
    fn only_a_command_that_acts_is_allowed_to_make_a_store() {
        // The sixth condition — nothing was there — is the one the ask decides, so it is checked against a real
        // empty directory rather than by reading two flags back. A command that acts initializes; one that reports
        // refuses, and leaves the directory exactly as it found it. Which half a caller is stays stated by
        // [`Opening::ACT`] and [`Opening::READ`] at the call site, which is what keeps `uar memory` from certifying
        // a typo as an empty answer.
        let ir = definition();
        let acted = shelf("acts");
        let opened = startup(&ir, &acted, Opening::ACT)
            .expect("the command that acts may make the store it named");
        assert!(
            opened.is_fresh(),
            "an empty directory was described as something else: {:?}",
            opened.verdict()
        );
        assert_eq!(opened.word(), "fresh");
        assert!(
            Store::journal_path(&acted).exists(),
            "and the verdict came with the file it promised"
        );
        drop(opened);

        let reported = shelf("reports");
        let refused = startup(&ir, &reported, Opening::READ)
            .expect_err("a command that reports may not make the store it was asked about");
        assert_eq!(refused.code(), code::MEM_UNREADABLE);
        assert!(
            matches!(refused, Failure::Store(_)),
            "an absent directory is the store's finding, not a decision lifecycle invented: {refused}"
        );
        assert!(
            !Store::journal_path(&reported).exists(),
            "refusing to create still created"
        );
        for dir in [acted, reported] {
            std::fs::remove_dir_all(&dir).ok();
        }
    }

    /// A directory of this test's own, which the scenario inside it removes again.
    fn shelf(tag: &str) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let nth = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("uar-startup-{}-{tag}-{nth}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }
}
