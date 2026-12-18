//! What the definition authorises a store to hold — the check the bytes alone cannot make.
//!
//! # The accident this catches
//!
//! The rest of the memory engine is deliberately definition-blind. Values are self-describing, records carry
//! fingerprints, and so recovery can read a journal, verify every checksum and rebuild a graph without having
//! the slightest idea what the application was. That is what makes a store *readable* after its definition
//! moved — including by `uar memory`, which has to be able to report on exactly such a directory.
//!
//! It is also, on its own, not enough. A journal replayed byte-for-byte faithfully can still produce a state
//! the current definition forbids, and three accidents do that routinely:
//!
//! | accident | the code | why bytes cannot catch it |
//! |---|---|---|
//! | a property was renamed or deleted, and the old symbol is still in the log | [`Kind::FieldUndeclared`] | the record parses; only the definition knows the name is gone |
//! | a property became `derived`, and the log still carries values for it | [`Kind::DerivedStored`] | the value is well-typed; the *storage* is the contradiction |
//! | a property's type narrowed (`text(80)` → `text(32)`, `decimal(4)` → `decimal(2)`) | [`Kind::TypeRefused`] | the encoding round-trips; only the declaration says it no longer fits |
//!
//! Each of those produces a graph that *works* until the day a read returns a value no rule was written for.
//! Refusing at open moves the failure from then to now, which is the only moment a person is available to
//! decide between migrating the state and discarding it.
//!
//! # Why this is a separate check and not part of `Store::open`
//!
//! [`Store::open`](crate::memory::Store::open) recovers a state; this module decides whether *this definition*
//! may use it. The two are split because the second question needs an argument the first does not, and because
//! an audit that refuses to read a store it cannot describe is useless precisely when a store has been damaged
//! by a migration. The caller that holds both halves — the CLI, and the Lifecycle Engine once it owns startup —
//! calls [`Store::check_against`](crate::memory::Store::check_against) and refuses to run on its owner's behalf.
//!
//! # What is deliberately *not* checked
//!
//! A required property that no instance carries. That is a write-time rule, and a state sitting between two
//! schema versions has missing cells by definition: refusing to open it would turn every migration into
//! destroying the data the migration needs to read. The store checks what *is* stored, never what is not.

use std::collections::HashMap;

use crate::definition::ir::ApplicationIr;
use crate::diagnostic::Loc;
use crate::identity::SymbolId;
use crate::memory::error::{Error, Kind};
use crate::memory::graph::Graph;
use crate::value::{Type, Value};

/// One declared cell, with enough of the definition around it to say so in words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Declared {
    /// The unit or relation the property was declared on. A cell stored under a field that belongs to a
    /// different owner is the same accident as an undeclared one, and is reported as such.
    pub owner: SymbolId,
    /// The owner's declaration path, so a report can name it without the IR in hand.
    pub owner_path: Box<str>,
    /// The property's declaration path.
    pub path: Box<str>,
    pub type_: Type,
    /// A derived property has no storage: writing one would make a cached answer a fact.
    pub derived: bool,
}

/// The set of identities this definition permits a state to hold.
#[derive(Clone, Debug, Default)]
pub struct Schema {
    units: HashMap<SymbolId, Box<str>>,
    relations: HashMap<SymbolId, Box<str>>,
    fields: HashMap<SymbolId, Declared>,
}

impl Schema {
    /// Read the declaration set out of a compiled definition.
    pub fn of(ir: &ApplicationIr) -> Self {
        let mut schema = Schema::default();
        for unit in &ir.units {
            schema.units.insert(unit.id, unit.name.clone());
            for property in &unit.properties {
                schema.fields.insert(
                    property.id,
                    Declared {
                        owner: unit.id,
                        owner_path: ir.symbol_path(unit.id).into(),
                        path: ir.symbol_path(property.id).into(),
                        type_: property.type_.clone(),
                        derived: property.is_derived(),
                    },
                );
            }
        }
        for relation in &ir.relations {
            schema.relations.insert(relation.id, relation.name.clone());
            for attribute in &relation.attributes {
                schema.fields.insert(
                    attribute.id,
                    Declared {
                        owner: relation.id,
                        owner_path: ir.symbol_path(relation.id).into(),
                        path: ir.symbol_path(attribute.id).into(),
                        type_: attribute.type_.clone(),
                        derived: attribute.is_derived(),
                    },
                );
            }
        }
        schema
    }

