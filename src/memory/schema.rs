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
//!
//! The same module *carries* [`Declared::unique`] but never acts on it here. This check runs at open, over
//! state nobody is trying to change, and its verdict is that the whole directory is unusable. A uniqueness
//! clash is the opposite event — a refusal of one write set, which the caller can amend — so it belongs to
//! [`Indexes::clash`](crate::memory::Indexes::clash) and to the transaction that is asking. What this module
//! owns is the one fact that scan needs: which field identities the definition declared unique.
//!
//! # Checking a write set rather than a state
//!
//! [`Schema::check`] is asked of a state that already exists, and its verdict can only be that the whole directory
//! is unusable. Most violations arrive the other way round: as records a caller is about to append.
//! [`Schema::check_staged`] asks the same cell questions of that write set while the records are still amendable,
//! so a caller is refused at the commit that would have made the violation durable instead of meeting it at the
//! next open. The two checks are deliberately worded identically for that reason: one violation should read as
//! one sentence whichever boundary noticed it.
//!
//! What stays at the state boundary is everything a write set cannot answer on its own — whether a *concept* is
//! declared, whether uniqueness now holds over all live rows. Those need the whole graph, and the graph a staged
//! set lands in is being decided by the same commit.

use std::collections::HashMap;

use crate::definition::ir::{ApplicationIr, Cardinality};
use crate::diagnostic::Loc;
use crate::identity::{ObjId, SymbolId};
use crate::memory::error::{Error, Kind};
use crate::memory::graph::Graph;
use crate::memory::record::{Record, Scope};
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
    /// Whether the definition declared exactly one live instance to hold a given value of this property.
    ///
    /// Only unit properties can carry this. A relationship attribute is a cell on an edge, and an edge has no
    /// identity whose erasure would release the value, so the compiler refuses the declaration
    /// ([`PROPERTY_UNIQUE_UNSUPPORTED`](crate::diagnostic::code::PROPERTY_UNIQUE_UNSUPPORTED)) rather than
    /// letting a store hold a promise nothing enforces — which is why [`Schema::of`] records `false` for an
    /// attribute instead of copying the flag and leaving it unkept.
    pub unique: bool,
}

/// One declared relationship, with enough around it to validate edges against endpoints and cardinality.
#[derive(Clone, Debug)]
pub struct DeclaredRelation {
    /// The relation's declaration path, so a report can name it.
    pub name: Box<str>,
    /// The declared source unit's identity.
    pub from_unit: SymbolId,
    /// The declared target unit's identity.
    pub to_unit: SymbolId,
    /// The declared cardinality, used to validate that no endpoint exceeds the fan-out the definition permits.
    pub cardinality: Cardinality,
}

