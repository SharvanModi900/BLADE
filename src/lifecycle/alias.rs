//! Reading one store's names under the definition that renamed them.
//!
//! # What a table is for
//!
//! A migration states that a *name* moved. A store states which *identity* each cell sits under, and an identity is
//! a fingerprint of a declaration path ([`fingerprint`](crate::identity::fingerprint]), so `thing.caption` and
//! `thing.label` are two unrelated numbers whose only connection is the author's sentence saying they are the same
//! concept. This module turns that sentence back into a relation between identities, in both directions:
//!
//! | direction | question | who asks |
//! |---|---|---|
//! | forward | a cell sits under this identity — what does this version call it | the rewrite, walking the stored records |
//! | reverse | this version declares a name — what did the state hold it under | a report saying where a value came from |
//!
//! # Why the compiler does not answer this
//!
//! [`check`](crate::compiler::check) decides what is decidable inside one document: that a step joins versions,
//! that it is stated once, that its targets are declared. Whether a step can be *walked* is a different question,
//! and it is asked per pair. A definition may declare steps for three pairs and be compiled once; the store in
//! front of this process needs one of them. Worse, walkability turns on facts about how identities are built —
//! [`ObjId`](crate::identity::ObjId) embeds the unit an instance belongs to, which is why a unit rename cannot be
//! carried by *any* store — so a refusal about them belongs to the engine that pairs a definition with a
//! directory. A pass that refused the document would be refusing it for a mistake in the runtime's identity scheme,
//! which the author cannot edit.
//!
//! # What is refused, and why nothing is guessed
//!
//! Four shapes make an alias non-unique ([`UAR081`](crate::diagnostic::code::LIF_ALIAS_AMBIGUOUS)):
//!
//! * two steps out of the same version — the walk forks, and a store has one history;
//! * two renames landing on one identity — a cell cannot say which of them produced it;
//! * a rename whose target is another rename's source — the name moves twice, and the step states no order
//!   ([`lowering`](crate::compiler::lower) sorts renames canonically *precisely* because they are independent, so
//!   there is no typed order to read as the intended one);
//! * a rename whose source this version still declares — a cell under that name could have arrived by the rename or
//!   been written under the surviving name.
//!
//! Three shapes make an alias uncarrable ([`UAR082`](crate::diagnostic::code::LIF_RENAME_UNSUPPORTED)): a rename
//! whose two sides are spelled in different shapes (a property moved onto a unit), a unit or relation rename
//! (instances and edges are keyed by those identities), and a rename that also moves the declaration the concept
//! belongs to. A stored value the target rejects — a type change wearing a rename — reaches the same code from the
//! [rewrite](super::migrate), once the values are in hand, as does a fifth ambiguous shape that only a state can
//! report: a cell already held under the name a rename arrives at, which the step's own text cannot mention
//! because whether it exists depends on what was written.
//!
//! Every one of them is a refusal rather than a resolution. Choosing an order, or dropping the ambiguous rename and
//! carrying the rest, would make this build the author of the migration; the state would then hold facts that no
//! declaration claims, which is the failure the whole identity design exists to prevent.
//!
//! # A table is built whole or not at all
//!
//! [`AliasTable::walk`] either hands back a table covering every rename of the step or refuses. There is no
//! partial table, because a half-applied rename set is the half-migrated store that §4.5's design exists to avoid
//! — and because a caller with a partial table cannot tell which cells it failed to account for.

use std::collections::HashMap;

use crate::definition::ir::ApplicationIr;
use crate::definition::migration::{Migration, Rename, concept};
use crate::diagnostic::Loc;
use crate::identity::{AppVersion, Kind, SymbolId, canonical};
use crate::lifecycle::error::{Error, Kind as Refusal};

/// The renames of one declared step, resolved in both directions.
#[derive(Clone, Debug)]
pub struct AliasTable {
    /// The application these identities belong to. Part of the key the plan states — `(app, from, to)` — because a
    /// table built from one definition must not be used to read another's store, and a type that cannot say which
    /// store it is about invites a caller to mix them.
    app: SymbolId,
    from: AppVersion,
    to: AppVersion,
    /// Where the step sits in the document, kept so that a refusal raised while the *state* is in hand — which is
    /// when the alias table has already finished its work — still points at the sentence the author has to edit.
    step: usize,
    /// In canonical order, which is the order a rewrite applies them in.
    carried: Vec<Rename>,
    forward: HashMap<SymbolId, SymbolId>,
    backward: HashMap<SymbolId, SymbolId>,
}

