//! The JSON surface format: how an author declares an application.
//!
//! # Boundary discipline
//!
//! These types exist only to be read. They mirror JSON's shape, including JSON's weaknesses
//! (numbers that may be floats, objects that may repeat nothing but still arrive in the
//! wrong order). [`crate::compiler::lower`] turns them into IR, and nothing outside `parse` is allowed
//! to name a type from this module. That single rule is what lets a textual `.uar` DSL be
//! added later without touching the compiler, the memory engine or the renderer.
//!
//! # Two rules that make a declarative format safe
//!
//! 1. **Unknown fields are errors.** Every struct sets `deny_unknown_fields`. A misspelled
//!    `reqired` must not mean "not required"; in a system where the declaration *is* the
//!    application, a silently ignored key is a silent behaviour change.
//! 2. **Float literals are refused, not converted.** JSON has one number type and it is
//!    IEEE-754 double. Business definitions need exact `12.34`. So any value that arrives as
//!    a non-integral number is rejected with `UAR104` and the author is told to write the
//!    string `"12.34"`. This looks pedantic until the first time a journal replay disagrees
//!    with a snapshot by one ulp.
//!
//! # Why shorthand exists
//!
//! `"sku": "text"` alongside the long form lets a definition stay readable, and readability is
//! not decoration here: the declaration is the application, so an unreadable declaration is an
//! unreadable application. Shorthand is limited to scalar types; references, lists and enums
//! must state their structure.

use serde::{self, Deserialize, de};

