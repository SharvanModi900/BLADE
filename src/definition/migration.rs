//! Declared migrations: how a definition says its state moves from one version to the next.
//!
//! # The problem this states
//!
//! Identity is a fingerprint of a declaration path ([`crate::identity::fingerprint`]), which is what lets a
//! journal name a cell without naming a table row. The price is that a rename is not cosmetic: `product.stock` →
//! `product.stock_on_hand` mints a new [`SymbolId`], and every stored cell under the old one now names a concept
//! this version does not declare. The Memory Engine reports that as
//! [`UAR035`](crate::diagnostic::code::MEM_VERSION_MISMATCH) and stops, which is correct behaviour for an
//! undeclared change and a dead end for a declared one.
//!
//! This module is the declaration. An author states the step — which version it starts at, which it arrives at,
//! and which names moved — and the [Lifecycle Engine](crate::lifecycle) is then allowed to carry the facts across
//! it. Nothing here decides whether a step is *possible*; that is [`crate::lifecycle::alias`]'s judgement, made
//! against the state that has to be moved.
//!
//! # Why the declaration is in the document
//!
//! A migration file beside the application, or a flag on the command line, would put the meaning of stored bytes
//! outside the thing that produced them. Two builds of the same definition would then disagree about what a cell
//! holds, which is the failure the whole identity design exists to prevent. So the step is compiled with the
//! application: an image carries its migrations because an image carries the application, and a store is only
//! ever migrated by a build that declares that exact step.
//!
//! # What a rename may say
//!
//! | kind | spelled | effect on state |
//!|---|---|---|
//!| property | `product.stock` | every instance's cell moves to the new field |
//!| relation attribute | `contains.quantity` | every edge's annotation moves |
//!| view | `catalog` | none: a view holds no facts |
//!| element | `catalog.title` | none: an element holds no facts |
//!
//! A unit rename is deliberately absent. [`ObjId`](crate::identity::ObjId) embeds the unit's symbol, so renaming a
//! unit would mean minting a new identity for every instance and keeping a mapping — a different design of
//! instance identity, not a smaller migration. A relation rename is refused for the same kind of reason: stored
//! edges are keyed by the relation symbol. Both report
//! [`UAR082`](crate::diagnostic::code::LIF_RENAME_UNSUPPORTED) from the alias table rather than being silently
//! dropped here, because an author who wrote one needs to be told that the step will not run, not shown a
//! migration that quietly ignores it.
//!
//! # What a rename cannot say
//!
//! A change of type is not a rename. `decimal(2)` → `int` is lossy for some values and UAR refuses silent
//! coercion everywhere else ([`SCALE_EXCEEDED`](crate::diagnostic::code::SCALE_EXCEEDED),
//! [`MEM_TYPE_REFUSED`](crate::diagnostic::code::MEM_TYPE_REFUSED) are the precedents). Carrying a value into a
//! different type needs a conversion the author supplies, which needs an expression per rename, which is bodies —
//! so it is a later milestone's work rather than this module's.

use crate::identity::{AppVersion, Kind, SymbolId};

/// What an author calls a concept of this kind, so that a refusal reads like the document rather than like a
/// canonical path. [`Kind::as_str`] gives the path's word (`prop`, `attr`), which is right inside an identity and
/// wrong in a sentence.
pub fn concept(kind: Kind) -> &'static str {
    match kind {
        Kind::Unit => "unit",
        Kind::Property => "property",
        Kind::Relation => "relation",
        Kind::Attribute => "attribute",
        Kind::View => "view",
        Kind::Element => "element",
        _ => "concept",
    }
}

/// One concept that keeps its facts and changes its name.
///
/// Both sides are identities built from the *same* kind's canonical path, which is what makes a rename a move
/// rather than a delete-and-create: the concept on each side is spelled the way the definition spells it, and only
/// the name differs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Rename {
    pub kind: Kind,
    /// The name the state holds the fact under.
    pub from: SymbolId,
    /// The name this version declares.
    pub to: SymbolId,
}

impl Rename {
    /// Whether moving this concept moves a stored fact. A view or an element names presentation, and presentation
    /// is derived from state rather than kept in it, so its rename rewrites nothing.
    pub fn stores_state(self) -> bool {
        matches!(self.kind, Kind::Property | Kind::Attribute)
    }

    /// Whether this build can carry state along this rename at all, before anything about the state is consulted.
    /// A unit or a relation rename is the scope limit the module doc argues for; the alias table says why to the
    /// author, and refuses.
    pub fn carriable(self) -> bool {
        !matches!(self.kind, Kind::Unit | Kind::Relation)
    }
}

/// One declared step from one schema version to the next.
///
/// `renames` may be empty. That is a declaration with content: it states that the two versions differ in
/// behaviour alone, which is precisely what entitles an old store to open against the new definition instead of
/// being refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Migration {
    pub from: AppVersion,
    pub to: AppVersion,
    pub renames: Vec<Rename>,
}

impl Migration {
    /// Whether this step is the one a store at `from` needs in order to reach `to`.
    pub fn reaches(&self, from: AppVersion, to: AppVersion) -> bool {
        self.from == from && self.to == to
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::fingerprint;

    fn rename(kind: Kind, name: &str) -> Rename {
        Rename {
            kind,
            from: fingerprint(name),
            to: fingerprint(&format!("{name}.renamed")),
        }
    }

    #[test]
    fn only_a_field_rename_rewrites_state() {
        // The table in the module doc, as a check: presentation renames are declarations that move no cell, and
        // a rewrite pass that treated them as state would invent records for facts that were never stored.
        assert!(rename(Kind::Property, "shop.prop.stock").stores_state());
        assert!(rename(Kind::Attribute, "shop.attr.line").stores_state());
        assert!(!rename(Kind::View, "shop.view.catalog").stores_state());
        assert!(!rename(Kind::Element, "shop.element.catalog.title").stores_state());
    }

    #[test]
    fn a_unit_or_relation_rename_is_out_of_scope() {
        for kind in [Kind::Unit, Kind::Relation] {
            assert!(
                !rename(kind, "shop.unit.product").carriable(),
                "{kind:?} renames would orphan instances or edges"
            );
        }
        for kind in [Kind::Property, Kind::Attribute, Kind::View, Kind::Element] {
            assert!(rename(kind, "x").carriable(), "{kind:?} is in scope");
        }
    }

    #[test]
    fn a_step_is_judged_by_both_versions() {
        let at = |text: &str| AppVersion::parse(text).unwrap();
        let step = Migration {
            from: at("1.0.0"),
            to: at("1.1.0"),
            renames: Vec::new(),
        };
        assert!(step.reaches(at("1.0.0"), at("1.1.0")));
        // A step is one edge of a chain, never a shortcut: 1.0.0 → 1.1.0 does not answer for 1.0.0 → 1.2.0.
        assert!(!step.reaches(at("1.0.0"), at("1.2.0")));
        assert!(!step.reaches(at("1.1.0"), at("1.1.0")));
    }

    #[test]
    fn a_concept_is_named_as_the_author_names_it() {
        assert_eq!(concept(Kind::Property), "property");
        assert_eq!(concept(Kind::Attribute), "attribute");
        // A kind this module never resolves a rename to still gets a word rather than a panic.
        assert_eq!(concept(Kind::Operation), "concept");
    }
}
