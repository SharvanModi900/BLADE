//! Carrying one store across one declared step: the rewrite that makes a migration a fact.
//!
//! # Why a third module, when the alias table already decided the names
//!
//! [`alias`](super::alias) answers a question about a *declaration*: do these renames name one concept each, and can
//! this build move state along them. It answers it without reading a byte of state, which is what makes its judgements
//! testable per document. Three questions cannot be answered that way, because each turns on what the directory actually
//! holds: does a stored value still fit the declaration it is arriving under, is the destination name already occupied,
//! and is the state at the end of the walk one this definition authorises. Those are asked here, where a table and a
//! store are in the same function.
//!
//! The split is the same one the design draws everywhere else: the layer that resolves names does not touch the file,
//! and the layer that touches the file does not decide what a declaration meant.
//!
//! # What carrying means, record by record
//!
//! A rename moves a value and not the fact itself: for every instance holding the old field, one
//! [`Unset`](crate::memory::Record::Unset) of the old identity and one [`Set`](crate::memory::Record::Set) of the new
//! one, holding the same [`Value`]. Nothing else in the state changes — not the [`ObjId`], not the edges, not the
//! counters — because a rename states that the *name* moved. The value is carried untouched rather than re-encoded,
//! which is what keeps [`presumes`](crate::memory::Record::presumes) and the fold's existence checks true across a
//! migration: the records of a rename look exactly like the records of an activation that cleared one cell and filled
//! another.
//!
//! Then one [`Record::Upgraded`](crate::memory::Record::Upgraded), at the end of the *same* frame. That ordering is the
//! design's whole point (§4.5 ◆): the version a store reached is a fact in the log rather than a rewrite of the header,
//! so there is no moment at which the file claims a schema its records do not support. A step in its own transaction
//! would be the same bug with better manners — a crash between the two frames would leave the cells renamed under a log
//! that still says it is at the old version, which is precisely the half-migrated store the header rewrite was rejected
//! for.
//!
//! # One window, so one race and one discard
//!
//! The rewrite goes through [`Transaction::authored`](crate::transaction::Transaction::authored) rather than
//! [`Store::commit`](crate::memory::Store::commit): the probe runs, the frame states the version it read from, and a
//! process that migrated the same directory first is refused before a byte is appended. A migration is the one write set
//! with no activation behind it — no plan runs, so nothing brackets it — and `authored` says so out loud instead of
//! faking a transcript.
//!
//! Every refusal in this module therefore leaves the file exactly as it was, and there are two distinct routes to that
//! state rather than one. A value the target rejects, or a destination the state already occupies, is refused while the
//! rewrite is still being decided: the records staged so far are discarded and nothing reaches the append. A state that
//! fails [`check`](crate::memory::Schema::check) *after* the whole walk is refused at the same point for a different
//! reason — the walk completed and the result is not authorisable, which is only knowable once every rename has moved.
//! Both routes discard before appending, so `Unset` and `Set` pairs never exist in a file without the step that
//! explains them.
//!
//! # What is deliberately not carried
//!
//! A migration is refused rather than approximated, in three cases:
//!
//! * **a type change wearing a rename** — [`UAR082`](crate::diagnostic::code::LIF_RENAME_UNSUPPORTED). `decimal(2)`
//!   arriving under a `decimal(4)` declaration is a widening the author never asked for, and a text arriving under an
//!   `int` field is a coercion this runtime refuses everywhere it can see one
//!   ([`SCALE_EXCEEDED`](crate::diagnostic::code::SCALE_EXCEEDED),
//!   [`MEM_TYPE_REFUSED`](crate::diagnostic::code::MEM_TYPE_REFUSED) are the precedents). Converting values needs an
//!   expression per rename, which needs the bodies 8A shipped to be *run* by the definition of the old version, which
//!   this build does not have loaded.
//! * **a destination that is occupied** — [`UAR081`](crate::diagnostic::code::LIF_ALIAS_AMBIGUOUS). The old version may
//!   have declared both names, in which case overwriting one with the other destroys a fact the step never mentions.
//!   The alias table refuses every ambiguity it can see in the document; this is the one that only a state can show.
//! * **a state the walk leaves unauthorised** — [`UAR083`](crate::diagnostic::code::LIF_MIGRATION_INCOMPLETE). The
//!   common cause is a field the new version deleted without saying where its cells went: a rename accounts for the
//!   concept it names, and a migration must account for every fact the old version could store.
//!
//! A derived answer cached before a migration is not settled from here, and does not need to be. This engine holds no
//! [`DependencyGraph`](crate::dependency::DependencyGraph), and an answer re-asks its basis at the next question, so a
//! value computed from the old field name is found stale rather than served — the same laziness
//! [`Transaction`] documents for a coordinator that has no graph to settle with.
//!
//! # The limit, stated: one step per run
//!
//! [`classify`](super::classify) asks for a step between the version the log reached and the version this definition
//! declares — one edge, exactly as declared. A store two versions behind, whose definition declares a *chain*, is
//! therefore refused with [`UAR035`](crate::diagnostic::code::MEM_VERSION_MISMATCH) rather than walked: carrying it
//! would mean this build deciding that a sequence of steps is one transaction, and the intermediate step's own refusal
//! (`UAR081`, `UAR082`) would arrive attributed to the wrong pair. The log already supports a chain — the fold takes the
//! last step of many, which is what several migrations across a store's life look like — so what is missing is only the
//! decision to run more than one. Until then the remedy is the build at the intermediate version, or a step declared
//! direct.