/// The only format identifier this build accepts.
pub const FORMAT: &str = "uar/1";

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplicationWire {
    /// Format tag. Required, so that a future reader can tell which surface rules applied.
    pub format: String,
    pub app: AppWire,
    #[serde(default)]
    pub units: Vec<UnitWire>,
    #[serde(default)]
    pub relations: Vec<RelationWire>,
    #[serde(default)]
    pub constraints: Vec<ConstraintWire>,
    #[serde(default)]
    pub operations: Vec<OperationWire>,
    #[serde(default)]
    pub capabilities: Vec<CapabilityWire>,
    #[serde(default)]
    pub views: Vec<ViewWire>,
    /// How this version's state was carried from earlier ones. Absent means *nothing can be carried*, which is
    /// the honest default: a definition that renames a field and declares no migration refuses the old store
    /// rather than guessing that the bytes mean the new name.
    #[serde(default)]
    pub migrations: Vec<MigrationWire>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppWire {
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub doc: Option<String>,
}

/// A declaration list keyed by name. Rejections are reported against the name, so duplicates
/// become a diagnostic instead of a silent overwrite.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnitWire {
    pub name: String,
    /// Name of the property that labels an instance.
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub doc: Option<String>,
    #[serde(default)]
    pub properties: Vec<PropSpec>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PropSpec {
    pub name: String,
    #[serde(rename = "type")]
    pub ty: TypeSpecWire,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub unique: bool,
    #[serde(default)]
    pub default: Option<serde_json::Value>,
    #[serde(default)]
    pub derived: Option<String>,
    #[serde(default)]
    pub min: Option<serde_json::Value>,
    #[serde(default)]
    pub max: Option<serde_json::Value>,
    #[serde(default)]
    pub doc: Option<String>,
}

/// A type may be written as a bare name or as a structured declaration.
///
/// The two shapes are disjoint (a string versus an object). Disjointness is *not* enough to use
/// `#[serde(untagged)]`: serde drops `deny_unknown_fields` inside an untagged enum, so
/// `{ "type": "text", "scle": 2 }` would parse and lose the misspelled key. That is rule 1 of
/// this module violated by the derive itself, so the enum's `Deserialize` is written by hand.
#[derive(Debug, Clone, PartialEq)]
pub enum TypeSpecWire {
    /// `"text"`, `"decimal(2)"`, `"text(64)"`, `"bool"`, `"date"`, `"timestamp"`, `"bytes"`.
    Short(String),
    /// Anything that needs structure: a reference, a list, or an enum.
    Full(TypeWire),
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TypeWire {
    /// Scalar name, or one of `"unit"`, `"list"`, `"enum"`.
    #[serde(rename = "type")]
    pub name: String,
    #[serde(default)]
    pub scale: Option<u8>,
    #[serde(default)]
    pub max: Option<u32>,
    /// Enum variants.
    #[serde(default)]
    pub values: Vec<String>,
    /// Referenced unit name.
    #[serde(default)]
    pub unit: Option<String>,
    /// Element type of a list.
    #[serde(default)]
    pub item: Option<Box<TypeWire>>,
    #[serde(default)]
    pub optional: bool,
}

impl TypeSpecWire {
    /// View the declaration as `(type name, fields)`, which is all the lowering needs.
    pub fn parts(&self) -> (String, Option<&TypeWire>) {
        match self {
            TypeSpecWire::Short(name) => (name.clone(), None),
            TypeSpecWire::Full(fields) => (fields.name.clone(), Some(fields)),
        }
    }

    pub fn optional_flag(&self) -> bool {
        match self {
            TypeSpecWire::Short(name) => name.ends_with('?'),
            TypeSpecWire::Full(fields) => fields.optional,
        }
    }
}

/// Self-describing-format deserialisation: JSON is buffered into a `Value`, then a structured
/// type is re-read through the derive so that `deny_unknown_fields` applies. A non-self-describing
/// input would need a tag, which the surface format does not have.
impl<'de> Deserialize<'de> for TypeSpecWire {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = serde_json::Value::deserialize(deserializer)?;
        match value {
            serde_json::Value::String(text) => Ok(TypeSpecWire::Short(text)),
            object @ serde_json::Value::Object(_) => serde_json::from_value(object)
                .map(TypeSpecWire::Full)
                .map_err(|error| de::Error::custom(error.to_string())),
            other => Err(de::Error::custom(format!(
                "a type must be a name or an object, found {other}"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelationWire {
    pub name: String,
    pub from: String,
    pub to: String,
    #[serde(default)]
    pub cardinality: Option<String>,
    /// Applied when a `from` instance is deleted. Defaults to `restrict`.
    #[serde(default)]
    pub on_delete: Option<String>,
    /// Applied when a `to` instance is deleted. Defaults to `restrict`.
    #[serde(default)]
    pub on_delete_inverse: Option<String>,
    #[serde(default)]
    pub attributes: Vec<PropSpec>,
    #[serde(default)]
    pub doc: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConstraintWire {
    pub name: String,
    /// `unit`, `relation`, or omitted for an application-wide rule.
    #[serde(default)]
    pub on: Option<String>,
    pub check: String,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub severity: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationWire {
    pub name: String,
    /// `"query"` or `"command"`.
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub inputs: Vec<PropSpec>,
    #[serde(default)]
    pub outputs: Vec<PropSpec>,
    /// Units and relations the body may read.
    #[serde(default)]
    pub reads: Vec<String>,
    /// Units and relations the body may write.
    #[serde(default)]
    pub writes: Vec<String>,
    #[serde(default)]
    pub requires: Option<String>,
    #[serde(default)]
    pub precondition: Option<String>,
    /// What the operation does, as statements. Absent means *no body*, which is not the same claim as a
    /// body that does nothing: a command with declared writes and no body is reported by the compiler rather
    /// than executed as a write set of zero rows.
    #[serde(default)]
    pub body: Vec<StmtWire>,
    #[serde(default)]
    pub idempotent: bool,
    #[serde(default)]
    pub doc: Option<String>,
}

/// One statement of an [`OperationWire::body`].
///
/// Every key is optional because **which** key is present is the verb. [`crate::compiler::lower`] requires
/// exactly one of [`crate::definition::statement::VERBS`] to appear and then refuses any operand belonging to a
/// different verb, so `null` is accepted as "absent" and a key is never silently unused. `deny_unknown_fields`
/// still catches a misspelled verb: `{"fnd": "stock"}` is an error about `fnd`, not a statement with no verb.
///
/// This is the only place in the surface format where a value is a *program* rather than a datum. It is still
/// shaped as JSON rather than as text for the same reason the rest of the format is: an author editing a
/// definition is editing a document, and a document whose statements have to be re-parsed out of a string
/// loses the location, the unknown-key refusal and the float refusal that rule this module exists to keep.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StmtWire {
    /// `{"find": "stock", "as": "row", "where": "stock.sku == sku"}` — the effect to read is the verb's
    /// own value.
    #[serde(default)]
    pub find: Option<String>,
    /// `{"create": "stock", "as": "row"}`
    #[serde(default)]
    pub create: Option<String>,
    /// `{"set": "row.quantity", "to": "row.quantity + quantity"}`
    #[serde(default)]
    pub set: Option<String>,
    /// `{"unset": "row.note"}`
    #[serde(default)]
    pub unset: Option<String>,
    /// `{"erase": "row"}`
    #[serde(default)]
    pub erase: Option<String>,
    /// `{"link": "contains", "from": "order", "to": "product"}`
    #[serde(default)]
    pub link: Option<String>,
    /// `{"unlink": "contains", "from": "order", "to": "product"}`
    #[serde(default)]
    pub unlink: Option<String>,
    /// `{"if": "row.quantity >= quantity", "then": [...], "else": [...]}`
    #[serde(default)]
    pub r#if: Option<String>,
    /// `{"refuse": "row.quantity < quantity", "message": "not enough stock"}`
    #[serde(default)]
    pub refuse: Option<String>,
    /// `{"return": ["row", "quantity"]}`. A list, so that an empty `return` is a statement this build
    /// refuses to read as "return nothing".
    #[serde(default)]
    pub r#return: Option<Vec<String>>,
    /// `link`/`unlink`: the name the edge starts at.
    #[serde(default)]
    pub from: Option<String>,
    /// `set`: the value to store. `link`/`unlink`: the name the edge ends at.
    #[serde(default)]
    pub to: Option<String>,
    /// `find`: the rule one instance must answer to.
    #[serde(rename = "where", default)]
    pub r#where: Option<String>,
    /// `find`/`create`: the name to introduce. Absent means the effect's own name.
    #[serde(rename = "as", default)]
    pub as_name: Option<String>,
    /// `if`: the branch taken when the condition holds.
    #[serde(default)]
    pub then: Option<Vec<StmtWire>>,
    /// `if`: the branch taken otherwise.
    #[serde(rename = "else", default)]
    pub else_branch: Option<Vec<StmtWire>>,
    /// `refuse`: what the caller is told.
    #[serde(default)]
    pub message: Option<String>,
}

impl StmtWire {
    /// The verbs this object spells, in [`crate::definition::statement::VERBS`] order. Exactly one is
    /// well-formed; the lowering reports both "none" and "more than one" as its own diagnostic rather than
    /// picking a winner by field order.
    pub fn verbs(&self) -> Vec<&'static str> {
        self.keys()
            .into_iter()
            .filter(|key| crate::definition::statement::VERBS.contains(key))
            .collect()
    }

    /// Every key this object carries, verbs and operands together, in the order the struct declares them.
    pub fn keys(&self) -> Vec<&'static str> {
        let mut keys = Vec::new();
        for (key, present) in [
            ("find", self.find.is_some()),
            ("create", self.create.is_some()),
            ("set", self.set.is_some()),
            ("unset", self.unset.is_some()),
            ("erase", self.erase.is_some()),
            ("link", self.link.is_some()),
            ("unlink", self.unlink.is_some()),
            ("if", self.r#if.is_some()),
            ("refuse", self.refuse.is_some()),
            ("return", self.r#return.is_some()),
            ("from", self.from.is_some()),
            ("to", self.to.is_some()),
            ("where", self.r#where.is_some()),
            ("as", self.as_name.is_some()),
            ("then", self.then.is_some()),
            ("else", self.else_branch.is_some()),
            ("message", self.message.is_some()),
        ] {
            if present {
                keys.push(key);
            }
        }
        keys
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilityWire {
    pub name: String,
    #[serde(default)]
    pub operations: Vec<String>,
    #[serde(default)]
    pub doc: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewWire {
    pub name: String,
    pub unit: String,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub elements: Vec<ElementWire>,
    #[serde(default)]
    pub doc: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ElementWire {
    /// `heading`, `field`, `table`, `button`, `status`.
    pub kind: String,
    /// Explicit identity for the element. Without it the identity includes the element's
    /// position, so inserting a node above it would move its derived state (focus, scroll).
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub bind: Option<String>,
    #[serde(default)]
    pub writable: bool,
    #[serde(default)]
    pub operation: Option<String>,
}

/// A declared step from one schema version to the next.
///
/// A migration is declared rather than inferred for the same reason a footprint is declared: the runtime is not
/// allowed to guess what a rename meant. `renames` may be empty, which states that the two versions differ in
/// behaviour only — a fact worth recording, because it is what lets an old store open instead of being refused.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrationWire {
    /// The version the state was written against.
    pub from: String,
    /// The version this definition declares, or a version a later step in the same list reaches.
    pub to: String,
    #[serde(default)]
    pub renames: Vec<RenameWire>,
    #[serde(default)]
    pub doc: Option<String>,
}

/// One concept that keeps its facts and changes its name.
///
/// Both sides are spelled the way the definition spells the concept — `product.stock` for a unit's property,
/// `contains.quantity` for a relation's attribute, `catalog` for a view — and are resolved against the
/// declarations *this* version carries, since the source is by definition gone from it. What a rename may not do
/// is decided by [`crate::lifecycle::alias`], and [`crate::compiler::check`] refuses the ones that name nothing.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenameWire {
    pub from: String,
    pub to: String,
}

/// A name an author may use for a concept.
pub fn is_valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_lowercase()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '.')
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINIMAL: &str = r#"{
        "format": "uar/1",
        "app": { "name": "demo", "version": "1.0.0" },
        "units": [ { "name": "thing", "properties": [ { "name": "label", "type": "text" } ] } ]
    }"#;

    #[test]
    fn minimal_document_deserializes() {
        let app: ApplicationWire = serde_json::from_str(MINIMAL).unwrap();
        assert_eq!(app.units.len(), 1);
        assert_eq!(app.units[0].properties[0].name, "label");
    }

    #[test]
    fn unknown_field_is_rejected() {
        // Corrupt a key, not a value: renaming a value to something else is still a valid
        // document, which is exactly the distinction `deny_unknown_fields` has to preserve.
        let bad = MINIMAL.replace(r#""name": "label""#, r#""nme": "label""#);
        let err = serde_json::from_str::<ApplicationWire>(&bad).unwrap_err();
        assert!(
            err.to_string().contains("nme"),
            "message should name the offending key: {err}"
        );
    }

    #[test]
    fn missing_format_is_rejected() {
        let bad = MINIMAL.replace("\"format\": \"uar/1\",", "");
        assert!(serde_json::from_str::<ApplicationWire>(&bad).is_err());
    }

    #[test]
    fn nested_list_type_deserializes() {
        let doc = MINIMAL.replace(
            r#"{ "name": "label", "type": "text" }"#,
            r#"{ "name": "tags", "type": { "type": "list", "item": { "type": "text", "max": 16 } } }"#,
        );
        let app: ApplicationWire = serde_json::from_str(&doc).unwrap();
        let (name, fields) = app.units[0].properties[0].ty.parts();
        assert_eq!(name, "list");
        assert_eq!(
            fields.and_then(|f| f.item.as_ref()).map(|i| i.max),
            Some(Some(16))
        );
    }

    #[test]
    fn a_misspelled_type_field_is_not_silently_dropped() {
        // The failure mode untagged enums are notorious for: a typo matches nothing useful and
        // the field disappears. `TypeSpecWire` is therefore deserialized by hand, which keeps
        // `deny_unknown_fields` in force inside the type object.
        let doc = MINIMAL.replace(
            r#"{ "name": "label", "type": "text" }"#,
            r#"{ "name": "label", "type": { "type": "text", "scle": 2 } }"#,
        );
        let err = serde_json::from_str::<ApplicationWire>(&doc).unwrap_err();
        assert!(err.to_string().contains("scle"), "{err}");
    }

    #[test]
    fn shorthand_and_structured_types_both_parse() {
        let short: TypeSpecWire = serde_json::from_str(r#""decimal(2)""#).unwrap();
        assert_eq!(short.parts().0, "decimal(2)");
        let full: TypeSpecWire =
            serde_json::from_str(r#"{ "type": "unit", "unit": "product" }"#).unwrap();
        assert_eq!(full.parts().0, "unit");
        assert_eq!(full.parts().1.unwrap().unit.as_deref(), Some("product"));
    }

    #[test]
    fn a_declared_migration_parses_and_absence_stays_absence() {
        // The minimal document above declares none, and that must not read as "declares an empty list of steps"
        // in any later engine: absent means nothing may be carried.
        let base: ApplicationWire = serde_json::from_str(MINIMAL).unwrap();
        assert!(base.migrations.is_empty());
        let doc = MINIMAL.replace(
            r#""units": ["#,
            r#""migrations": [ { "from": "1.0.0", "to": "1.1.0",
                 "renames": [ { "from": "product.stock", "to": "product.stock_on_hand" } ] } ],
            "units": ["#,
        );
        let app: ApplicationWire = serde_json::from_str(&doc).unwrap();
        assert_eq!(app.migrations.len(), 1);
        assert_eq!(app.migrations[0].from, "1.0.0");
        assert_eq!(app.migrations[0].renames[0].to, "product.stock_on_hand");
        assert_eq!(app.migrations[0].doc, None);
    }

    #[test]
    fn a_misspelled_migration_key_is_not_silently_dropped() {
        // A migration that failed to parse would be the worst kind of silent change: the store refuses, and the
        // author believes they declared the step that makes it not refuse.
        let doc = MINIMAL.replace(
            r#""units": ["#,
            r#""migrations": [ { "from": "1.0.0", "to": "1.1.0", "rename": [] } ], "units": ["#,
        );
        let err = serde_json::from_str::<ApplicationWire>(&doc).unwrap_err();
        assert!(err.to_string().contains("rename"), "{err}");
    }

    #[test]
    fn name_rule_rejects_ambiguous_identifiers() {
        assert!(is_valid_name("product"));
        assert!(is_valid_name("product.add"));
        assert!(is_valid_name("unit_line1"));
        assert!(!is_valid_name("Product"));
        assert!(!is_valid_name("1unit"));
        assert!(!is_valid_name("has space"));
        assert!(!is_valid_name(""));
        assert!(!is_valid_name(&"x".repeat(65)));
    }
}