    /// Whether this definition declares `unit`.
    pub fn declares_unit(&self, unit: SymbolId) -> bool {
        self.units.contains_key(&unit)
    }

    /// Whether this definition declares `relation`.
    pub fn declares_relation(&self, relation: SymbolId) -> bool {
        self.relations.contains_key(&relation)
    }

    /// The declaration behind one field identity, if there is one.
    pub fn field(&self, field: SymbolId) -> Option<&Declared> {
        self.fields.get(&field)
    }

    /// The declared name of a unit or relation, whichever this identity is.
    ///
    /// A cell is named by its full path because two units can declare the same property; a set has no such
    /// ambiguity, and a report that printed `#7f3a…` where the definition says `wishlist` made the sentence
    /// about a moved fact unreadable for the one thing it has to be readable for.
    pub fn concept(&self, id: SymbolId) -> Option<&str> {
        self.units
            .get(&id)
            .or_else(|| self.relations.get(&id))
            .map(Box::as_ref)
    }

    /// Refuse the first way this state holds more than the definition authorises.
    ///
    /// Instances and edges are checked before cells, because a state full of undeclared fields is usually one
    /// undeclared concept away from being a different application's directory, and the cheaper, broader claim
    /// is the one worth reading first.
    pub fn check(&self, graph: &Graph) -> Result<(), Error> {
        for (unit, _) in graph.listed_units() {
            if !self.declares_unit(unit) {
                return Err(undeclared("unit", unit));
            }
        }
        for (relation, _) in graph.listed_relations() {
            if !self.declares_relation(relation) {
                return Err(undeclared("relation", relation));
            }
        }
        for (obj, field, value) in graph.listed_cells() {
            self.authorised(field, value)?;
            if let Some(declared) = self.field(field) {
                if declared.owner != obj.unit {
                    return Err(declared.misplaced("instance", &self.owner_name(obj.unit)));
                }
            }
        }
        for (relation, _, _, field, value) in graph.listed_edge_cells() {
            self.authorised(field, value)?;
            if let Some(declared) = self.field(field) {
                if declared.owner != relation {
                    return Err(declared.misplaced(
                        "relation",
                        self.relations
                            .get(&relation)
                            .map(Box::as_ref)
                            .unwrap_or("?"),
                    ));
                }
            }
        }
        Ok(())
    }

    fn owner_name(&self, unit: SymbolId) -> String {
        self.units
            .get(&unit)
            .map(|name| name.to_string())
            .unwrap_or_else(|| format!("{:x}", unit))
    }

    /// One cell against its declaration: declared, not derived, and of a type that still fits.
    fn authorised(&self, field: SymbolId, value: &Value) -> Result<(), Error> {
        let Some(declared) = self.field(field) else {
            return Err(undeclared("property", field));
        };
        if declared.derived {
            return Err(Error::new(
                Kind::DerivedStored,
                Loc::field(["state", "cell"]),
                "schema",
                format!(
                    "'{}' is derived, so it has no storage, and the state holds a value for it: a cached \
                     answer has become a fact",
                    declared.path
                ),
            ));
        }
        if !declared.type_.assigns(value) {
            return Err(Error::new(
                Kind::TypeRefused,
                Loc::field(["state", "cell"]),
                "schema",
                format!(
                    "the state holds {} in '{}', which is declared {}",
                    value.tag().label(),
                    declared.path,
                    declared.type_.label()
                ),
            ));
        }
        Ok(())
    }
}

impl Declared {
    /// The field is declared, but not on the thing holding it.
    fn misplaced(&self, kind: &str, owner_name: &str) -> Error {
        Error::new(
            Kind::FieldUndeclared,
            Loc::field(["state", "cell"]),
            "schema",
            format!(
                "'{}' is declared on {}, and the state stores it on the {kind} '{owner_name}'",
                self.path, self.owner_path,
            ),
        )
    }
}