use crate::definition::ir::ApplicationIr;
use crate::definition::migration::Rename;
use crate::diagnostic::Loc;
use crate::execution::{Focus, Host};
use crate::identity::{Kind, ObjId, SymbolId};
use crate::lifecycle::AliasTable;
use crate::lifecycle::alias::stem;
use crate::lifecycle::error::{Error, Failure, Kind as Refusal};
use crate::memory::{Declared, Schema, Store};
use crate::transaction::Transaction;
use crate::value::Value;

/// Move the cells one declared step renames, and record the step, as one transaction.
///
/// `table` must be the table for exactly the pair `store` is at and `schema` declares: the rewrite trusts it to have
/// refused an ambiguous or uncarrable rename, and to hold every rename of the step, because applying a *subset* is the
/// half-migrated store this design exists to avoid.
///
/// Returns the refusals above. On `Ok` the store is at `to`, its header states so because the log does, and the file
/// holds one more frame than it did.
pub(super) fn carry(
    ir: &ApplicationIr,
    store: &mut Store,
    schema: &Schema,
    table: &AliasTable,
) -> Result<(), Failure> {
    let (from, to) = table.pair();
    let mut window = Transaction::authored(store);
    for (at, rename) in table.rewriting() {
        if let Err(refusal) = rewrite(ir, store, schema, table, at, rename) {
            // Discard the pairs already staged. Nothing has been appended, so this restores the working half from the
            // committed one and the log keeps the state the refusal is about.
            window.rollback(store).map_err(undo)?;
            return Err(refusal);
        }
    }
    store.note_upgraded(from, to);
    if let Err(found) = schema.check(store.working()) {
        window.rollback(store).map_err(undo)?;
        return Err(Failure::Lifecycle(Error::new(
            Refusal::MigrationIncomplete,
            Loc::field(["store", "migration"]),
            "migration",
            format!(
                "carrying the step {from} to {to} left a state this definition does not authorise: {}",
                found.detail
            ),
        )));
    }
    window
        .commit(store, Some(schema))
        .map(|_| ())
        .map_err(Failure::Transaction)
}