impl AliasTable {
    /// Resolve the step this definition declares for carrying a store from `from` to `to`.
    ///
    /// `None` means no step is declared for that pair, and that is deliberately not this module's refusal to make:
    /// the version difference is the Memory Engine's finding ([`UAR035`](crate::diagnostic::code::MEM_VERSION_MISMATCH)),
    /// and `classify` reports it as a carried refusal. Inventing a walkable step here would be lifecycle migrating a
    /// state on its own inference, which is the one thing the milestone brief forbids: an author has to *say* that
    /// `thing.caption` became `thing.label`.
    pub fn walk(
        ir: &ApplicationIr,
        from: AppVersion,
        to: AppVersion,
    ) -> Option<Result<AliasTable, Error>> {
        let index = ir
            .migrations
            .iter()
            .position(|step| step.reaches(from, to))?;
        Some(Self::resolve(ir, &ir.migrations[index], index))
    }

    fn resolve(ir: &ApplicationIr, step: &Migration, index: usize) -> Result<AliasTable, Error> {
        if let Some((other, away)) = ir.migrations.iter().enumerate().find(|(other, sibling)| {
            *other != index && sibling.from == step.from && sibling.to != step.to
        }) {
            return Err(Error::new(
                Refusal::AliasAmbiguous,
                Loc::field(["migrations"]),
                "migration",
                format!(
                    "two migrations leave {}: [{index}] arrives at {} and [{other}] arrives at {}. A \
                     store at {} has two ways to arrive, and its log records one",
                    step.from, step.to, away.to, step.from
                ),
            ));
        }
        // The scope limit is judged before the ambiguities. A rename this build could never carry makes "which
        // other rename did it collide with" a moot question, and an author who wrote a unit rename needs the
        // load-bearing sentence first: the step will not run at all.
        for (at, rename) in step.renames.iter().enumerate() {
            Self::carriable(ir, step, index, at, rename)?;
        }
        for (at, rename) in step.renames.iter().enumerate() {
            Self::unique(ir, step, index, at, rename)?;
        }
        let mut forward = HashMap::new();
        let mut backward = HashMap::new();
        for rename in &step.renames {
            forward.insert(rename.from, rename.to);
            backward.insert(rename.to, rename.from);
        }
        // Insertions cannot collide: `unique` refused any rename whose source or target was already claimed.
        debug_assert_eq!(forward.len(), step.renames.len());
        debug_assert_eq!(backward.len(), step.renames.len());
        Ok(AliasTable {
            app: ir.app.id,
            from: step.from,
            to: step.to,
            step: index,
            carried: step.renames.clone(),
            forward,
            backward,
        })
    }

    /// Whether this build can move state along one rename at all, whatever the store holds.
    fn carriable(
        ir: &ApplicationIr,
        step: &Migration,
        index: usize,
        at: usize,
        rename: &Rename,
    ) -> Result<(), Error> {
        let before = stem(ir, rename.from, rename.kind);
        let after = stem(ir, rename.to, rename.kind);
        let refusal = |reason: String| {
            Error::new(
                Refusal::RenameUnsupported,
                located(index, at),
                "migration",
                format!("a rename of '{before}' to '{after}' cannot be carried: {reason}"),
            )
        };
        if parts(before) != parts(after) {
            // Both sides were interned under the kind the *target's* spelling resolved to, so differing shapes mean
            // the author moved a concept out of its kind — which is a new declaration, not a rename.
            return Err(refusal(format!(
                "'{before}' is spelled as a {} while '{after}' names a {} here, so the facts would move onto \
                 a different concept rather than keep their own",
                concept(guessed(before)),
                concept(rename.kind)
            )));
        }
        if !rename.carriable() {
            let reason = match rename.kind {
                Kind::Unit => {
                    "instance identities embed the unit they belong to, so every instance would need \
                               a new identity and a mapping the definition never declared"
                }
                _ => {
                    "stored edges are keyed by the relation they state, so every edge would need a new \
                     identity and a mapping the definition never declared"
                }
            };
            return Err(refusal(reason.to_string()));
        }
        if let (Some(owner), Some(moved)) = (owner_of(before), owner_of(after)) {
            if owner != moved && !owner_moved(ir, step, rename.kind, owner, moved) {
                return Err(refusal(format!(
                    "it also moves its {owner} to {moved}, and a concept keeps its facts only while what it \
                     belongs to stays declared"
                )));
            }
        }
        Ok(())
    }