fn undeclared(what: &str, id: SymbolId) -> Error {
    Error::new(
        Kind::FieldUndeclared,
        Loc::field(["state", "cell"]),
        "schema",
        format!(
            "the state holds {what} {:x}, which this definition does not declare: the schema changed under \
             the store, or the directory belongs to another application",
            id
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::execution::Host;
    use crate::identity::fingerprint;

    fn unit(name: &str) -> SymbolId {
        fingerprint(name)
    }

    fn property(unit: &str, name: &str) -> SymbolId {
        fingerprint(&format!("{unit}.prop.{name}"))
    }

    fn relation(unit: &str, name: &str) -> SymbolId {
        fingerprint(&format!("{unit}.rel.{name}"))
    }

    fn attribute(unit: &str, relation: &str, name: &str) -> SymbolId {
        fingerprint(&format!("{unit}.rel.{relation}.prop.{name}"))
    }

    /// A schema written by hand rather than compiled: the checks below are about what a schema refuses, and
    /// building one through the whole front end would make every test depend on the parser agreeing first.
    fn shop() -> Schema {
        let mut schema = Schema::default();
        schema
            .units
            .insert(unit("shop.unit.product"), "product".into());
        schema
            .units
            .insert(unit("shop.unit.customer"), "customer".into());
        schema
            .relations
            .insert(relation("shop.unit", "wishlist"), "wishlist".into());
        for (name, type_, derived) in [
            ("sku", Type::text(Some(32)), false),
            ("price", Type::decimal(2), false),
            ("name", Type::text(Some(80)), false),
            ("available", Type::Int, true),
        ] {
            schema.fields.insert(
                property("shop.unit", name),
                Declared {
                    owner: unit("shop.unit.product"),
                    owner_path: "shop.unit.product".into(),
                    path: format!("shop.unit.product.prop.{name}").into(),
                    type_,
                    derived,
                },
            );
        }
        schema.fields.insert(
            attribute("shop.unit", "wishlist", "rank"),
            Declared {
                owner: relation("shop.unit", "wishlist"),
                owner_path: "shop.rel.wishlist".into(),
                path: "shop.rel.wishlist.prop.rank".into(),
                type_: Type::Int,
                derived: false,
            },
        );
        schema
    }

    #[test]
    fn a_state_the_definition_declares_is_accepted_silently() {
        let mut graph = Graph::new();
        let mug = graph.create(unit("shop.unit.product"));
        let ann = graph.create(unit("shop.unit.customer"));
        graph.write(mug, property("shop.unit", "sku"), Value::text("MUG-1"));
        graph.write(mug, property("shop.unit", "price"), Value::decimal(999, 2));
        graph.connect(relation("shop.unit", "wishlist"), ann, mug);
        graph.write_edge(
            relation("shop.unit", "wishlist"),
            ann,
            mug,
            attribute("shop.unit", "wishlist", "rank"),
            Value::Int(1),
        );
        shop().check(&graph).expect("every cell is declared");
    }

    #[test]
    fn a_field_the_definition_no_longer_declares_refuses_the_whole_store() {
        let mut graph = Graph::new();
        let mug = graph.create(unit("shop.unit.product"));
        graph.write(mug, property("shop.unit", "colour"), Value::text("blue"));
        let error = shop()
            .check(&graph)
            .expect_err("a renamed property is not a rename of the state");
        assert_eq!(error.kind, Kind::FieldUndeclared);
        assert_eq!(
            error.kind.code(),
            crate::diagnostic::code::MEM_FIELD_UNDECLARED
        );
        assert!(error.detail.contains("does not declare"), "{error}");
    }

    #[test]
    fn a_value_that_stopped_fitting_its_declaration_is_refused_by_the_declaration() {
        let mut graph = Graph::new();
        let mug = graph.create(unit("shop.unit.product"));
        // Text where an int is declared: the encoding round-trips, so only the schema can notice.
        graph.write(
            mug,
            property("shop.unit", "price"),
            Value::text("nine ninety-nine"),
        );
        let error = shop()
            .check(&graph)
            .expect_err("the store is not the place to decide a type still fits");
        assert_eq!(error.kind, Kind::TypeRefused);
        let detail = error.detail;
        assert!(
            detail.contains("text") && detail.contains("decimal(2)"),
            "{detail}"
        );
        assert!(detail.contains("shop.unit.product.prop.price"), "{detail}");
    }

    #[test]
    fn a_derived_property_that_was_stored_is_refused_rather_than_believed() {
        let mut graph = Graph::new();
        let mug = graph.create(unit("shop.unit.product"));
        graph.write(mug, property("shop.unit", "available"), Value::Int(4));
        let error = shop().check(&graph).expect_err(
            "a cached answer in the authoritative state is the bug this exists to catch",
        );
        assert_eq!(error.kind, Kind::DerivedStored);
        assert!(error.detail.contains("no storage"), "{error}");
        assert!(
            error.kind.is_caller_fault(),
            "the remedy is a migration, not a repair"
        );
    }

    #[test]
    fn a_field_declared_on_another_concept_does_not_become_legal_by_being_written_here() {
        let mut graph = Graph::new();
        let mug = graph.create(unit("shop.unit.customer"));
        // `sku` is a product property. The identity is declared, the placement is not.
        graph.write(mug, property("shop.unit", "sku"), Value::text("ANN-1"));
        let error = shop()
            .check(&graph)
            .expect_err("one unit's property cannot live on another");
        assert_eq!(error.kind, Kind::FieldUndeclared);
        assert!(error.detail.contains("declared on"), "{error}");
    }

    #[test]
    fn an_edge_attribute_is_checked_against_the_relation_and_not_against_nothing() {
        let mut graph = Graph::new();
        let mug = graph.create(unit("shop.unit.product"));
        let ann = graph.create(unit("shop.unit.customer"));
        graph.connect(relation("shop.unit", "wishlist"), ann, mug);
        graph.write_edge(
            relation("shop.unit", "wishlist"),
            ann,
            mug,
            attribute("shop.unit", "wishlist", "rank"),
            Value::text("first"),
        );
        let error = shop()
            .check(&graph)
            .expect_err("an edge carries a typed value too");
        assert_eq!(error.kind, Kind::TypeRefused, "{error}");
    }

    #[test]
    fn a_concept_the_definition_does_not_have_is_found_before_its_cells_are() {
        let mut graph = Graph::new();
        graph.create(unit("shop.unit.warehouse"));
        let error = shop()
            .check(&graph)
            .expect_err("the state holds a unit nobody declared");
        assert_eq!(error.kind, Kind::FieldUndeclared);
        assert!(error.detail.contains("unit"), "{error}");

        let mut graph = Graph::new();
        let mug = graph.create(unit("shop.unit.product"));
        let ann = graph.create(unit("shop.unit.customer"));
        graph.connect(relation("shop.unit", "bought"), ann, mug);
        let error = shop()
            .check(&graph)
            .expect_err("and the same for a relation");
        assert!(error.detail.contains("relation"), "{error}");
    }

    #[test]
    fn a_set_is_named_by_its_declaration_so_a_report_can_be_read() {
        // A transaction report says which facts moved. For a cell that is a declaration path; for a unit or a
        // relation there is no path to disambiguate, and printing the identity instead of the declared name put
        // a hex number in the one sentence a person has to act on.
        let schema = shop();
        assert_eq!(schema.concept(unit("shop.unit.product")), Some("product"));
        assert_eq!(
            schema.concept(relation("shop.unit", "wishlist")),
            Some("wishlist"),
            "a relation is a concept too, and its cells are not"
        );
        assert_eq!(
            schema.concept(property("shop.unit", "sku")),
            None,
            "a property is named by its full path, which is not what this returns"
        );
        assert_eq!(
            schema.concept(unit("shop.unit.warehouse")),
            None,
            "an identity the definition does not have stays unknown rather than becoming a guess"
        );
        assert_eq!(
            schema
                .field(property("shop.unit", "sku"))
                .map(|declared| declared.path.as_ref()),
            Some("shop.unit.product.prop.sku"),
            "and the two lookups answer different questions"
        );
    }

    #[test]
    fn an_empty_state_authorises_itself_against_any_definition() {
        // A brand-new store has nothing to contradict the definition. Refusing it would make initializing a
        // state depend on the state having content first.
        shop()
            .check(&Graph::new())
            .expect("nothing stored, nothing forbidden");
    }
}