/// Move every cell one rename names.
///
/// The two shapes are the two kinds that store state (`Property`, `Attribute`); a presentation rename reaches this
/// loop not at all, which is what makes a view rename free.
fn rewrite(
    ir: &ApplicationIr,
    store: &mut Store,
    schema: &Schema,
    table: &AliasTable,
    at: usize,
    rename: &Rename,
) -> Result<(), Failure> {
    let before = stem(ir, rename.from, rename.kind);
    let after = stem(ir, rename.to, rename.kind);
    // The compiler refuses an undeclared target (`UAR201`), so reaching here means a table built from one definition
    // was handed a store opened against another. Reported as the migration's own failure rather than as an assertion,
    // because the state is the thing that would be damaged.
    let Some(declared) = schema.field(rename.to) else {
        return Err(refused(
            Refusal::MigrationIncomplete,
            table.written_at(at),
            format!(
                "the rename of '{before}' arrives at '{after}', which this definition does not declare, so the \
                 cells would move onto a concept nothing covers"
            ),
        ));
    };
    match rename.kind {
        Kind::Property => {
            let members = Host::members(store, declared.owner);
            for obj in members {
                move_one(
                    store,
                    schema,
                    table,
                    at,
                    rename,
                    before,
                    after,
                    declared,
                    Focus::Instance(obj),
                    |store, focus, field, value| match focus {
                        Focus::Instance(obj) => store.write(obj, field, value),
                        other => unreachable!("a property was carried on {}", other.describe()),
                    },
                )?;
            }
        }
        Kind::Attribute => {
            let relation = declared.owner;
            let edges = Host::edges(store, relation);
            for (from, to) in edges {
                move_one(
                    store,
                    schema,
                    table,
                    at,
                    rename,
                    before,
                    after,
                    declared,
                    Focus::Edge { relation, from, to },
                    |store, focus, field, value| match focus {
                        Focus::Edge { relation, from, to } => {
                            store.write_edge(relation, from, to, field, value)
                        }
                        other => unreachable!("an attribute was carried on {}", other.describe()),
                    },
                )?;
            }
        }
        // `AliasTable::rewriting` filters on `Rename::stores_state`, which is exactly the two arms above: a unit or
        // relation rename is refused by the alias table before this loop exists, and a view or element holds no cells.
        _ => {}
    }
    Ok(())
}

/// One cell, one rename, both records.
///
/// Generic over the write because an instance cell and an edge attribute differ only in how they are addressed: the
/// judgements below — is anything held here, does it still fit, is the destination free — are the same two facts the
/// store would refuse at commit anyway, and asking them before writing is what gets the *rename* blamed rather than the
/// record.
#[allow(clippy::too_many_arguments)]
fn move_one<W>(
    store: &mut Store,
    schema: &Schema,
    table: &AliasTable,
    at: usize,
    rename: &Rename,
    before: &str,
    after: &str,
    declared: &Declared,
    focus: Focus,
    write: W,
) -> Result<(), Failure>
where
    W: Fn(&mut Store, Focus, SymbolId, Value),
{
    let Some(held) = store.field(focus, rename.from) else {
        return Ok(());
    };
    if held.is_missing() {
        // No fact, so nothing to move: an optional field this instance never carried arrives uncarried, which is the
        // same answer a write set gives for a cell that was already absent.
        return Ok(());
    }
    if !declared.type_.assigns(&held) {
        return Err(refused(
            Refusal::RenameUnsupported,
            table.written_at(at),
            format!(
                "'{before}' to '{after}' holds {} where this version declares {}: a step renames a concept \
                 and does not change what its values are",
                held.tag().label(),
                declared.type_.label()
            ),
        ));
    }
    if let Some(occupant) = store.field(focus, rename.to) {
        if !occupant.is_missing() {
            return Err(refused(
                Refusal::AliasAmbiguous,
                table.written_at(at),
                format!(
                    "'{after}' already holds {} on {}, so the rename of '{before}' would destroy a fact \
                     the step says nothing about",
                    occupant.tag().label(),
                    held_on(schema, focus)
                ),
            ));
        }
    }
    // Absence first, then the value: the fold applies records in order, and a cell holding one value under two names
    // is a state no digest can describe.
    write(store, focus, rename.from, Value::Missing);
    write(store, focus, rename.to, held);
    Ok(())
}