    /// Whether one rename states two meanings.
    fn unique(
        ir: &ApplicationIr,
        step: &Migration,
        index: usize,
        at: usize,
        rename: &Rename,
    ) -> Result<(), Error> {
        let refusal = |reason: String| {
            Error::new(
                Refusal::AliasAmbiguous,
                located(index, at),
                "migration",
                reason,
            )
        };
        let from = stem(ir, rename.from, rename.kind);
        let to = stem(ir, rename.to, rename.kind);
        if ir.declares(rename.kind, rename.from) {
            return Err(refusal(format!(
                "'{from}' is renamed to '{to}' and is still declared by version {}: a cell under it could \
                 have arrived by the rename or been written under the surviving name, and the log cannot \
                 tell them apart",
                step.to
            )));
        }
        if let Some((other, _)) = step
            .renames
            .iter()
            .enumerate()
            .find(|(other, sibling)| *other != at && sibling.from == rename.to)
        {
            return Err(refusal(format!(
                "'{to}' is this rename's target and is renamed again at [{other}]: the name moves twice in \
                 one step, and the step states no order for them"
            )));
        }
        if let Some((other, sibling)) = step
            .renames
            .iter()
            .enumerate()
            .find(|(other, sibling)| *other != at && sibling.to == rename.to)
        {
            return Err(refusal(format!(
                "renames [{other}] and [{at}] both land on '{to}': a cell under that name cannot say which \
                 of them produced it (from '{}')",
                stem(ir, sibling.from, sibling.kind)
            )));
        }
        if let Some((other, sibling)) = step
            .renames
            .iter()
            .enumerate()
            .find(|(other, sibling)| *other != at && sibling.from == rename.from)
        {
            return Err(refusal(format!(
                "'{from}' is renamed twice, at [{other}] to '{}' and at [{at}] to '{to}': the state holds \
                 one fact under that name",
                stem(ir, sibling.to, sibling.kind)
            )));
        }
        Ok(())
    }

    /// The application whose identities these are.
    pub fn app(&self) -> SymbolId {
        self.app
    }

    /// The version pair this step carries, as `uar memory` reports it.
    pub fn pair(&self) -> (AppVersion, AppVersion) {
        (self.from, self.to)
    }

    /// Every rename of the step, in the order a rewrite applies them.
    pub fn renames(&self) -> &[Rename] {
        &self.carried
    }

    /// Whether the step states no rename at all.
    ///
    /// A declaration with content, not an absence: it is what entitles a store written under an old version to open
    /// against a definition whose behaviour moved, and it is why a migration transaction can be empty of records and
    /// still append the `Record::Upgraded` that makes the carried version a fact in the log.
    pub fn carries_nothing(&self) -> bool {
        self.carried.is_empty()
    }

    /// The identity a stored cell becomes.
    pub fn forward(&self, stored: SymbolId) -> Option<SymbolId> {
        self.forward.get(&stored).copied()
    }

    /// The identity a declared concept was stored under.
    pub fn reverse(&self, declared: SymbolId) -> Option<SymbolId> {
        self.backward.get(&declared).copied()
    }

    /// The renames that move cells, as opposed to the ones that move only presentation, each with its position in
    /// the step so that a refusal can be located where the rename was written.
    pub fn rewriting(&self) -> impl Iterator<Item = (usize, &Rename)> {
        self.carried
            .iter()
            .enumerate()
            .filter(|(_, rename)| rename.stores_state())
    }

    /// Where rename `rename` was written, for a refusal the state produced rather than the declaration.
    pub fn written_at(&self, rename: usize) -> Loc {
        located(self.step, rename)
    }
}

/// Where a refusal points: the rename the author wrote, inside the step it belongs to.
fn located(index: usize, at: usize) -> Loc {
    Loc::field(["migrations", &index.to_string(), "renames", &at.to_string()])
}