/// The set of identities this definition permits a state to hold.
#[derive(Clone, Debug, Default)]
pub struct Schema {
    units: HashMap<SymbolId, Box<str>>,
    relations: HashMap<SymbolId, DeclaredRelation>,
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
                        unique: property.unique,
                    },
                );
            }
        }
        for relation in &ir.relations {
            schema.relations.insert(
                relation.id,
                DeclaredRelation {
                    name: relation.name.clone(),
                    from_unit: relation.from,
                    to_unit: relation.to,
                    cardinality: relation.cardinality,
                },
            );
            for attribute in &relation.attributes {
                schema.fields.insert(
                    attribute.id,
                    Declared {
                        owner: relation.id,
                        owner_path: ir.symbol_path(relation.id).into(),
                        path: ir.symbol_path(attribute.id).into(),
                        type_: attribute.type_.clone(),
                        derived: attribute.is_derived(),
                        // Unreachable as `true`: the compiler refuses a unique relationship attribute.
                        unique: false,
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

    /// The full declaration behind one relation identity, if there is one.
    pub fn relation(&self, relation: SymbolId) -> Option<&DeclaredRelation> {
        self.relations.get(&relation)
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
        if let Some(name) = self.units.get(&id) {
            Some(name.as_ref())
        } else {
            self.relations.get(&id).map(|r| r.name.as_ref())
        }
    }

    /// Whether this definition declares `field` unique.
    ///
    /// A field the definition does not know is not unique: nothing may be refused for a declaration that
    /// does not exist, and undeclared fields are [`Schema::check`]'s business, not this one's.
    pub fn is_unique(&self, field: SymbolId) -> bool {
        self.fields.get(&field).is_some_and(|d| d.unique)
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
        for (relation, edges) in graph.listed_relations() {
            let Some(declared) = self.relation(relation) else {
                return Err(undeclared("relation", relation));
            };
            self.check_edges(declared, &edges)?;
        }
        for (obj, field, value) in graph.listed_cells() {
            let declared = self.authorised(field, value)?;
            if declared.owner != obj.unit {
                return Err(declared.misplaced("instance", &self.owner_name(obj.unit)));
            }
        }
        for (relation, _, _, field, value) in graph.listed_edge_cells() {
            let declared = self.authorised(field, value)?;
            if declared.owner != relation {
                return Err(declared.misplaced("relation", &self.relation_name(relation)));
            }
        }
        Ok(())
    }

    /// Validate one relation's edges against the declaration's endpoint units and cardinality.
    fn check_edges(
        &self,
        declared: &DeclaredRelation,
        edges: &[(ObjId, ObjId)],
    ) -> Result<(), Error> {
        let unique_from = matches!(
            declared.cardinality,
            Cardinality::OneToOne | Cardinality::ManyToOne
        );
        let unique_to = matches!(
            declared.cardinality,
            Cardinality::OneToOne | Cardinality::OneToMany
        );
        let mut from_seen: HashMap<ObjId, ()> = HashMap::new();
        let mut to_seen: HashMap<ObjId, ()> = HashMap::new();
        for (from, to) in edges {
            if from.unit != declared.from_unit {
                return Err(Error::new(
                    Kind::Dangling,
                    Loc::field(["state", "edge"]),
                    "schema",
                    format!(
                        "'{}' is declared from '{}' to '{}', but an edge starts on unit {:x}",
                        declared.name,
                        self.owner_name(declared.from_unit),
                        self.owner_name(declared.to_unit),
                        from.unit,
                    ),
                ));
            }
            if to.unit != declared.to_unit {
                return Err(Error::new(
                    Kind::Dangling,
                    Loc::field(["state", "edge"]),
                    "schema",
                    format!(
                        "'{}' is declared from '{}' to '{}', but an edge ends on unit {:x}",
                        declared.name,
                        self.owner_name(declared.from_unit),
                        self.owner_name(declared.to_unit),
                        to.unit,
                    ),
                ));
            }
            if unique_from {
                if from_seen.contains_key(from) {
                    return Err(Error::new(
                        Kind::Dangling,
                        Loc::field(["state", "edge"]),
                        "schema",
                        format!(
                            "'{}' declares {}, so one source may hold at most one edge",
                            declared.name,
                            declared.cardinality.as_str(),
                        ),
                    ));
                }
                from_seen.insert(*from, ());
            }
            if unique_to {
                if to_seen.contains_key(to) {
                    return Err(Error::new(
                        Kind::Dangling,
                        Loc::field(["state", "edge"]),
                        "schema",
                        format!(
                            "'{}' declares {}, so one target may hold at most one edge",
                            declared.name,
                            declared.cardinality.as_str(),
                        ),
                    ));
                }
                to_seen.insert(*to, ());
            }
        }
        Ok(())
    }

    /// Refuse the first staged write this definition does not authorise.
    ///
    /// The cell questions of [`check`](Schema::check) — is the field declared, is it stored although derived, does
    /// the value still fit, is it on the thing that declares it — asked of the records awaiting a commit. A write
    /// set is checked record by record and in the order it will be written, which is the order the log will hold.
    ///
    /// The sentences are the ones [`check`](Schema::check) reports, unchanged, including their subject: a staged
    /// record has already moved the handle's working half, so "the state holds" is true of the state this commit
    /// is proposing to make durable. One violation therefore reads the same whether the commit or the next opening
    /// is the one that refuses it, and only the boundary differs — which is the difference a caller acts on.
    ///
    /// Two absences are the design and not an oversight:
    ///
    /// * [`Record::Unset`] is never refused. Removing a cell cannot contradict a declaration — the check is about
    ///   what a state would *hold* — and a rename migration stages the removal of a symbol the new definition no
    ///   longer names, so refusing one would make every declared migration uncommittable.
    /// * Units, relations and uniqueness are not consulted. Whether a concept is declared is a fact about the
    ///   whole state, decided at open by [`check`](Schema::check), and whether a unique value now has two holders
    ///   needs the graph the write set lands in — which is
    ///   [`Indexes::clash`](crate::memory::Indexes::clash)'s question, asked by the same commit a moment later and
    ///   against the working graph rather than against these records.
    pub fn check_staged(&self, records: &[Record]) -> Result<(), Error> {
        for record in records {
            // Everything else carries no value: an identity, an edge, a key or a version step.
            let Record::Set { scope, value } = record else {
                continue;
            };
            let declared = self.authorised(scope.field(), value)?;
            match scope {
                Scope::Instance { obj, .. } if declared.owner != obj.unit => {
                    return Err(declared.misplaced("instance", &self.owner_name(obj.unit)));
                }
                Scope::Edge { relation, .. } if declared.owner != *relation => {
                    return Err(declared.misplaced("relation", &self.relation_name(*relation)));
                }
                _ => {}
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

    /// The name a misplaced attribute or a bad edge is reported against, hex for a relation this definition does not have.
    fn relation_name(&self, relation: SymbolId) -> String {
        self.relations
            .get(&relation)
            .map(|r| r.name.to_string())
            .unwrap_or_else(|| format!("{:x}", relation))
    }

    /// One cell against its declaration: declared, not derived, and of a type that still fits.
    ///
    /// Hands the declaration back rather than nothing, because both callers then compare its owner against
    /// whatever is carrying the cell — the fourth accident, and the one the value alone cannot show.
    fn authorised(&self, field: SymbolId, value: &Value) -> Result<&Declared, Error> {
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
        Ok(declared)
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
    use crate::identity::{AppVersion, fingerprint};
    use crate::memory::Indexes;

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
        schema.relations.insert(
            relation("shop.unit", "wishlist"),
            DeclaredRelation {
                name: "wishlist".into(),
                from_unit: unit("shop.unit.customer"),
                to_unit: unit("shop.unit.product"),
                cardinality: Cardinality::ManyToMany,
            },
        );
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
                    // `sku` is the one unique declaration, matching the example definition this mirrors.
                    unique: name == "sku",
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
                unique: false,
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

    /// Two instances, minted by a real graph so the identities are ones a store would have handed out. A write
    /// set is checked without a graph — that is the whole point of asking it before the append — so the rows are
    /// only ever needed to carry a cell.
    fn rows() -> (ObjId, ObjId) {
        let mut graph = Graph::new();
        (
            graph.create(unit("shop.unit.product")),
            graph.create(unit("shop.unit.customer")),
        )
    }

    /// One product's cell, addressed the way a record addresses it.
    fn on_product(obj: ObjId, name: &str) -> Scope {
        Scope::Instance {
            obj,
            field: property("shop.unit", name),
        }
    }

    /// One wishlist edge's attribute.
    fn on_wishlist(from: ObjId, to: ObjId, name: &str) -> Scope {
        Scope::Edge {
            relation: relation("shop.unit", "wishlist"),
            from,
            to,
            field: attribute("shop.unit", "wishlist", name),
        }
    }

    #[test]
    fn a_write_set_the_definition_declares_is_accepted_before_anything_is_appended() {
        let (mug, ann) = rows();
        shop()
            .check_staged(&[
                Record::create(mug),
                Record::link(relation("shop.unit", "wishlist"), ann, mug),
                Record::set(on_product(mug, "sku"), Value::text("MUG-1")),
                Record::set(on_product(mug, "price"), Value::decimal(999, 2)),
                Record::set(on_wishlist(ann, mug, "rank"), Value::Int(1)),
            ])
            .expect("every cell is one the definition permits");
    }

    #[test]
    fn a_staged_property_the_definition_no_longer_declares_is_refused_instead_of_journalled() {
        // The accident from the audit: the record encodes, round-trips and folds, so the log accepted it and the
        // next open is where the contradiction surfaced.
        let (mug, _) = rows();
        let error = shop()
            .check_staged(&[Record::set(
                Scope::Instance {
                    obj: mug,
                    field: property("shop.unit", "colour"),
                },
                Value::text("blue"),
            )])
            .expect_err("`colour` is not a property of product");
        assert_eq!(error.kind, Kind::FieldUndeclared);
        assert_eq!(
            error.kind.code(),
            crate::diagnostic::code::MEM_FIELD_UNDECLARED
        );
        assert_eq!(error.site, "schema");
        assert!(error.detail.contains("does not declare"), "{error}");
    }

    #[test]
    fn a_staged_derived_property_is_refused_rather_than_made_durable() {
        let (mug, _) = rows();
        let error = shop()
            .check_staged(&[Record::set(on_product(mug, "available"), Value::Int(4))])
            .expect_err("a cached answer in the log becomes a fact the next read believes");
        assert_eq!(error.kind, Kind::DerivedStored);
        assert_eq!(
            error.kind.code(),
            crate::diagnostic::code::MEM_DERIVED_STORED
        );
        assert!(
            error.kind.is_caller_fault(),
            "the caller can amend the write set"
        );
        assert!(error.detail.contains("no storage"), "{error}");
    }

    #[test]
    fn a_staged_value_that_does_not_fit_is_refused_by_the_declaration() {
        let (mug, _) = rows();
        let error = shop()
            .check_staged(&[Record::set(
                on_product(mug, "price"),
                Value::text("nine ninety-nine"),
            )])
            .expect_err("the encoding round-trips, so only the schema can notice");
        assert_eq!(error.kind, Kind::TypeRefused);
        assert_eq!(error.kind.code(), crate::diagnostic::code::MEM_TYPE_REFUSED);
        let detail = error.detail;
        assert!(
            detail.contains("text") && detail.contains("decimal(2)"),
            "{detail}"
        );
        assert!(detail.contains("shop.unit.product.prop.price"), "{detail}");
    }

    #[test]
    fn a_staged_property_of_one_concept_does_not_become_legal_on_another() {
        let (_, ann) = rows();
        // `sku` is declared, well-typed and unique. The placement is the violation.
        let error = shop()
            .check_staged(&[Record::set(on_product(ann, "sku"), Value::text("ANN-1"))])
            .expect_err("a customer holds no product's sku");
        assert_eq!(error.kind, Kind::FieldUndeclared);
        assert!(error.detail.contains("declared on"), "{error}");
        assert!(error.detail.contains("customer"), "{error}");
    }

    #[test]
    fn a_staged_edge_attribute_is_checked_against_the_relation_holding_it() {
        let (mug, ann) = rows();
        // The same value on the edge it belongs to is legal, which is what makes the two refusals below about
        // the placement rather than about the cell shape.
        shop()
            .check_staged(&[Record::set(on_wishlist(ann, mug, "rank"), Value::Int(1))])
            .expect("`rank` is declared on wishlist");
        let error = shop()
            .check_staged(&[Record::set(
                on_wishlist(ann, mug, "rank"),
                Value::text("first"),
            )])
            .expect_err("an edge carries a typed value too");
        assert_eq!(error.kind, Kind::TypeRefused, "{error}");

        // `rank` is a wishlist attribute. On another relation's edge it is the fourth accident, so the scope has to
        // be consulted and not just the field identity.
        let error = shop()
            .check_staged(&[Record::set(
                Scope::Edge {
                    relation: relation("shop.unit", "bought"),
                    from: ann,
                    to: mug,
                    field: attribute("shop.unit", "wishlist", "rank"),
                },
                Value::Int(1),
            )])
            .expect_err("one relation's attribute is not another's");
        assert_eq!(error.kind, Kind::FieldUndeclared);
        assert!(error.detail.contains("declared on"), "{error}");
    }

    #[test]
    fn removing_a_cell_is_never_a_violation_because_a_removal_holds_no_value() {
        // The migration case, and the reason this check does not run `authorised` over every record it is handed:
        // a rename stages `Unset` of the old symbol — which the new definition no longer declares — beside `Set`
        // of the new one. Refusing the removal would make a declared rename impossible to commit.
        let (mug, ann) = rows();
        shop()
            .check_staged(&[
                Record::unset(on_product(mug, "colour")),
                Record::unset(Scope::Edge {
                    relation: relation("shop.unit", "bought"),
                    from: ann,
                    to: mug,
                    field: attribute("shop.unit", "wishlist", "weight"),
                }),
                Record::set(on_product(mug, "sku"), Value::text("MUG-2")),
            ])
            .expect("the write set leaves two cells absent and adds one declared value");
    }

    #[test]
    fn the_records_that_move_no_cell_are_not_this_checks_business() {
        // An undeclared unit is a state the definition forbids, and `check` says so at open. A write set cannot
        // settle it: whether this create is permitted depends on the declaration the caller supplied, which this
        // method has, and on whether the state the record lands in is one the definition still describes, which
        // it does not. Keeping the two apart is what lets a refusal of one commit stay a refusal of one commit.
        let (mug, ann) = rows();
        shop()
            .check_staged(&[
                Record::create(ObjId::new(unit("shop.unit.warehouse"), 1)),
                Record::erase(mug),
                Record::link(relation("shop.unit", "bought"), ann, mug),
                Record::unlink(relation("shop.unit", "bought"), ann, mug),
                Record::executed(b"R-1", unit("shop.unit.product"), Vec::new(), Vec::new()),
                Record::upgraded(
                    AppVersion::parse("1.0.0").expect("a strict version"),
                    AppVersion::parse("1.1.0").expect("and another"),
                ),
            ])
            .expect("no cell, so nothing for the cell questions to bite on");
    }

    #[test]
    fn a_write_set_is_judged_in_the_order_it_will_be_written() {
        // The first refusal is the one a caller reads, so it has to be the first violation in the frame rather
        // than whichever record a hash map reached first. The legal cell leads, the undeclared one is next, and a
        // mistyped one after that is never reached.
        let (mug, _) = rows();
        let error = shop()
            .check_staged(&[
                Record::set(on_product(mug, "sku"), Value::text("MUG-1")),
                Record::set(on_product(mug, "colour"), Value::text("blue")),
                Record::set(on_product(mug, "price"), Value::text("free")),
            ])
            .expect_err("one refusal is enough to stop an append");
        assert!(error.detail.contains("does not declare"), "{error}");
        // And a clean write set of the same size still passes, so the refusal above is about its records.
        shop()
            .check_staged(&[
                Record::set(on_product(mug, "sku"), Value::text("MUG-1")),
                Record::set(on_product(mug, "price"), Value::decimal(999, 2)),
            ])
            .expect("the same two cells, declared");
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

    #[test]
    fn uniqueness_is_a_property_of_the_declaration_and_not_of_the_value() {
        // The scan for a clash needs exactly one fact from the definition: which field identities carry the
        // promise. Asking it here rather than re-reading the IR is the whole reason the flag sits on
        // `Declared`; an unknown identity answers `false` so a store holding a field this definition never
        // declared is reported by `check` as undeclared instead of refused as a duplicate.
        let schema = shop();
        assert!(schema.is_unique(property("shop.unit", "sku")));
        assert!(!schema.is_unique(property("shop.unit", "price")));
        assert!(
            !schema.is_unique(property("shop.unit", "available")),
            "a derived property cannot be declared unique, so the flag is never set for one"
        );
        assert!(
            !schema.is_unique(attribute("shop.unit", "wishlist", "rank")),
            "a relationship attribute is not a unique thing, because an edge is not an instance"
        );
        assert!(
            !schema.is_unique(property("shop.unit", "colour")),
            "an identity the definition does not have is not a rule the state can break"
        );
    }

    /// The same shop, with one unique decimal added so the scan's notion of *the same value* can be asked about
    /// a number as well as a string.
    fn shop_with_unique_amount() -> Schema {
        let mut schema = shop();
        schema.fields.insert(
            property("shop.unit", "amount"),
            Declared {
                owner: unit("shop.unit.product"),
                owner_path: "shop.unit.product".into(),
                path: "shop.unit.product.prop.amount".into(),
                type_: Type::decimal(2),
                derived: false,
                unique: true,
            },
        );
        schema
    }

    #[test]
    fn a_clash_names_the_two_holders_in_identity_order() {
        // The scan is a refusal's sentence, so it has to carry the pair rather than a count: a person told that
        // `sku` is duplicated needs the two rows they have to go and separate.
        let mut graph = Graph::new();
        let mug = graph.create(unit("shop.unit.product"));
        let pan = graph.create(unit("shop.unit.product"));
        graph.write(mug, property("shop.unit", "sku"), Value::text("MUG-1"));
        graph.write(pan, property("shop.unit", "sku"), Value::text("MUG-1"));
        let clash = Indexes::clash(&graph, &shop())
            .expect("a scan reads a state and answers")
            .expect("two live rows hold one value the definition made unique");
        assert_eq!(clash.field, property("shop.unit", "sku"));
        assert_eq!(&*clash.path, "shop.unit.product.prop.sku");
        assert_eq!(clash.value, Value::text("MUG-1"));
        assert_eq!(
            clash.holders,
            (mug, pan),
            "the lower identity is named first, so two processes refuse in one voice"
        );
    }

    #[test]
    fn a_state_the_declaration_is_happy_with_is_answered_with_nothing() {
        let mut graph = Graph::new();
        let mug = graph.create(unit("shop.unit.product"));
        let cup = graph.create(unit("shop.unit.product"));
        graph.write(mug, property("shop.unit", "sku"), Value::text("MUG-1"));
        graph.write(cup, property("shop.unit", "sku"), Value::text("CUP-2"));
        // A price is not declared unique, so two products sharing one price is the ordinary case.
        graph.write(mug, property("shop.unit", "price"), Value::decimal(750, 2));
        graph.write(cup, property("shop.unit", "price"), Value::decimal(750, 2));
        assert_eq!(
            Indexes::clash(&graph, &shop()).expect("the scan reads"),
            None
        );
    }

    #[test]
    fn absence_erasure_and_a_second_unit_all_leave_the_value_free() {
        // The three semantics the declaration is defined by, each falling out of the state rather than needing a
        // rule of its own.
        let schema = shop();
        let sku = property("shop.unit", "sku");
        let product = unit("shop.unit.product");

        // Absence and erasure, the two ways a value stops being held by anybody.
        let mut graph = Graph::new();
        let mug = graph.create(product);
        let cup = graph.create(product);
        graph.write(mug, sku, Value::text("MUG-1"));
        graph.write(cup, sku, Value::text("MUG-1"));
        let both_held = Indexes::clash(&graph, &schema)
            .expect("reads")
            .expect("two live rows, one value");
        assert_eq!(both_held.holders, (mug, cup));

        // Absence: unsetting a cell removes it, so the row stops holding the value rather than holding absence.
        graph.write(cup, sku, Value::Missing);
        assert_eq!(
            Indexes::clash(&graph, &schema).expect("still reads"),
            None,
            "a missing value is not a value, because the store keeps no cell for it"
        );

        // Erasure: retiring both rows frees the value, and a new pair of live rows collides again.
        graph.write(cup, sku, Value::text("MUG-1"));
        graph.erase(mug);
        graph.erase(cup);
        assert_eq!(
            Indexes::clash(&graph, &schema).expect("reads"),
            None,
            "an erased instance holds nothing, so it cannot be one of two holders"
        );
        let twin = graph.create(product);
        graph.write(twin, sku, Value::text("MUG-1"));
        assert_eq!(
            Indexes::clash(&graph, &schema).expect("reads"),
            None,
            "the released value is free for whoever asks next"
        );
        let third = graph.create(product);
        graph.write(third, sku, Value::text("MUG-1"));
        let clash = Indexes::clash(&graph, &schema)
            .expect("reads")
            .expect("and free does not mean two may take it at once");
        assert_eq!(clash.holders, (twin, third));

        // Two units declaring one name: the promise belongs to the declaration's identity, not the word. Each
        // declaration mints its own field identity, so the same text under two paths is two promises.
        let mut both = Schema::default();
        let order = unit("shop.unit.order");
        both.units.insert(product, "product".into());
        both.units.insert(order, "order".into());
        for (owner, id, owner_path) in [
            (
                product,
                property("shop.unit.product", "sku"),
                "shop.unit.product",
            ),
            (order, property("shop.unit.order", "sku"), "shop.unit.order"),
        ] {
            both.fields.insert(
                id,
                Declared {
                    owner,
                    owner_path: owner_path.into(),
                    path: format!("{owner_path}.prop.sku").into(),
                    type_: Type::text(Some(32)),
                    derived: false,
                    unique: true,
                },
            );
        }
        let mut graph = Graph::new();
        let mug = graph.create(product);
        let receipt = graph.create(order);
        graph.write(
            mug,
            property("shop.unit.product", "sku"),
            Value::text("MUG-1"),
        );
        graph.write(
            receipt,
            property("shop.unit.order", "sku"),
            Value::text("MUG-1"),
        );
        assert_eq!(
            Indexes::clash(&graph, &both).expect("reads"),
            None,
            "two declarations that happen to share a name are two promises"
        );
        let twin = graph.create(product);
        graph.write(
            twin,
            property("shop.unit.product", "sku"),
            Value::text("MUG-1"),
        );
        let clash = Indexes::clash(&graph, &both)
            .expect("reads")
            .expect("and the one declaration's promise still binds its own unit");
        assert_eq!(clash.field, property("shop.unit.product", "sku"));
        assert_eq!(clash.holders, (mug, twin));
    }

    #[test]
    fn the_same_value_means_what_an_index_lookup_means_it() {
        // The scan keys by the same digest `Indexes::holders` does, so `12.50` and `12.5` are as distinct here as
        // they are to a lookup — and one value written twice is a clash however the two cells arrived.
        let schema = shop_with_unique_amount();
        let amount = property("shop.unit", "amount");
        let product = unit("shop.unit.product");
        let mut graph = Graph::new();
        let mug = graph.create(product);
        let cup = graph.create(product);
        graph.write(mug, amount, Value::decimal(1250, 2));
        graph.write(cup, amount, Value::decimal(125, 1));
        assert_eq!(
            Indexes::clash(&graph, &schema).expect("reads"),
            None,
            "two authored decimals that would print differently are two values"
        );
        graph.write(cup, amount, Value::decimal(1250, 2));
        let clash = Indexes::clash(&graph, &schema)
            .expect("reads")
            .expect("and the same bytes twice are one value held twice");
        assert_eq!(clash.value, Value::decimal(1250, 2));
        assert_eq!(clash.holders, (mug, cup));
    }

    #[test]
    fn a_field_the_definition_does_not_declare_is_not_a_rule_the_state_broke() {
        // An undeclared field is `check`'s business, which reports the whole store as untrustworthy. A scan that
        // guessed it was unique, or skipped it loudly, would send a person to the wrong row.
        let mut graph = Graph::new();
        let mug = graph.create(unit("shop.unit.product"));
        let cup = graph.create(unit("shop.unit.product"));
        for obj in [mug, cup] {
            graph.write(obj, property("shop.unit", "colour"), Value::text("red"));
        }
        assert_eq!(
            Indexes::clash(&graph, &shop()).expect("reads"),
            None,
            "nothing was declared about `colour`, so nothing collides"
        );
    }

    // -----------------------------------------------------------------------
    // Relationship integrity: Finding D
    // -----------------------------------------------------------------------

    /// A schema whose wishlist is one-to-one from customer to product.
    fn shop_one_to_one() -> Schema {
        let mut s = shop();
        s.relations.insert(
            relation("shop.unit", "wishlist"),
            DeclaredRelation {
                name: "wishlist".into(),
                from_unit: unit("shop.unit.customer"),
                to_unit: unit("shop.unit.product"),
                cardinality: Cardinality::OneToOne,
            },
        );
        s
    }

    #[test]
    fn a_valid_relationship_passes_the_state_check() {
        let mut graph = Graph::new();
        let mug = graph.create(unit("shop.unit.product"));
        let ann = graph.create(unit("shop.unit.customer"));
        graph.connect(relation("shop.unit", "wishlist"), ann, mug);
        shop().check(&graph).expect("a valid edge");
    }

    #[test]
    fn an_edge_from_the_wrong_source_unit_is_refused() {
        // product→product where the relation is declared customer→product.
        let mut graph = Graph::new();
        let mug = graph.create(unit("shop.unit.product"));
        let cup = graph.create(unit("shop.unit.product"));
        graph.connect(relation("shop.unit", "wishlist"), mug, cup);
        let error = shop()
            .check(&graph)
            .expect_err("a product cannot be the from side");
        assert_eq!(error.kind, Kind::Dangling);
        assert!(error.detail.contains("starts on unit"), "{error}");
    }

    #[test]
    fn an_edge_to_the_wrong_target_unit_is_refused() {
        // customer→customer where the relation is declared customer→product.
        let mut graph = Graph::new();
        let ann = graph.create(unit("shop.unit.customer"));
        let bob = graph.create(unit("shop.unit.customer"));
        graph.connect(relation("shop.unit", "wishlist"), ann, bob);
        let error = shop()
            .check(&graph)
            .expect_err("a customer cannot be the to side");
        assert_eq!(error.kind, Kind::Dangling);
        assert!(error.detail.contains("ends on unit"), "{error}");
    }

    #[test]
    fn a_one_to_one_relation_refuses_a_source_with_two_edges() {
        let mut graph = Graph::new();
        let mug = graph.create(unit("shop.unit.product"));
        let cup = graph.create(unit("shop.unit.product"));
        let ann = graph.create(unit("shop.unit.customer"));
        graph.connect(relation("shop.unit", "wishlist"), ann, mug);
        graph.connect(relation("shop.unit", "wishlist"), ann, cup);
        let error = shop_one_to_one()
            .check(&graph)
            .expect_err("1:1 means one edge per source");
        assert_eq!(error.kind, Kind::Dangling);
        assert!(error.detail.contains("source may hold"), "{error}");
    }

    #[test]
    fn a_one_to_one_relation_refuses_a_target_with_two_edges() {
        let mut graph = Graph::new();
        let mug = graph.create(unit("shop.unit.product"));
        let ann = graph.create(unit("shop.unit.customer"));
        let bob = graph.create(unit("shop.unit.customer"));
        graph.connect(relation("shop.unit", "wishlist"), ann, mug);
        graph.connect(relation("shop.unit", "wishlist"), bob, mug);
        let error = shop_one_to_one()
            .check(&graph)
            .expect_err("1:1 means one edge per target");
        assert_eq!(error.kind, Kind::Dangling);
        assert!(error.detail.contains("target may hold"), "{error}");
    }

    #[test]
    fn a_many_to_many_allows_any_fan_out() {
        let mut graph = Graph::new();
        let mug = graph.create(unit("shop.unit.product"));
        let cup = graph.create(unit("shop.unit.product"));
        let ann = graph.create(unit("shop.unit.customer"));
        let bob = graph.create(unit("shop.unit.customer"));
        graph.connect(relation("shop.unit", "wishlist"), ann, mug);
        graph.connect(relation("shop.unit", "wishlist"), ann, cup);
        graph.connect(relation("shop.unit", "wishlist"), bob, mug);
        graph.connect(relation("shop.unit", "wishlist"), bob, cup);
        shop().check(&graph).expect("n:n has no limit");
    }

    #[test]
    fn a_valid_removal_leaves_the_relation_compliant() {
        // Two edges, one removed: the remaining edge satisfies the declaration alone.
        let mut graph = Graph::new();
        let mug = graph.create(unit("shop.unit.product"));
        let cup = graph.create(unit("shop.unit.product"));
        let ann = graph.create(unit("shop.unit.customer"));
        graph.connect(relation("shop.unit", "wishlist"), ann, mug);
        graph.connect(relation("shop.unit", "wishlist"), ann, cup);
        // Before disconnecting, 1:1 would refuse two edges. After removing one, it passes.
        assert!(shop_one_to_one().check(&graph).is_err());
        graph.disconnect(relation("shop.unit", "wishlist"), ann, cup);
        shop_one_to_one()
            .check(&graph)
            .expect("one edge per source is valid");
    }

    #[test]
    fn a_cascade_erase_that_removes_touching_edges_leaves_a_valid_graph() {
        // The graph erases an endpoint; edges touching it are cleaned by Host::erase. What remains must be valid.
        let mut graph = Graph::new();
        let mug = graph.create(unit("shop.unit.product"));
        let cup = graph.create(unit("shop.unit.product"));
        let ann = graph.create(unit("shop.unit.customer"));
        graph.connect(relation("shop.unit", "wishlist"), ann, mug);
        graph.connect(relation("shop.unit", "wishlist"), ann, cup);
        // Erase mug — its edges should be gone.
        graph.erase(mug);
        // After cascade, one edge remains (ann→cup), valid under 1:1.
        shop_one_to_one()
            .check(&graph)
            .expect("after erasing one endpoint, the graph is compliant");
    }

    #[test]
    fn an_undeclared_relation_refuses_the_graph_before_endpoints_are_scanned() {
        // A relation the definition does not declare is the first question, and its message names the relation.
        let mut graph = Graph::new();
        let mug = graph.create(unit("shop.unit.product"));
        let ann = graph.create(unit("shop.unit.customer"));
        graph.connect(relation("shop.unit", "unknown"), ann, mug);
        let error = shop()
            .check(&graph)
            .expect_err("an undeclared relation is refused before any edge check");
        assert_eq!(error.kind, Kind::FieldUndeclared);
        assert!(error.detail.contains("relation"), "{error}");
    }
}