/// One lifecycle refusal about a rename, located at the line the author wrote.
fn refused(kind: Refusal, at: Loc, detail: impl Into<String>) -> Failure {
    Failure::Lifecycle(Error::new(kind, at, "migration", detail))
}

/// A staged rewrite that could not be unstaged.
///
/// Carried and not renamed, because `UAR054` states a fact about the log — the working half did not return to the
/// version it read from — and a lifecycle code for it would tell a reader to go and edit a migration whose state
/// this build may no longer be able to describe.
fn undo(error: crate::transaction::Error) -> Failure {
    Failure::Transaction(crate::transaction::Failure::Refused(error))
}

/// Where a fact sits, in the words a report uses for it.
fn held_on(schema: &Schema, focus: Focus) -> String {
    match focus {
        Focus::Instance(obj) => named(schema, obj),
        // Both ends, because an edge is identified by its pair and the relation the attribute belongs to is named by
        // the rename's own path.
        Focus::Edge { from, to, .. } => format!("{}->{}", named(schema, from), named(schema, to)),
        Focus::Whole => "the whole unit".to_string(),
    }
}

fn named(schema: &Schema, obj: ObjId) -> String {
    match schema.concept(obj.unit) {
        Some(unit) => format!("{unit}-{}", obj.seq),
        // A unit the definition does not declare is itself part of what a refusal is about, so the identity is
        // printed rather than invented.
        None => obj.to_string(),
    }
}

#[cfg(test)]
mod tests {
    //! The rewrite, weighed against a file.
    //!
    //! [`alias`](super::super::alias) answers from a document, so its rows are documents. Everything here is about
    //! what a directory is *afterwards* — which identities survived, what its header states, how many bytes were
    //! appended, and whether a refusal cost any of them — and those are facts about a file. The scratch-directory
    //! shape is the one the store's own suite uses, so a failing row leaves its directory behind to be read.