/// The name an identity was built from, with the application and kind it is qualified by stripped off.
///
/// `alias.prop.thing.label` → `thing.label`, which is what the author typed in the rename and what a sentence about
/// the definition should read like. The qualification is dropped because a refusal has to name the two spellings
/// whose relationship is in question, and a canonical path states the same qualification twice.
pub(super) fn stem(ir: &ApplicationIr, id: SymbolId, kind: Kind) -> &str {
    let path = ir.symbol_path(id);
    path.strip_prefix(&canonical(&ir.app.name, kind, ""))
        .unwrap_or(path)
}

/// How many dotted parts a spelling has, which is how a rename's kind shows through its surface.
fn parts(spelling: &str) -> usize {
    spelling.split('.').count()
}

/// What a concept belongs to, as its spelling states it: `thing.label` → `thing`.
///
/// A bare name has no owner, which is right: a unit, a relation and a view are all declared at the top level, and
/// the renames of those kinds are judged without asking what contains them.
fn owner_of(spelling: &str) -> Option<&str> {
    spelling.rsplit_once('.').map(|(owner, _)| owner)
}

/// The kind a spelling of this shape denotes, for a sentence about a rename that crossed kinds.
///
/// Deliberately not [`Rename::carriable`]: this is only ever asked about the target side of a rename whose two sides
/// disagree, where the resolved kind has already told the reader nothing.
fn guessed(spelling: &str) -> Kind {
    match parts(spelling) {
        1 => Kind::Unit,
        2 => Kind::Property,
        _ => Kind::Element,
    }
}

/// Whether another rename in the same step moved the declaration this one's concept belongs to.
///
/// Only a view may do that, and only to an element: an element belongs to a view, so `catalog.title` →
/// `shelf.heading` is one step's presentation change when the step also renames `catalog` to `shelf`. A property's
/// owner is a unit and an attribute's is a relation, and both of those renames are refused above — so the same
/// question must not be asked for the other kinds, or a property would be allowed to migrate onto a unit that a
/// migration could never have produced.
fn owner_moved(ir: &ApplicationIr, step: &Migration, kind: Kind, owner: &str, moved: &str) -> bool {
    kind == Kind::Element
        && step.renames.iter().any(|other| {
            other.kind == Kind::View
                && stem(ir, other.from, Kind::View) == owner
                && stem(ir, other.to, Kind::View) == moved
        })
}

#[cfg(test)]
mod tests {
    //! The judgements, made against a compiled definition rather than against hand-built identities.
    //!
    //! Every row has to come from a document a person could write, because the refusals are sentences about what an
    //! author declared — and an interned identity built by hand would let a test pass on a path the compiler could
    //! never produce.

    use super::*;
    use crate::diagnostic::code;
    use crate::identity::fingerprint;

    /// A definition with a property, an attribute, a view and an element, so that a rename of each kind has a real
    /// target. `@@` is where each row puts its `migrations`; the version is `1.1.0` so that a step arriving there is
    /// the ordinary case rather than a special one.
    const BASE: &str = r#"{
      "format": "uar/1",
      "app": { "name": "alias", "version": "1.1.0" },
      "units": [
        { "name": "thing", "properties": [
            { "name": "label", "type": "text(8)", "required": true },
            { "name": "title", "type": "text(8)" } ] },
        { "name": "other", "properties": [ { "name": "label", "type": "text(8)" } ] }
      ],
      "relations": [
        { "name": "holds", "from": "thing", "to": "other",
          "attributes": [ { "name": "since", "type": "text(8)" } ] }
      ],
      "views": [
        { "name": "card", "unit": "thing", "kind": "detail", "elements": [
            { "kind": "heading", "name": "head", "label": "Thing" } ] }
      ],
      "migrations": @@
    }"#;

    fn definition(steps: &str) -> ApplicationIr {
        let (ir, diagnostics) = crate::compile_verbose(&BASE.replace("@@", steps));
        assert!(
            !diagnostics.has_errors(),
            "the definition each row is walked against has to compile: {:?}",
            diagnostics.items()
        );
        ir.expect("a definition with no errors produces an IR")
    }

    fn at(text: &str) -> AppVersion {
        AppVersion::parse(text).expect("a version this file states")
    }

    /// Walk the one step every row below declares, expecting the table it produced.
    fn walked(ir: &ApplicationIr) -> AliasTable {
        match AliasTable::walk(ir, at("1.0.0"), at("1.1.0")) {
            None => panic!("no step was declared for 1.0.0 to 1.1.0"),
            Some(Err(error)) => panic!("the step was refused: {error}"),
            Some(Ok(table)) => table,
        }
    }

    fn refused(ir: &ApplicationIr) -> Error {
        match AliasTable::walk(ir, at("1.0.0"), at("1.1.0")) {
            None => panic!("a step was declared, so this is not the absent-step case"),
            Some(Ok(table)) => panic!("the walk accepted a step it should refuse: {table:?}"),
            Some(Err(error)) => error,
        }
    }

    const ONE: &str = r#"[ { "from": "1.0.0", "to": "1.1.0", "renames": [ { "from": "thing.caption", "to": "thing.label" } ] } ]"#;

    #[test]
    fn an_accepted_step_resolves_in_both_directions() {
        let ir = definition(ONE);
        let thing = ir.unit_by_name("thing").unwrap().id;
        let table = walked(&ir);
        assert_eq!(table.app(), ir.app.id);
        assert_eq!(table.pair(), (at("1.0.0"), at("1.1.0")));
        assert_eq!(table.renames().len(), 1);
        assert!(!table.carries_nothing());
        assert_eq!(
            table.rewriting().count(),
            1,
            "a property rename moves cells"
        );

        // The two identities the rename joins, as the store and the definition each name them.
        let stored = fingerprint(&canonical("alias", Kind::Property, "thing.caption"));
        let declared = ir.unit(thing).unwrap().property("label").unwrap().id;
        assert_eq!(table.forward(stored), Some(declared));
        assert_eq!(table.reverse(declared), Some(stored));
        // A name the step says nothing about is its own answer: the rewrite must not invent a destination for it.
        let untouched = ir.unit(thing).unwrap().property("title").unwrap().id;
        assert_eq!(table.forward(untouched), None);
        assert_eq!(table.reverse(untouched), None);
    }

    #[test]
    fn a_step_that_moves_nothing_is_still_a_step() {
        // The declaration with content: behaviour moved and identity did not, so the store may open and the
        // migration transaction will hold one record and no rewrites.
        let ir = definition(r#"[ { "from": "1.0.0", "to": "1.1.0" } ]"#);
        let table = walked(&ir);
        assert!(table.carries_nothing());
        assert_eq!(table.rewriting().count(), 0);
    }

    #[test]
    fn an_undeclared_pair_is_absent_rather_than_refused() {
        // The distinction the plan's §5 rule rests on: `Migrate` needs a declared step, and without one the caller
        // hears the store's version refusal (`UAR035`) instead of a lifecycle code claiming an alias problem.
        let ir = definition(ONE);
        assert!(AliasTable::walk(&ir, at("1.0.0"), at("1.2.0")).is_none());
        assert!(AliasTable::walk(&ir, at("1.1.0"), at("1.1.0")).is_none());
    }

    #[test]
    fn a_rename_of_a_name_still_declared_is_ambiguous() {
        let ir = definition(
            r#"[ { "from": "1.0.0", "to": "1.1.0", "renames": [ { "from": "thing.title", "to": "thing.label" } ] } ]"#,
        );
        let error = refused(&ir);
        assert_eq!(error.kind, Refusal::AliasAmbiguous);
        assert_eq!(error.kind.code(), code::LIF_ALIAS_AMBIGUOUS);
        assert!(error.diagnostic().to_string().contains("still declared"));
    }

    #[test]
    fn a_rename_crossing_from_one_kinds_shape_to_another_is_unsupported() {
        // `thing.label` renamed onto `holds`, a relation: two shapes, so the target is a different kind of concept
        // rather than the same one under a new name.
        let ir = definition(
            r#"[ { "from": "1.0.0", "to": "1.1.0", "renames": [ { "from": "thing.label", "to": "holds" } ] } ]"#,
        );
        let error = refused(&ir);
        assert_eq!(error.kind, Refusal::RenameUnsupported);
        assert_eq!(error.kind.code(), code::LIF_RENAME_UNSUPPORTED);
        assert!(
            error
                .diagnostic()
                .to_string()
                .contains("spelled as a property"),
            "{error}"
        );
    }

    #[test]
    fn a_unit_rename_is_out_of_this_build() {
        let ir = definition(
            r#"[ { "from": "1.0.0", "to": "1.1.0", "renames": [ { "from": "other", "to": "thing" } ] } ]"#,
        );
        let error = refused(&ir);
        assert_eq!(error.kind, Refusal::RenameUnsupported);
        assert!(
            error
                .diagnostic()
                .to_string()
                .contains("instance identities"),
            "{error}"
        );
    }

    #[test]
    fn a_property_cannot_move_between_units() {
        let ir = definition(
            r#"[ { "from": "1.0.0", "to": "1.1.0", "renames": [ { "from": "thing.caption", "to": "other.label" } ] } ]"#,
        );
        let error = refused(&ir);
        assert_eq!(error.kind, Refusal::RenameUnsupported);
        assert!(
            error
                .diagnostic()
                .to_string()
                .contains("its thing to other"),
            "{error}"
        );
    }

    #[test]
    fn a_name_moved_twice_in_one_step_is_ambiguous() {
        let ir = definition(
            r#"[ { "from": "1.0.0", "to": "1.1.0", "renames": [
                   { "from": "thing.caption", "to": "thing.label" },
                   { "from": "thing.caption", "to": "thing.title" } ] } ]"#,
        );
        let error = refused(&ir);
        assert_eq!(error.kind, Refusal::AliasAmbiguous);
        assert!(
            error.diagnostic().to_string().contains("renamed twice"),
            "{error}"
        );
    }

    #[test]
    fn two_renames_cannot_land_on_one_name() {
        let ir = definition(
            r#"[ { "from": "1.0.0", "to": "1.1.0", "renames": [
                   { "from": "thing.caption", "to": "thing.label" },
                   { "from": "thing.heading", "to": "thing.label" } ] } ]"#,
        );
        let error = refused(&ir);
        assert_eq!(error.kind, Refusal::AliasAmbiguous);
        assert!(
            error.diagnostic().to_string().contains("both land on"),
            "{error}"
        );
    }

    #[test]
    fn a_rename_onto_a_name_the_step_moves_again_is_ambiguous() {
        let ir = definition(
            r#"[ { "from": "1.0.0", "to": "1.1.0", "renames": [
                   { "from": "thing.caption", "to": "thing.label" },
                   { "from": "thing.label", "to": "thing.title" } ] } ]"#,
        );
        let error = refused(&ir);
        assert_eq!(error.kind, Refusal::AliasAmbiguous);
        assert!(
            error.diagnostic().to_string().contains("moves twice"),
            "{error}"
        );
    }

    #[test]
    fn a_walk_that_forks_is_ambiguous() {
        // A definition the compiler is glad of: every step joins a chain that arrives at 1.1.0, and no step is
        // duplicated. What makes it unusable is that a store at 1.0.0 has two declared ways out, one of which skips
        // a version the other passes through, so its history cannot be stated as one number.
        let ir = definition(
            r#"[ { "from": "1.0.0", "to": "1.0.5" },
                 { "from": "1.0.0", "to": "1.1.0", "renames": [ { "from": "thing.caption", "to": "thing.label" } ] },
                 { "from": "1.0.5", "to": "1.1.0" } ]"#,
        );
        let error = refused(&ir);
        assert_eq!(error.kind, Refusal::AliasAmbiguous);
        assert!(
            error
                .diagnostic()
                .to_string()
                .contains("two ways to arrive"),
            "{error}"
        );
    }

    #[test]
    fn a_presentation_rename_carries_no_cells_and_may_follow_its_view() {
        // The scope limit's other half: an element holds no facts, so renaming one rewrites nothing — and when the
        // step renames the view that owns it, the element's owner moves legitimately because the facts under it are
        // derived either way.
        let ir = definition(
            r#"[ { "from": "1.0.0", "to": "1.1.0", "renames": [
                   { "from": "shelf", "to": "card" },
                   { "from": "shelf.head", "to": "card.head" } ] } ]"#,
        );
        let table = walked(&ir);
        assert_eq!(table.renames().len(), 2);
        assert_eq!(
            table.rewriting().count(),
            0,
            "a view and an element hold no state to move"
        );
        for rename in table.renames() {
            assert!(!rename.stores_state(), "{rename:?}");
        }
    }
}