    use super::*;
    use crate::diagnostic::code;
    use crate::identity::AppVersion;
    use crate::lifecycle::{Opening, Verdict, classify, expect};
    use crate::memory::Journal;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    /// 1.4.2. Declares `caption` beside `label` so a state can arrive holding both without doing anything a build
    /// could not have done, and declares `note` so a later version can delete a field without saying where its
    /// cells went. Both are the cases that make this module's refusals reachable rather than theoretical.
    const BEFORE: &str = r#"{
      "format": "uar/1",
      "app": { "name": "lifecycle", "version": "1.4.2" },
      "units": [
        { "name": "thing", "properties": [
          { "name": "label", "type": "text(8)", "required": true },
          { "name": "caption", "type": "text(8)" },
          { "name": "note", "type": "int" }
        ] },
        { "name": "other", "properties": [
          { "name": "kept", "type": "int", "required": true, "default": 0 }
        ] }
      ],
      "relations": [
        { "name": "owns", "from": "thing", "to": "other", "cardinality": "1:n",
          "attributes": [ { "name": "rank", "type": "int", "required": true, "default": 0 } ] }
      ]
    }"#;

    /// 1.5.0: one property, one attribute, both reached by a declared rename, and `note` gone with no rename
    /// naming it. The step's two shapes are the two `rewrite` arms, so a single pair covers both.
    const AFTER: &str = r#"{
      "format": "uar/1",
      "app": { "name": "lifecycle", "version": "1.5.0" },
      "units": [
        { "name": "thing", "properties": [
          { "name": "caption", "type": "text(8)", "required": true }
        ] },
        { "name": "other", "properties": [
          { "name": "kept", "type": "int", "required": true, "default": 0 }
        ] }
      ],
      "relations": [
        { "name": "owns", "from": "thing", "to": "other", "cardinality": "1:n",
          "attributes": [ { "name": "priority", "type": "int", "required": true, "default": 0 } ] }
      ],
      "migrations": [
        { "from": "1.4.2", "to": "1.5.0", "renames": [
          { "from": "thing.label", "to": "thing.caption" },
          { "from": "owns.rank", "to": "owns.priority" }
        ] }
      ]
    }"#;

    /// `AFTER` with one declaration altered under the rename's nose. Written as a substitution rather than as a
    /// fourth document so that the diff is the point: one type changed, nothing else, which is exactly what a
    /// rename that is really a conversion looks like from here.
    fn reshaped() -> String {
        AFTER.replace(
            "\"name\": \"caption\", \"type\": \"text(8)\"",
            "\"name\": \"caption\", \"type\": \"int\"",
        )
    }

    fn compiled(source: &str) -> ApplicationIr {
        let (ir, diagnostics) = crate::compile_verbose(source);
        assert!(
            !diagnostics.has_errors(),
            "a step cannot be tested against a definition that did not build: {:?}",
            diagnostics.items()
        );
        ir.expect("a definition with no errors produces an IR")
    }

    fn at(text: &str) -> AppVersion {
        AppVersion::parse(text).expect("a version this file's own definitions declare")
    }

    fn scratch(tag: &str) -> PathBuf {
        let nth = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("uar-migrate-{}-{tag}-{nth}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("a scratch directory can be made");
        dir
    }

    /// A declared concept's identity, spelled the way a rename spells it.
    ///
    /// Symbols are fingerprints of canonical paths, so the `caption` 1.4.2 declares and the one 1.5.0 renames onto
    /// are one `SymbolId` — which is the reason a rename is a move rather than a copy, and the reason a test can
    /// ask for a symbol from whichever side declares it.
    fn spelled(ir: &ApplicationIr, path: &str) -> SymbolId {
        let (owner, name) = path.split_once('.').expect("a qualified concept");
        if let Some(unit) = ir.unit_by_name(owner) {
            return unit
                .property(name)
                .unwrap_or_else(|| panic!("'{}' declares no property '{name}'", unit.name))
                .id;
        }
        let relation = ir
            .relation_by_name(owner)
            .unwrap_or_else(|| panic!("this definition declares no relation '{owner}'"));
        relation
            .attribute(name)
            .unwrap_or_else(|| panic!("'{}' declares no attribute '{name}'", relation.name))
            .id
    }

    /// A 1.4.2 store holding one `thing`, one `other`, one `owns` edge and the cells the row names.
    ///
    /// Committed through the ordinary write path rather than by assembling records, so what a refusal is weighed
    /// against is a file a build actually produced: one frame, version one, header stating 1.4.2.
    fn authored(dir: &Path, ir: &ApplicationIr, extra: &[(SymbolId, Value)]) -> Store {
        let mut store =
            Store::create(dir, &expect(ir)).expect("an empty directory becomes a store");
        let thing = ir.unit_by_name("thing").expect("declared").id;
        let other = ir.unit_by_name("other").expect("declared").id;
        let owns = ir.relation_by_name("owns").expect("declared").id;
        let (label, kept, rank) = (
            spelled(ir, "thing.label"),
            spelled(ir, "other.kept"),
            spelled(ir, "owns.rank"),
        );
        let from = Host::create(&mut store, thing);
        let to = Host::create(&mut store, other);
        Host::connect(&mut store, owns, from, to);
        Host::write(&mut store, from, label, Value::text("alpha"));
        Host::write(&mut store, to, kept, Value::Int(4));
        Host::write_edge(&mut store, owns, from, to, rank, Value::Int(3));
        for (field, value) in extra {
            Host::write(&mut store, from, *field, value.clone());
        }
        store.commit().expect("a write set the records describe");
        store
    }

    /// The table for the one step these definitions declare, or the refusal the row is about.
    fn declared(after: &ApplicationIr) -> AliasTable {
        AliasTable::walk(after, at("1.4.2"), at("1.5.0"))
            .expect("this pair is declared")
            .expect("and resolves to one meaning each")
    }

    /// The log's bytes, which every refusal row asserts did not move.
    fn journal(dir: &Path) -> Vec<u8> {
        fs::read(Store::journal_path(dir)).expect("the store has a journal to read back")
    }

    #[test]
    fn a_declared_step_moves_the_cells_and_leaves_the_file_honest() {
        let before = compiled(BEFORE);
        let after = compiled(AFTER);
        let dir = scratch("carried");
        let thing = before.unit_by_name("thing").expect("declared").id;
        let other = before.unit_by_name("other").expect("declared").id;
        let owns = before.relation_by_name("owns").expect("declared").id;
        let label = spelled(&before, "thing.label");
        let rank = spelled(&before, "owns.rank");
        let (caption, kept, priority) = (
            spelled(&after, "thing.caption"),
            spelled(&after, "other.kept"),
            spelled(&after, "owns.priority"),
        );
        let mut store = authored(&dir, &before, &[]);
        let instances = Host::members(&store, thing);
        let edges = Host::edges(&store, owns);
        let written = journal(&dir);
        let table = declared(&after);
        carry(&after, &mut store, &Schema::of(&after), &table).expect("this state carries");
        assert_eq!(store.version(), 2, "one authoring transaction and one step");
        assert!(
            journal(&dir).len() > written.len(),
            "the step cost a frame, which is the only thing it was allowed to cost"
        );
        drop(store);

        // The header still states where the store was created, and the log is what says where it got to. Had the
        // migration rewritten the first frame instead, `read_header` would answer 1.5.0 and this whole design would
        // be the crash-unsafe one it replaced.
        let created =
            Journal::read_header(&Store::journal_path(&dir)).expect("the header frame parses");
        assert_eq!(
            created.version,
            at("1.4.2"),
            "a migration rewrote the header"
        );
        assert_eq!(
            Journal::effective(&Store::journal_path(&dir))
                .expect("the log replays")
                .version,
            at("1.5.0"),
            "and the step is a fact in the records"
        );

        // Reopened at the version the definition asks for — which succeeds *because* the record is there.
        let back = Store::open(&dir, &expect(&after)).expect("the file now says 1.5.0");
        let obj = instances[0];
        let mate = Host::members(&back, other)[0];
        assert_eq!(
            Host::members(&back, thing),
            instances,
            "a rename carries a value and not an identity: the instance is the same one"
        );
        assert_eq!(
            Host::field(&back, Focus::Instance(obj), caption),
            Some(Value::text("alpha")),
            "the cell arrived holding what it left with"
        );
        assert_eq!(
            Host::field(&back, Focus::Instance(obj), label),
            Some(Value::Missing),
            "the old name holds nothing, so no state has one value under two names"
        );
        let (from, to) = edges[0];
        assert_eq!(
            Host::field(
                &back,
                Focus::Edge {
                    relation: owns,
                    from,
                    to
                },
                priority
            ),
            Some(Value::Int(3)),
            "an attribute moves with its edge, not with a new one"
        );
        assert_eq!(
            Host::field(
                &back,
                Focus::Edge {
                    relation: owns,
                    from,
                    to
                },
                rank
            ),
            Some(Value::Missing)
        );
        // What the step does not name is not disturbed.
        assert_eq!(
            Host::field(&back, Focus::Instance(mate), kept),
            Some(Value::Int(4))
        );
        drop(back);

        // The report's claims, which `uar memory` prints from these same numbers.
        let audit = Store::audit(&dir, &expect(&after)).expect("a migrated directory still audits");
        assert_eq!(audit.migrations, vec![(at("1.4.2"), at("1.5.0"))]);
        assert_eq!(
            audit.carried_by(),
            1,
            "two renames, one transaction — the frame count is what a reader needs"
        );
        assert_eq!(audit.commits, 2);
        let reached = Journal::effective(&Store::journal_path(&dir)).expect("replayed above");
        assert!(
            classify(&reached, &after, Opening::ACT).is_current(),
            "asked again, the same directory needs nothing: {:?}",
            classify(&reached, &after, Opening::ACT)
        );
        // And the consequence this design gets for free: the build that created the store no longer recognises it,
        // because the version it is at is a fact in the log rather than a claim the file could be edited into.
        let Verdict::Refused(stale) = classify(&reached, &before, Opening::ACT) else {
            panic!("the 1.4.2 definition accepted a store that has moved past it");
        };
        assert_eq!(stale.code(), code::MEM_VERSION_MISMATCH, "{stale}");
    }

    #[test]
    fn a_rename_onto_a_held_cell_refuses_and_costs_the_file_nothing() {
        // The ambiguity the document cannot show: 1.4.2 declared both names, so an instance may hold a `caption`
        // the step says nothing about. Overwriting it would destroy a fact to honour a rename, and the refusal has
        // to arrive from the state rather than from a guess about it.
        let before = compiled(BEFORE);
        let after = compiled(AFTER);
        let dir = scratch("occupied");
        let caption = spelled(&before, "thing.caption");
        let mut store = authored(&dir, &before, &[(caption, Value::text("beta"))]);
        let bytes = journal(&dir);
        let version = store.version();
        let table = declared(&after);
        let failure = carry(&after, &mut store, &Schema::of(&after), &table)
            .expect_err("one destination is occupied");
        assert_eq!(failure.code(), code::LIF_ALIAS_AMBIGUOUS, "{failure}");
        assert_eq!(failure.band(), Some("lifecycle"));
        assert!(
            failure.diagnostic().message.contains("already holds"),
            "the refusal names what it found: {}",
            failure.diagnostic().message
        );
        // Both halves of the promise: the log was not appended to, and nothing survived the discard in memory.
        assert_eq!(journal(&dir), bytes, "a refused migration appended nothing");
        assert_eq!(store.version(), version);
        assert!(store.is_clean(), "and the pairs it staged were thrown away");
        assert_eq!(
            Journal::effective(&Store::journal_path(&dir))
                .expect("the log is what it was")
                .version,
            at("1.4.2")
        );
    }

    #[test]
    fn a_field_the_step_does_not_name_leaves_the_walk_unauthorised() {
        // The second discard route, and the one only a completed walk can discover: every rename applied, and the
        // state still holds a cell this version declares nothing about. `UAR083` is the deletion the author forgot
        // to write down, reported before the log is told the step happened.
        let before = compiled(BEFORE);
        let after = compiled(AFTER);
        let dir = scratch("undeclared");
        let note = spelled(&before, "thing.note");
        let mut store = authored(&dir, &before, &[(note, Value::Int(7))]);
        let bytes = journal(&dir);
        let table = declared(&after);
        let failure = carry(&after, &mut store, &Schema::of(&after), &table)
            .expect_err("`note` has nowhere to be");
        assert_eq!(failure.code(), code::LIF_MIGRATION_INCOMPLETE, "{failure}");
        assert!(
            failure.diagnostic().message.contains("does not authorise"),
            "{}",
            failure.diagnostic().message
        );
        assert_eq!(
            failure.diagnostic().location,
            Loc::field(["store", "migration"])
        );
        assert_eq!(journal(&dir), bytes, "the step was never recorded");
        assert!(store.is_clean());
    }

    #[test]
    fn a_type_change_wearing_a_rename_is_refused_because_a_step_states_a_name() {
        // `caption` is declared as an `int` where the stored cell holds text. Reaching here means the alias table is
        // happy — one concept, one path, the right shape — so only the value can say that the rename is a
        // conversion, and a conversion is what approval R3 leaves out of this build.
        let before = compiled(BEFORE);
        let after = compiled(&reshaped());
        let dir = scratch("reshaped");
        let mut store = authored(&dir, &before, &[]);
        let bytes = journal(&dir);
        let table = declared(&after);
        let failure = carry(&after, &mut store, &Schema::of(&after), &table)
            .expect_err("text does not arrive under an int");
        assert_eq!(failure.code(), code::LIF_RENAME_UNSUPPORTED, "{failure}");
        assert!(
            failure
                .diagnostic()
                .message
                .contains("does not change what its values are"),
            "{}",
            failure.diagnostic().message
        );
        assert_eq!(journal(&dir), bytes);
        assert!(store.is_clean());
    }
}
