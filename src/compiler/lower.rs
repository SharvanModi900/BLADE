//! Parse and IR construction: the first half of the UAR compiler.
//!
//! Pipeline position (the rest lands in [`crate::compiler::check`] and then in
//! [`crate::compiler::image`]):
//!
//! ```text
//! text -> serde shape -> [lower type / lower expressions / assign identity] -> UAR-IR -> check
//! ```
//!
//! # Why identity is assigned here and nowhere else
//!
//! Every concept's `SymbolId` is computed from the path the author wrote, so construction is
//! order-independent: an operation may reference a unit declared further down the file, and a
//! relation may point at a unit that turns out not to exist. The second case is not this
//! pass's problem — it produces a symbol that simply has no `UnitIr`, which the validator
//! reports as `UAR200`. Keeping resolution out of construction is what lets the two passes
//! stay independently testable.
//!
//! # Failure policy
//!
//! Structural problems (bad JSON, unparseable type name, malformed expression) abort or skip
//! the affected declaration; nothing downstream may assume a partial declaration is meaningful.
//! Reference problems are *recorded in the IR* and reported later, because a definition with
//! one dangling name should still yield diagnostics for its other dozen issues. Erroring out
//! on the first problem would make the format feel broken to anyone writing a real file.

use std::collections::HashSet;

use crate::definition::expression::{self, Expr, ExprKind, Path};
use crate::definition::ir::{
    AppDecl, ApplicationIr, CapabilityIr, Cardinality, ConstraintIr, Effect, ElementIr,
    ElementKind, FieldIr, IrBody, Mode, OnDelete, OperationIr, PropertyIr, RelationIr, Severity,
    UnitIr, ViewIr, ViewKind, app_path,
};
use crate::definition::migration::{Migration, Rename, concept};
use crate::definition::statement;
use crate::definition::surface::{
    ApplicationWire, ElementWire, FORMAT, MigrationWire, PropSpec, RenameWire, StmtWire,
    TypeSpecWire, is_valid_name,
};
use crate::diagnostic::{Diagnostic, Diagnostics, Key, Loc, code};
use crate::identity::{AppVersion, Kind, SymbolId, SymbolTable, canonical, fingerprint};
use crate::value::{Date, Decimal, MAX_DECIMAL_SCALE, Timestamp, Type, Value};

/// Build an [`ApplicationIr`] from source text, accumulating every problem found.
///
/// Returns `None` only when the document cannot be read at all; otherwise the caller decides
/// activation by inspecting the diagnostics.
pub fn build(source: &str, diagnostics: &mut Diagnostics) -> Option<ApplicationIr> {
    let wire: ApplicationWire = match serde_json::from_str(source) {
        Ok(wire) => wire,
        Err(error) => {
            diagnostics.error(surface_code(&error), Loc::Whole, describe_json(&error));
            return None;
        }
    };
    let mut lower = Lower::new(&wire, diagnostics);
    lower.run(&wire)
}

/// serde_json reports every deserialisation problem as a syntax error, so the message text is
/// the only reliable signal. Mapping it to a specific code lets a tool tell "the file is not
/// JSON" apart from "the file is JSON but declares something unknown".
fn surface_code(error: &serde_json::Error) -> &'static str {
    let text = error.to_string();
    if text.contains("unknown field") {
        code::SURFACE_UNKNOWN_FIELD
    } else if text.contains("missing field") {
        code::SURFACE_MISSING_FIELD
    } else if text.contains("invalid type") || text.contains("invalid value") {
        code::SURFACE_BAD_VALUE
    } else {
        code::SURFACE_MALFORMED
    }
}

/// Serde's messages are precise but written for programmers debugging a derive. Rewrite the
/// parts that would confuse someone writing an application definition.
fn describe_json(error: &serde_json::Error) -> String {
    let text = error.to_string();
    if let Some(rest) = text.strip_prefix("unknown field `") {
        let name = rest.split('`').next().unwrap_or("?");
        return format!("unknown field '{name}'; it is not part of the UAR definition format");
    }
    if let Some(rest) = text.strip_prefix("missing field `") {
        let name = rest.split('`').next().unwrap_or("?");
        return format!("required field '{name}' is missing");
    }
    text
}

struct Lower<'a> {
    app: String,
    symbols: SymbolTable,
    diags: &'a mut Diagnostics,
    unit_names: HashSet<String>,
    relation_names: HashSet<String>,
    /// Every spelling this version declares, with the kind it declares it as. Built from the document rather
    /// than from the IR because lowering resolves names while the IR is still under construction — the same
    /// reason [`unit_names`](Lower::unit_names) exists, and needed by a migration for the sharper reason below.
    ///
    /// A rename's two sides are written as concepts, not as identities (`product.stock`), and the only thing that
    /// says which concept that is is the declaration list: the same spelling is a property of a unit, an
    /// attribute of a relation or an element of a view depending on what the document happens to carry under it.
    declared: HashSet<(Kind, String)>,
}

/// The shape of concept a verb needs its name to denote. Named rather than passed as a boolean because a
/// refusal has to say which shape was wanted, and `want_unit: bool` cannot spell "either".
#[derive(Clone, Copy)]
enum Wants {
    Unit,
    Relation,
    Either,
}

impl Wants {
    fn accepts(self, got: Wants) -> bool {
        matches!(
            (self, got),
            (Wants::Either, _) | (Wants::Unit, Wants::Unit) | (Wants::Relation, Wants::Relation)
        )
    }
}

impl<'a> Lower<'a> {
    fn new(wire: &ApplicationWire, diags: &'a mut Diagnostics) -> Self {
        let unit_names = wire.units.iter().map(|u| u.name.clone()).collect();
        let relation_names = wire.relations.iter().map(|r| r.name.clone()).collect();
        let mut declared: HashSet<(Kind, String)> = HashSet::new();
        for unit in &wire.units {
            declared.insert((Kind::Unit, unit.name.clone()));
            for prop in &unit.properties {
                declared.insert((Kind::Property, format!("{}.{}", unit.name, prop.name)));
            }
        }
        for relation in &wire.relations {
            declared.insert((Kind::Relation, relation.name.clone()));
            for attr in &relation.attributes {
                declared.insert((Kind::Attribute, format!("{}.{}", relation.name, attr.name)));
            }
        }
        for view in &wire.views {
            declared.insert((Kind::View, view.name.clone()));
            for element in &view.elements {
                // Only an element that declared a name can ever be spelled by an author: an unnamed one takes
                // its identity from its position (`field#3`), which is a fact about this document's order and
                // not a name. The checker reports the dangling spelling instead, and says what it is not.
                if let Some(name) = &element.name {
                    declared.insert((Kind::Element, format!("{}.{}", view.name, name)));
                }
            }
        }
        Lower {
            app: wire.app.name.clone(),
            symbols: SymbolTable::new(),
            diags,
            unit_names,
            relation_names,
            declared,
        }
    }

    fn path(&self, kind: Kind, name: &str) -> String {
        canonical(&self.app, kind, name)
    }

    /// Intern a declaration's identity, rejecting a duplicate.
    ///
    /// A reference may already have interned the same path; that is not a duplicate. Only a
    /// second *declaration* is, which is why ownership is checked here rather than by the table's
    /// map keys.
    fn declare(&mut self, path: &str, location: Loc, what: &str, name: &str) -> Option<SymbolId> {
        if self
            .symbols
            .lookup(path)
            .is_some_and(|id| self.symbols.is_declared(id))
        {
            self.diags.error(
                code::IDENTITY_CONFLICT,
                location,
                format!("duplicate {what} '{name}': identity '{path}' is already declared"),
            );
            return None;
        }
        match self.symbols.declare(path) {
            Ok(id) => Some(id),
            Err(conflict) if conflict.malformed => {
                self.diags.error(
                    code::IDENTITY_INVALID_NAME,
                    location,
                    format!("{what} name '{name}' cannot form an identity"),
                );
                None
            }
            Err(conflict) => {
                self.diags.error(
                    code::IDENTITY_CONFLICT,
                    location,
                    format!(
                        "identity collision: '{path}' and '{}' hash to the same symbol",
                        conflict.existing
                    ),
                );
                None
            }
        }
    }

    /// Identity of a referenced concept, whether or not it exists yet.
    fn reference(&mut self, kind: Kind, name: &str, location: Loc) -> SymbolId {
        let path = self.path(kind, name);
        match self.symbols.intern(&path) {
            Ok(id) => id,
            Err(_) => {
                self.diags.error(
                    code::IDENTITY_INVALID_NAME,
                    location,
                    format!("reference to '{name}' is not a valid identity"),
                );
                SymbolId::NIL
            }
        }
    }

    fn name_check(&mut self, name: &str, what: &str, location: Loc) {
        if !is_valid_name(name) {
            self.diags.error(
                code::IDENTITY_INVALID_NAME,
                location,
                format!("{what} name '{name}' must be lowercase letters, digits, '_' or '.', starting with a letter"),
            );
        }
    }

    fn run(&mut self, wire: &ApplicationWire) -> Option<ApplicationIr> {
        if wire.format != FORMAT {
            self.diags.error(
                code::SURFACE_MALFORMED,
                Loc::field(["format"]),
                format!(
                    "definition declares format '{}', this runtime reads '{FORMAT}'",
                    wire.format
                ),
            );
            return None;
        }
        self.name_check(&wire.app.name, "application", Loc::field(["app", "name"]));
        let version = match AppVersion::parse(&wire.app.version) {
            Some(version) => version,
            None => {
                self.diags.error(
                    code::VERSION_INVALID,
                    Loc::field(["app", "version"]),
                    format!(
                        "application version '{}' must be MAJOR.MINOR.PATCH",
                        wire.app.version
                    ),
                );
                return None;
            }
        };
        if wire.units.is_empty() {
            self.diags.warning(
                code::EMPTY_UNIT,
                Loc::field(["units"]),
                "the application declares no units, so it can hold no state",
            );
        }

        let app_identity = app_path(&self.app);
        let app_name = self.app.clone();
        let app_id = self.declare(
            &app_identity,
            Loc::field(["app", "name"]),
            "application",
            &app_name,
        )?;

        let mut body = IrBody::default();
        for unit in &wire.units {
            if let Some(unit_ir) = self.unit(unit) {
                body.units.push(unit_ir);
            }
        }
        for relation in &wire.relations {
            if let Some(relation_ir) = self.relation(relation) {
                body.relations.push(relation_ir);
            }
        }
        for constraint in &wire.constraints {
            let field = Loc::field(["constraints", &constraint.name]);
            if let Some(constraint_ir) = self.constraint(constraint, &field) {
                body.constraints.push(constraint_ir);
            }
        }
        for operation in &wire.operations {
            if let Some(operation_ir) = self.operation(operation) {
                body.operations.push(operation_ir);
            }
        }
        for capability in &wire.capabilities {
            if let Some(capability_ir) = self.capability(capability) {
                body.capabilities.push(capability_ir);
            }
        }
        for view in &wire.views {
            if let Some(view_ir) = self.view(view) {
                body.views.push(view_ir);
            }
        }
        for (index, migration) in wire.migrations.iter().enumerate() {
            if let Some(step) = self.migration(migration, index) {
                body.migrations.push(step);
            }
        }

        body.units.sort_by(|a, b| a.name.cmp(&b.name));
        body.relations.sort_by(|a, b| a.name.cmp(&b.name));
        body.constraints.sort_by(|a, b| a.name.cmp(&b.name));
        body.operations.sort_by(|a, b| a.name.cmp(&b.name));
        body.capabilities.sort_by(|a, b| a.name.cmp(&b.name));
        body.views.sort_by(|a, b| a.name.cmp(&b.name));
        // Ordered by the versions they bridge rather than by name: a chain is read as a sequence, and two
        // documents stating the same steps in different orders must not dump, fingerprint or optimise apart.
        body.migrations.sort_by_key(|step| (step.from, step.to));

        Some(ApplicationIr::new(
            AppDecl {
                id: app_id,
                name: self.app.clone().into_boxed_str(),
                version,
            },
            std::mem::take(&mut self.symbols),
            body,
        ))
    }

    fn unit(&mut self, wire: &crate::definition::surface::UnitWire) -> Option<UnitIr> {
        let location = Loc::field(["units", &wire.name]);
        self.name_check(&wire.name, "unit", location.clone());
        let id = self.declare(
            &self.path(Kind::Unit, &wire.name),
            location.clone(),
            "unit",
            &wire.name,
        )?;
        if wire.properties.is_empty() {
            self.diags.warning(
                code::EMPTY_UNIT,
                location.clone(),
                format!(
                    "unit '{}' declares no properties, so it can hold no facts",
                    wire.name
                ),
            );
        }
        let mut properties = Vec::new();
        for prop in &wire.properties {
            let field = Loc::field(["units", &wire.name, "properties", prop.name.as_str()]);
            if let Some(property) = self.property(Kind::Property, &wire.name, prop, field) {
                properties.push(property);
            }
        }
        properties.sort_by(|a, b| a.name.cmp(&b.name));
        let title = wire.title.as_ref().map(|name| {
            self.reference(
                Kind::Property,
                &format!("{}.{name}", wire.name),
                location.clone(),
            )
        });
        Some(UnitIr {
            id,
            name: wire.name.clone().into_boxed_str(),
            properties,
            title,
            doc: wire.doc.clone().map(|d| d.into_boxed_str()),
        })
    }

    fn property(
        &mut self,
        kind: Kind,
        owner: &str,
        wire: &PropSpec,
        field: Loc,
    ) -> Option<PropertyIr> {
        self.name_check(&wire.name, "property", field.clone());
        let path = self.path(kind, &format!("{owner}.{}", wire.name));
        let id = self.declare(&path, field.clone(), "property", &wire.name)?;
        let type_ = self.lower_type(&wire.ty, field.clone())?;
        let default = wire
            .default
            .as_ref()
            .and_then(|json| self.literal(json, &type_, field.clone()));
        let min = wire
            .min
            .as_ref()
            .and_then(|json| self.literal(json, &type_, field.clone()));
        let max = wire
            .max
            .as_ref()
            .and_then(|json| self.literal(json, &type_, field.clone()));
        let derived = self.expression(wire.derived.as_deref(), &field, "derived");
        Some(PropertyIr {
            id,
            name: wire.name.clone().into_boxed_str(),
            type_,
            required: wire.required,
            unique: wire.unique,
            default,
            derived,
            min,
            max,
            doc: wire.doc.clone().map(|d| d.into_boxed_str()),
        })
    }

    fn relation(&mut self, wire: &crate::definition::surface::RelationWire) -> Option<RelationIr> {
        let location = Loc::field(["relations", &wire.name]);
        self.name_check(&wire.name, "relation", location.clone());
        let id = self.declare(
            &self.path(Kind::Relation, &wire.name),
            location.clone(),
            "relation",
            &wire.name,
        )?;
        let cardinality = match wire.cardinality.as_deref() {
            None => Cardinality::ManyToMany,
            Some(text) => match Cardinality::from_str_name(text) {
                Some(card) => card,
                None => {
                    self.diags.error(
                        code::SURFACE_BAD_VALUE,
                        location.push(Key::name("cardinality")),
                        format!("'{text}' is not a cardinality"),
                    );
                    Cardinality::ManyToMany
                }
            },
        };
        let on_delete = self.on_delete(wire.on_delete.as_deref(), &location, "on_delete");
        let on_delete_inverse = self.on_delete(
            wire.on_delete_inverse.as_deref(),
            &location,
            "on_delete_inverse",
        );
        let mut attributes = Vec::new();
        for attr in &wire.attributes {
            let field = Loc::field(["relations", &wire.name, "attributes", attr.name.as_str()]);
            if let Some(property) = self.property(Kind::Attribute, &wire.name, attr, field) {
                attributes.push(property);
            }
        }
        attributes.sort_by(|a, b| a.name.cmp(&b.name));
        Some(RelationIr {
            id,
            name: wire.name.clone().into_boxed_str(),
            from: self.reference(Kind::Unit, &wire.from, location.clone()),
            to: self.reference(Kind::Unit, &wire.to, location.clone()),
            cardinality,
            on_delete,
            on_delete_inverse,
            attributes,
            doc: wire.doc.clone().map(|d| d.into_boxed_str()),
        })
    }

    fn on_delete(&mut self, text: Option<&str>, location: &Loc, field: &str) -> OnDelete {
        match text {
            None => OnDelete::Restrict,
            Some(value) => match OnDelete::parse(value) {
                Some(rule) => rule,
                None => {
                    self.diags.error(
                        code::SURFACE_BAD_VALUE,
                        location.push(Key::name(field)),
                        format!(
                            "'{value}' is not a deletion rule; use restrict, cascade or detach"
                        ),
                    );
                    OnDelete::Restrict
                }
            },
        }
    }

    fn constraint(
        &mut self,
        wire: &crate::definition::surface::ConstraintWire,
        location: &Loc,
    ) -> Option<ConstraintIr> {
        self.name_check(&wire.name, "constraint", location.clone());
        let id = self.declare(
            &self.path(Kind::Constraint, &wire.name),
            location.clone(),
            "constraint",
            &wire.name,
        )?;
        let on = wire
            .on
            .as_deref()
            .and_then(|name| self.effect(name, location.clone()));
        let severity = match wire.severity.as_deref() {
            None => Severity::Error,
            Some(text) => match Severity::parse(text) {
                Some(sev) => sev,
                None => {
                    self.diags.error(
                        code::SURFACE_BAD_VALUE,
                        location.push(Key::name("severity")),
                        format!("'{text}' is not a severity; use error or warning"),
                    );
                    Severity::Error
                }
            },
        };
        let expr = self.expression(Some(&wire.check), location, "check")?;
        let reads = expr
            .reads_all()
            .into_iter()
            .map(|r| r.into_boxed_str())
            .collect();
        let message = wire
            .message
            .clone()
            .unwrap_or_else(|| format!("constraint '{}' is not satisfied", wire.name))
            .into_boxed_str();
        Some(ConstraintIr {
            id,
            name: wire.name.clone().into_boxed_str(),
            on: match on {
                Some(Effect::Unit(id)) | Some(Effect::Relation(id)) => Some(id),
                None => None,
            },
            expr,
            severity,
            message,
            reads,
        })
    }

    fn operation(
        &mut self,
        wire: &crate::definition::surface::OperationWire,
    ) -> Option<OperationIr> {
        let location = Loc::field(["operations", &wire.name]);
        self.name_check(&wire.name, "operation", location.clone());
        let id = self.declare(
            &self.path(Kind::Operation, &wire.name),
            location.clone(),
            "operation",
            &wire.name,
        )?;
        let mode = match wire.mode.as_deref() {
            None => Mode::Command,
            Some(text) => match text {
                "query" => Mode::Query,
                "command" => Mode::Command,
                other => {
                    self.diags.error(
                        code::SURFACE_BAD_VALUE,
                        location.push(Key::name("mode")),
                        format!("'{other}' is not an operation mode; use query or command"),
                    );
                    Mode::Command
                }
            },
        };
        let mut inputs = Vec::new();
        for (i, field) in wire.inputs.iter().enumerate() {
            if let Some(lowered) = self.field(field, &wire.name, "in", i, &location) {
                inputs.push(lowered);
            }
        }
        let mut outputs = Vec::new();
        for (i, field) in wire.outputs.iter().enumerate() {
            if let Some(lowered) = self.field(field, &wire.name, "out", i, &location) {
                outputs.push(lowered);
            }
        }
        let reads = wire
            .reads
            .iter()
            .filter_map(|name| self.effect(name, location.clone()))
            .collect();
        let writes = wire
            .writes
            .iter()
            .filter_map(|name| self.effect(name, location.clone()))
            .collect();
        let requires = wire
            .requires
            .as_deref()
            .map(|name| self.reference(Kind::Capability, name, location.clone()));
        let precondition = self.expression(wire.precondition.as_deref(), &location, "precondition");
        let body = self.body(&wire.body, &wire.name, &location);
        Some(OperationIr {
            id,
            name: wire.name.clone().into_boxed_str(),
            mode,
            inputs,
            outputs,
            reads,
            writes,
            requires,
            precondition,
            body,
            idempotent: wire.idempotent,
            doc: wire.doc.clone().map(|d| d.into_boxed_str()),
        })
    }

    /// Lower an operation body. The order is preserved because the order *is* the semantics: a pass that
    /// sorted statements would be free to move a write ahead of the read that justified it.
    ///
    /// Nothing here checks what the body does against what the signature declared. That is
    /// [`crate::compiler::check`]'s job, and the split matters: this pass can say whether a statement is
    /// well-formed on its own, while only a pass holding the whole operation can say whether `row` was ever
    /// introduced or whether `stock` was granted to be read.
    fn body(&mut self, wire: &[StmtWire], owner: &str, location: &Loc) -> statement::Body {
        statement::Body::new(self.branch(wire, owner, 1, location, "body"))
    }

    /// Lower one list of statements, which is what both a body and a branch of an `if` are. `depth` is
    /// counted here rather than on the recursion so that the limit applies to nesting and not to length: a
    /// hundred statements in order is a body this build reads without flinching.
    fn branch(
        &mut self,
        wire: &[StmtWire],
        owner: &str,
        depth: usize,
        location: &Loc,
        key: &str,
    ) -> Vec<statement::Stmt> {
        let mut out = Vec::new();
        for (at, statement) in wire.iter().enumerate() {
            let here = location.push(Key::name(key)).push(Key::Index(at));
            if let Some(lowered) = self.statement(statement, owner, depth, &here) {
                out.push(lowered);
            }
        }
        out
    }

    /// The operand keys a verb may carry, besides the verb itself. Kept as one table instead of per-branch
    /// code because the message an author needs — *"'where' is not a key of a 'set' statement"* — requires
    /// knowing that `where` is a key somewhere.
    fn operands(verb: &str) -> &'static [&'static str] {
        match verb {
            "find" => &["as", "where"],
            "create" => &["as"],
            "set" => &["to"],
            "link" | "unlink" => &["from", "to"],
            "if" => &["then", "else"],
            "refuse" => &["message"],
            "unset" | "erase" | "return" => &[],
            _ => &[],
        }
    }

    /// Lower one statement. Exactly one verb, and only the operands that verb takes: a key that belongs to a
    /// different verb is refused here rather than ignored, because `{"set": "a.b", "where": "x"}` reads as
    /// two different programs depending on which key the reader noticed.
    fn statement(
        &mut self,
        wire: &StmtWire,
        owner: &str,
        depth: usize,
        here: &Loc,
    ) -> Option<statement::Stmt> {
        if depth > statement::MAX_DEPTH {
            self.diags.push(
                Diagnostic::error(
                    code::OPERATION_BODY_TOO_DEEP,
                    here.clone(),
                    format!(
                        "the body of '{owner}' nests a statement {depth} deep, over the limit of {}",
                        statement::MAX_DEPTH
                    ),
                )
                .with_hint(
                    "an `else` holding only another `if` is a chain; widen the condition or split the operation",
                ),
            );
            return None;
        }
        let verbs = wire.verbs();
        if verbs.len() != 1 {
            let said = wire
                .keys()
                .into_iter()
                .map(|key| format!("'{key}'"))
                .collect::<Vec<_>>()
                .join(", ");
            self.diags.error(
                code::SURFACE_BAD_VALUE,
                here.clone(),
                format!(
                    "a statement of '{owner}' must spell exactly one verb: {}",
                    statement::VERBS.join(", ")
                ) + &format!("; it carries {said}"),
            );
            return None;
        }
        let verb = verbs[0];
        let allowed = Self::operands(verb);
        for key in wire.keys() {
            if key != verb && !allowed.contains(&key) {
                let takes = if allowed.is_empty() {
                    format!("'{verb}' takes no other key")
                } else {
                    format!("'{verb}' takes {}", allowed.join(", "))
                };
                self.diags.error(
                    code::SURFACE_UNKNOWN_FIELD,
                    here.clone(),
                    format!("'{key}' is not a key of a '{verb}' statement; {takes}"),
                );
                return None;
            }
        }
        match verb {
            "find" => {
                let named = wire.find.as_deref().expect("the verb was detected");
                let from = self.effect_named(verb, named, Wants::Either, here)?;
                let binding = self.introduce(owner, wire.as_name.as_deref(), named, here)?;
                let r#where = match wire.r#where.as_deref() {
                    // Present but unparseable must not lower as absent: a `find` with no rule answers every
                    // instance, which is the one mistake in this grammar that turns a refusal into data.
                    Some(_) => Some(self.expression(wire.r#where.as_deref(), here, "where")?),
                    None => None,
                };
                Some(statement::Stmt::Find {
                    from,
                    binding,
                    r#where,
                })
            }
            "create" => {
                let named = wire.create.as_deref().expect("the verb was detected");
                let unit = self.effect_named(verb, named, Wants::Unit, here)?;
                let binding = self.introduce(owner, wire.as_name.as_deref(), named, here)?;
                Some(statement::Stmt::Create { unit, binding })
            }
            "set" => {
                let target = self.target(wire.set.as_deref(), verb, here, "set")?;
                let written = self.required(wire.to.as_deref(), verb, "to", here)?;
                let value = self.expression(Some(written), here, "to")?;
                Some(statement::Stmt::Set { target, value })
            }
            "unset" => Some(statement::Stmt::Unset {
                target: self.target(wire.unset.as_deref(), verb, here, "unset")?,
            }),
            "erase" => {
                let named = wire.erase.as_deref().expect("the verb was detected");
                self.name_check(named, "erased name", here.clone());
                Some(statement::Stmt::Erase {
                    target: named.into(),
                })
            }
            "link" | "unlink" => {
                let named = if verb == "link" {
                    wire.link.as_deref()
                } else {
                    wire.unlink.as_deref()
                }
                .expect("the verb was detected");
                let relation = self.effect_named(verb, named, Wants::Relation, here)?;
                let from = self.required(wire.from.as_deref(), verb, "from", here)?;
                let to = self.required(wire.to.as_deref(), verb, "to", here)?;
                self.name_check(from, "link endpoint", here.clone());
                self.name_check(to, "link endpoint", here.clone());
                let (from, to) = (from.into(), to.into());
                Some(if verb == "link" {
                    statement::Stmt::Link { relation, from, to }
                } else {
                    statement::Stmt::Unlink { relation, from, to }
                })
            }
            "if" => {
                let cond = self.expression(wire.r#if.as_deref(), here, "if")?;
                let Some(then) = wire.then.as_deref() else {
                    self.diags.error(
                        code::SURFACE_MISSING_FIELD,
                        here.clone(),
                        format!("an 'if' statement of '{owner}' needs a 'then' branch"),
                    );
                    return None;
                };
                if then.is_empty() {
                    self.diags.error(
                        code::SURFACE_BAD_VALUE,
                        here.clone(),
                        "an 'if' with no statement in its 'then' branch decides nothing",
                    );
                    return None;
                }
                Some(statement::Stmt::If {
                    cond,
                    then: self.branch(then, owner, depth + 1, here, "then"),
                    otherwise: match wire.else_branch.as_deref() {
                        Some(items) => self.branch(items, owner, depth + 1, here, "else"),
                        None => Vec::new(),
                    },
                })
            }
            "refuse" => {
                let when = self.expression(wire.refuse.as_deref(), here, "refuse")?;
                let message = wire
                    .message
                    .clone()
                    .unwrap_or_else(|| format!("'{owner}' refused this call"))
                    .into_boxed_str();
                Some(statement::Stmt::Refuse { when, message })
            }
            "return" => {
                let names = wire.r#return.as_deref().unwrap_or_default();
                if names.is_empty() {
                    self.diags.error(
                        code::SURFACE_BAD_VALUE,
                        here.clone(),
                        format!("a 'return' statement of '{owner}' names nothing to return"),
                    );
                    return None;
                }
                for name in names {
                    self.name_check(name, "returned name", here.clone());
                }
                Some(statement::Stmt::Return {
                    values: names.iter().map(|name| name.as_str().into()).collect(),
                })
            }
            other => unreachable!("{other} is not in statement::VERBS"),
        }
    }

    /// A declared effect a statement names, refused when the verb cannot act on what the name turned out to
    /// denote. `find` takes either half because scanning a relation reaches the edges themselves, which is
    /// how a cart line's own attributes become readable.
    fn effect_named(
        &mut self,
        verb: &str,
        named: &str,
        wants: Wants,
        here: &Loc,
    ) -> Option<statement::EffectRef> {
        let effect = self.effect(named, here.clone())?;
        let got = match effect {
            Effect::Unit(_) => Wants::Unit,
            Effect::Relation(_) => Wants::Relation,
        };
        if !wants.accepts(got) {
            let remedy = match wants {
                Wants::Unit => format!("'{named}' is a relation; '{verb}' needs a unit"),
                Wants::Relation => {
                    format!("'{named}' is a unit; '{verb}' needs a relation, which names both ends")
                }
                Wants::Either => unreachable!("either half passes"),
            };
            self.diags
                .error(code::SURFACE_BAD_VALUE, here.clone(), remedy);
            return None;
        }
        Some(statement::EffectRef {
            effect,
            name: named.into(),
        })
    }

    /// Resolve the name a statement introduces: the `as` the author wrote, or the effect's own name when they
    /// wrote none, so that `{"find": "stock"}` is readable as `stock.price` afterwards.
    fn introduce(
        &mut self,
        owner: &str,
        written: Option<&str>,
        fallback: &str,
        here: &Loc,
    ) -> Option<statement::Binding> {
        let name = written.unwrap_or(fallback);
        self.name_check(name, "binding", here.clone());
        // Interned, never declared: two operations may both bind `row`, and neither claim is a fact about
        // the application the way a unit is. The path carries the operation because a binding is only unique
        // within one body.
        let path = self.path(Kind::Local, &format!("{owner}.{name}"));
        match self.symbols.intern(&path) {
            Ok(id) => Some(statement::Binding {
                id,
                name: name.into(),
            }),
            Err(_) => {
                self.diags.error(
                    code::IDENTITY_INVALID_NAME,
                    here.clone(),
                    format!("'{name}' cannot be a name inside the body of '{owner}'"),
                );
                None
            }
        }
    }

    /// A `set`/`unset` target, parsed by the one path grammar every other rule uses. Only the root is left
    /// unresolved, because which statement introduced `row` is a question about the whole body.
    fn target(&mut self, text: Option<&str>, verb: &str, here: &Loc, key: &str) -> Option<Path> {
        let expr = self.expression(text, here, key)?;
        let ExprKind::Path(path) = expr.kind else {
            self.diags.error(
                code::SURFACE_BAD_VALUE,
                here.clone(),
                format!(
                    "the '{verb}' target of a statement must be a dotted path like 'row.quantity', not a \
                     rule that computes a value"
                ),
            );
            return None;
        };
        if path.segments.len() < 2 {
            self.diags.error(
                code::SURFACE_BAD_VALUE,
                here.clone(),
                format!(
                    "'{}' names no stored field; a '{verb}' target is a name and a property, as \
                     'row.quantity' is",
                    path.joined()
                ),
            );
            return None;
        }
        Some(path)
    }

    /// An operand the verb requires. Absent is a refusal rather than a default: a `set` with no `to` would
    /// store nothing, and a silent no-op is exactly the behaviour change this format exists to prevent.
    fn required<'w>(
        &mut self,
        text: Option<&'w str>,
        verb: &str,
        key: &str,
        here: &Loc,
    ) -> Option<&'w str> {
        match text {
            Some(value) => Some(value),
            None => {
                self.diags.error(
                    code::SURFACE_MISSING_FIELD,
                    here.clone(),
                    format!("a '{verb}' statement needs '{key}'"),
                );
                None
            }
        }
    }

    fn field(
        &mut self,
        wire: &PropSpec,
        owner: &str,
        direction: &str,
        index: usize,
        location: &Loc,
    ) -> Option<FieldIr> {
        self.name_check(&wire.name, "operation field", location.clone());
        // Position is part of the identity: an operation's arguments are a tuple, and reordering
        // them is a breaking change that must not look like a rename.
        let path = self.path(
            Kind::Field,
            &format!("{owner}.{direction}{index}.{}", wire.name),
        );
        let id = self.declare(&path, location.clone(), "operation field", &wire.name)?;
        let type_ = self.lower_type(&wire.ty, location.clone())?;
        // Three property-only keys are reachable here because an operation field is declared with the same
        // shape as a property. Accepting them and dropping them would leave an author believing an argument
        // had a default: an argument is supplied by a caller or it is absent, which `required` already says.
        for (key, present) in [
            ("unique", wire.unique),
            ("default", wire.default.is_some()),
            ("derived", wire.derived.is_some()),
        ] {
            if present {
                self.diags.error(
                    code::SURFACE_UNKNOWN_FIELD,
                    location.push(Key::name(key)),
                    format!(
                        "'{key}' belongs to a stored property; an operation {direction}put of '{owner}' \
                         cannot declare it"
                    ),
                );
            }
        }
        let min = wire
            .min
            .as_ref()
            .and_then(|json| self.literal(json, &type_, location.clone()));
        let max = wire
            .max
            .as_ref()
            .and_then(|json| self.literal(json, &type_, location.clone()));
        Some(FieldIr {
            id,
            name: wire.name.clone().into_boxed_str(),
            type_,
            required: wire.required,
            min,
            max,
            doc: wire.doc.clone().map(|d| d.into_boxed_str()),
        })
    }

    fn capability(
        &mut self,
        wire: &crate::definition::surface::CapabilityWire,
    ) -> Option<CapabilityIr> {
        let location = Loc::field(["capabilities", &wire.name]);
        self.name_check(&wire.name, "capability", location.clone());
        let id = self.declare(
            &self.path(Kind::Capability, &wire.name),
            location.clone(),
            "capability",
            &wire.name,
        )?;
        let operations = wire
            .operations
            .iter()
            .map(|name| self.reference(Kind::Operation, name, location.clone()))
            .collect();
        Some(CapabilityIr {
            id,
            name: wire.name.clone().into_boxed_str(),
            operations,
            doc: wire.doc.clone().map(|d| d.into_boxed_str()),
        })
    }

    fn view(&mut self, wire: &crate::definition::surface::ViewWire) -> Option<ViewIr> {
        let location = Loc::field(["views", &wire.name]);
        self.name_check(&wire.name, "view", location.clone());
        let id = self.declare(
            &self.path(Kind::View, &wire.name),
            location.clone(),
            "view",
            &wire.name,
        )?;
        let kind = match wire.kind.as_deref() {
            None => ViewKind::List,
            Some(text) => match ViewKind::parse(text) {
                Some(kind) => kind,
                None => {
                    self.diags.error(
                        code::SURFACE_BAD_VALUE,
                        location.push(Key::name("kind")),
                        format!("'{text}' is not a view kind; use list, detail or form"),
                    );
                    ViewKind::List
                }
            },
        };
        let mut elements = Vec::new();
        for (index, element) in wire.elements.iter().enumerate() {
            if let Some(lowered) = self.element(wire.name.as_str(), element, index) {
                elements.push(lowered);
            }
        }
        Some(ViewIr {
            id,
            name: wire.name.clone().into_boxed_str(),
            unit: self.reference(Kind::Unit, &wire.unit, location.clone()),
            kind,
            elements,
            doc: wire.doc.clone().map(|d| d.into_boxed_str()),
        })
    }

    fn element(&mut self, view: &str, wire: &ElementWire, index: usize) -> Option<ElementIr> {
        let location = Loc::field(["views", view, "elements", &index.to_string()]);
        let Some(kind) = ElementKind::parse(&wire.kind) else {
            self.diags.error(
                code::WIDGET_UNSUPPORTED,
                location.clone(),
                format!("'{}' is not a renderable element kind", wire.kind),
            );
            return None;
        };
        let slug = wire
            .name
            .clone()
            .unwrap_or_else(|| format!("{}#{index}", wire.kind));
        let id = self.declare(
            &self.path(Kind::Element, &format!("{view}.{slug}")),
            location.clone(),
            "experience element",
            &slug,
        )?;
        let bind = self.expression(wire.bind.as_deref(), &location, "bind");
        let operation = wire
            .operation
            .as_deref()
            .map(|name| self.reference(Kind::Operation, name, location.clone()));
        Some(ElementIr {
            id,
            kind,
            label: wire.label.clone().map(|l| l.into_boxed_str()),
            bind,
            writable: wire.writable,
            operation,
        })
    }

    /// One declared step from an earlier version. Lowering decides *what the author named*; whether the step can
    /// be walked is the [alias table](crate::lifecycle::alias)'s question, asked against a real store.
    fn migration(&mut self, wire: &MigrationWire, index: usize) -> Option<Migration> {
        let here = Loc::field(["migrations", &index.to_string()]);
        let from = self.migration_version("source", &wire.from, &here)?;
        let to = self.migration_version("target", &wire.to, &here)?;
        let mut renames = Vec::new();
        for (step, rename) in wire.renames.iter().enumerate() {
            let location = Loc::field([
                "migrations",
                &index.to_string(),
                "renames",
                &step.to_string(),
            ]);
            if let Some(lowered) = self.rename(rename, &location) {
                renames.push(lowered);
            }
        }
        // Canonical order, as every other list in the IR is: the renames in one step are independent of each
        // other, so the order they were typed in must not reach a dump, a fingerprint or a rewrite.
        renames.sort_by_key(|rename| {
            (
                self.symbols.path(rename.from).unwrap_or("").to_string(),
                self.symbols.path(rename.to).unwrap_or("").to_string(),
            )
        });
        Some(Migration { from, to, renames })
    }

    /// One of a migration's two versions.
    ///
    /// Parsed rather than interned, because a version is not a concept: it is a point the step joins, and the
    /// application's own version stays the only one that reaches an identity.
    fn migration_version(&mut self, field: &str, text: &str, here: &Loc) -> Option<AppVersion> {
        match AppVersion::parse(text) {
            Some(parsed) => Some(parsed),
            None => {
                self.diags.error(
                    code::VERSION_INVALID,
                    here.push(Key::name(field)),
                    format!(
                        "a migration's {field} version '{text}' must be MAJOR.MINOR.PATCH, like the \
                         application's own"
                    ),
                );
                None
            }
        }
    }

    /// One rename, resolved to the two identities it moves between.
    ///
    /// The target decides the kind, because the target is the side this version declares; the source is then
    /// interned under the *same* kind, which is what makes a rename a move of one concept rather than the
    /// replacement of a concept by an unrelated one. A rename that crosses kinds — `product.stock` to
    /// `warehouse`, say — cannot be resolved at all here, and the alias table refuses the pair it is given.
    fn rename(&mut self, wire: &RenameWire, location: &Loc) -> Option<Rename> {
        self.name_check(&wire.from, "renamed concept", location.clone());
        self.name_check(&wire.to, "renaming target", location.clone());
        let kind = self.rename_shape(&wire.to, location);
        Some(Rename {
            kind,
            from: self.reference(kind, &wire.from, location.clone()),
            to: self.reference(kind, &wire.to, location.clone()),
        })
    }

    /// Which kind of declared concept a rename's spelling denotes.
    ///
    /// Resolved by existence rather than by syntax, because the spellings collide by design: `catalog` is a view
    /// and a unit for all the document says, and `a.b` is how a property, an attribute and a named element are
    /// all written. A name two kinds claim is refused exactly the way [`effect`] refuses an unqualified unit that
    /// is also a relation, and a name no kind claims keeps the shape it has — the dangling reference is recorded
    /// and the validator reports it by name, which is the policy this pass follows everywhere else.
    ///
    /// [`effect`]: Lower::effect
    fn rename_shape(&mut self, spelling: &str, location: &Loc) -> Kind {
        const SHAPES: [Kind; 6] = [
            Kind::Unit,
            Kind::Relation,
            Kind::View,
            Kind::Property,
            Kind::Attribute,
            Kind::Element,
        ];
        let guess = if spelling.contains('.') {
            Kind::Property
        } else {
            Kind::Unit
        };
        let matched = SHAPES
            .into_iter()
            .filter(|kind| self.declared.contains(&(*kind, spelling.to_string())))
            .collect::<Vec<_>>();
        match matched.as_slice() {
            [] => guess,
            [one] => *one,
            many => {
                self.diags.error(
                    code::IDENTITY_CONFLICT,
                    location.clone(),
                    format!(
                        "a rename of '{spelling}' is unclear: it is {} here",
                        many.iter()
                            .map(|kind| concept(*kind))
                            .collect::<Vec<_>>()
                            .join(" and ")
                    ),
                );
                guess
            }
        }
    }

    /// Resolve a name that may denote either a unit or a relation.
    fn effect(&mut self, name: &str, location: Loc) -> Option<Effect> {
        let (kind_hint, bare) = match name.split_once(':') {
            Some(("unit", rest)) => (Some(Kind::Unit), rest),
            Some(("rel", rest)) => (Some(Kind::Relation), rest),
            Some((other, _)) => {
                self.diags.error(
                    code::SURFACE_BAD_VALUE,
                    location,
                    format!("'{name}' uses the qualifier '{other}'; use 'unit:' or 'rel:'"),
                );
                return None;
            }
            None => (None, name),
        };
        let is_unit = self.unit_names.contains(bare);
        let is_relation = self.relation_names.contains(bare);
        match kind_hint {
            Some(Kind::Unit) => Some(Effect::Unit(self.reference(Kind::Unit, bare, location))),
            Some(Kind::Relation) => Some(Effect::Relation(self.reference(
                Kind::Relation,
                bare,
                location,
            ))),
            _ if is_unit && is_relation => {
                self.diags.error(
                    code::IDENTITY_CONFLICT,
                    location,
                    format!(
                        "'{bare}' is both a unit and a relation; qualify it with 'unit:' or 'rel:'"
                    ),
                );
                None
            }
            _ if is_unit => Some(Effect::Unit(self.reference(Kind::Unit, bare, location))),
            _ if is_relation => Some(Effect::Relation(self.reference(
                Kind::Relation,
                bare,
                location,
            ))),
            // Unresolvable: assume a unit so the validator can report the missing concept by
            // name instead of the whole declaration vanishing.
            _ => Some(Effect::Unit(self.reference(Kind::Unit, bare, location))),
        }
    }

    fn expression(&mut self, text: Option<&str>, location: &Loc, field: &str) -> Option<Expr> {
        let text = text?;
        match expression::parse(text) {
            Ok(parsed) => Some(parsed),
            Err(failure) => {
                let mut keys = location_keys(location).unwrap_or_default();
                keys.extend(field.split('.').map(Key::name));
                let mut diagnostic = Diagnostic::error(
                    failure.code,
                    Loc::expr(keys, failure.offset),
                    failure.message,
                );
                if let Some(hint) = failure.hint {
                    diagnostic = diagnostic.with_hint(hint);
                }
                self.diags.push(diagnostic);
                None
            }
        }
    }

    fn lower_type(&mut self, wire: &TypeSpecWire, location: Loc) -> Option<Type> {
        let (name, fields) = wire.parts();
        let name = name.trim();
        let optional = wire.optional_flag();
        let scale = fields.and_then(|f| f.scale);
        let max = fields.and_then(|f| f.max);
        let head = name.strip_suffix('?').unwrap_or(name);
        let lowered = self.scalar(head, scale, max, fields, location.clone())?;
        if !optional {
            return Some(lowered);
        }
        if matches!(lowered, Type::List(_)) {
            self.diags.error(
                code::SURFACE_BAD_VALUE,
                location,
                "a list may not be optional as a whole; an absent list and an empty list are different facts",
            );
            return Some(lowered);
        }
        Some(lowered.optional())
    }

    fn scalar(
        &mut self,
        name: &str,
        scale: Option<u8>,
        max: Option<u32>,
        fields: Option<&crate::definition::surface::TypeWire>,
        location: Loc,
    ) -> Option<Type> {
        // Shorthand parameters: "decimal(2)", "text(64)", "bytes(1024)".
        let (head, parameter) = match name.split_once('(') {
            Some((head, rest)) => (head, Some(rest.trim_end_matches(')'))),
            None => (name, None),
        };
        match head {
            "bool" | "int" | "date" | "timestamp" => {
                if let Some(text) = parameter {
                    self.diags.error(
                        code::SURFACE_BAD_VALUE,
                        location,
                        format!("'{head}({text})' is not a type; '{head}' takes no parameter"),
                    );
                    return None;
                }
                Some(match head {
                    "bool" => Type::Bool,
                    "int" => Type::Int,
                    "date" => Type::Date,
                    _ => Type::Timestamp,
                })
            }
            "text" | "bytes" => {
                let limit = match parameter {
                    None => max,
                    Some(text) => match text.parse::<u32>() {
                        Ok(0) | Err(_) => {
                            self.diags.error(
                                code::SURFACE_BAD_VALUE,
                                location,
                                format!("'{head}({text})' needs a positive character limit"),
                            );
                            return None;
                        }
                        Ok(value) => Some(value),
                    },
                };
                Some(match head {
                    "text" => Type::Text { max: limit },
                    _ => Type::Bytes { max: limit },
                })
            }
            "decimal" => {
                let from_parameter = match parameter {
                    None => None,
                    Some(text) => {
                        match text.parse::<u8>() {
                            Ok(value) if value <= MAX_DECIMAL_SCALE => Some(value),
                            Ok(value) => {
                                self.diags.error(
                                code::SCALE_EXCEEDED,
                                location.clone(),
                                format!("scale {value} exceeds the runtime limit {MAX_DECIMAL_SCALE}"),
                            );
                                return None;
                            }
                            Err(_) => {
                                self.diags.error(
                                    code::SURFACE_BAD_VALUE,
                                    location.clone(),
                                    format!("'{text}' is not a numeric scale"),
                                );
                                return None;
                            }
                        }
                    }
                };
                let chosen = from_parameter.or(scale);
                match chosen {
                    Some(value) if value <= MAX_DECIMAL_SCALE => Some(Type::Decimal(value)),
                    Some(value) => {
                        self.diags.error(
                            code::SCALE_EXCEEDED,
                            location,
                            format!("scale {value} exceeds the runtime limit {MAX_DECIMAL_SCALE}"),
                        );
                        None
                    }
                    None => {
                        self.diags.error(
                            code::SURFACE_MISSING_FIELD,
                            location,
                            "a decimal must declare its scale, because scale is part of its type",
                        );
                        None
                    }
                }
            }
            "enum" => {
                let variants: Vec<Box<str>> = fields
                    .map(|f| {
                        f.values
                            .iter()
                            .map(|v| v.clone().into_boxed_str())
                            .collect()
                    })
                    .unwrap_or_default();
                if variants.is_empty() {
                    self.diags.error(
                        code::ENUM_EMPTY,
                        location,
                        "an enum must declare at least one variant",
                    );
                    return Some(Type::Error);
                }
                Some(Type::Enum {
                    variants: variants.into_boxed_slice(),
                })
            }
            "unit" => {
                let Some(target) = fields.and_then(|f| f.unit.clone()) else {
                    self.diags.error(
                        code::SURFACE_MISSING_FIELD,
                        location,
                        "a reference must name the unit it points at",
                    );
                    return Some(Type::Error);
                };
                let id = self.reference(Kind::Unit, &target, location);
                Some(Type::Unit(id))
            }
            "list" => {
                let Some(item) = fields.and_then(|f| f.item.clone()) else {
                    self.diags.error(
                        code::SURFACE_MISSING_FIELD,
                        location,
                        "a list must declare its element type",
                    );
                    return Some(Type::Error);
                };
                let inner = self.lower_type(&TypeSpecWire::Full(*item), location.clone())?;
                if matches!(inner, Type::Optional(_)) {
                    self.diags.error(
                        code::SURFACE_BAD_VALUE,
                        location,
                        "a list element may not be optional; absence inside a collection has no defined order semantics",
                    );
                    return Some(Type::Error);
                }
                Some(Type::List(Box::new(inner)))
            }
            other => {
                self.diags.error(
                    code::SURFACE_BAD_VALUE,
                    location,
                    format!("'{other}' is not a UAR type"),
                );
                None
            }
        }
    }

    /// Convert a JSON literal into a typed value, refusing anything inexact.
    fn literal(&mut self, json: &serde_json::Value, type_: &Type, location: Loc) -> Option<Value> {
        let target = type_.inner();
        match json {
            serde_json::Value::Null => {
                self.diags.warning(
                    code::SURFACE_BAD_VALUE,
                    location,
                    "null means 'not declared'; omit the field instead of assigning null",
                );
                None
            }
            serde_json::Value::Bool(b) => match target {
                Type::Bool => Some(Value::Bool(*b)),
                other => self.mismatch(other, Value::Bool(*b), location),
            },
            serde_json::Value::Number(number) => {
                if let Some(int) = number.as_i64() {
                    return match target {
                        Type::Int => Some(Value::Int(int)),
                        Type::Decimal(scale) => {
                            Decimal::from_i64(int).rescale(*scale).map(Value::Decimal)
                        }
                        // Deliberately refused: a sku written `123` must not equal one written
                        // `"123"` or `"0123"`, and silently stringifying would make uniqueness
                        // depend on how a JSON parser happened to print the number.
                        Type::Text { .. } => {
                            self.diags.error(
                                code::TYPE_MISMATCH,
                                location,
                                format!(
                                    "{number} is a number; a text value must be written in quotes"
                                ),
                            );
                            None
                        }
                        other => self.mismatch(other, Value::Int(int), location),
                    };
                }
                // Reached only for a literal with a fractional part. Converting it through f64
                // would mint a value the author did not write.
                self.diags.error(
                    code::FLOAT_LITERAL,
                    location,
                    format!("'{number}' is a JSON floating-point number and cannot be exact"),
                );
                None
            }
            serde_json::Value::String(text) => {
                match target {
                    Type::Text { .. } => Some(Value::text(text.clone())),
                    Type::Enum { .. } => Some(Value::Enum(text.clone().into_boxed_str())),
                    Type::Decimal(scale) => match Decimal::parse(text) {
                        Some(value) if value.scale() <= *scale => Some(Value::Decimal(value)),
                        Some(value) => {
                            self.diags.error(
                            code::SCALE_EXCEEDED,
                            location,
                            format!("'{text}' has {} fractional digits, the property allows {scale}", value.scale()),
                        );
                            None
                        }
                        None => {
                            self.diags.error(
                                code::TYPE_MISMATCH,
                                location,
                                format!("'{text}' is not a decimal number"),
                            );
                            None
                        }
                    },
                    Type::Date => match Date::parse_iso(text) {
                        Some(date) => Some(Value::Date(date)),
                        None => {
                            self.diags.error(
                                code::TYPE_MISMATCH,
                                location,
                                format!("'{text}' is not a YYYY-MM-DD date"),
                            );
                            None
                        }
                    },
                    Type::Timestamp => match Timestamp::parse_iso(text) {
                        Some(stamp) => Some(Value::Timestamp(stamp)),
                        None => {
                            self.diags.error(
                                code::TYPE_MISMATCH,
                                location,
                                format!("'{text}' is not an ISO-8601 timestamp"),
                            );
                            None
                        }
                    },
                    Type::Bool => match text.as_str() {
                        "true" => Some(Value::Bool(true)),
                        "false" => Some(Value::Bool(false)),
                        _ => self.mismatch(target, Value::text(text.clone()), location),
                    },
                    Type::Bytes { .. } => {
                        self.diags.error(
                            code::SURFACE_BAD_VALUE,
                            location,
                            "a bytes default must be written as an array of 0-255 integers",
                        );
                        None
                    }
                    Type::Int => match text.parse::<i64>() {
                        Ok(int) => Some(Value::Int(int)),
                        Err(_) => self.mismatch(target, Value::text(text.clone()), location),
                    },
                    other => {
                        self.diags.error(
                            code::TYPE_MISMATCH,
                            location,
                            format!("'{text}' cannot be a {}", other.label()),
                        );
                        None
                    }
                }
            }
            serde_json::Value::Array(items) => match target {
                Type::List(item_type) => {
                    let mut values = Vec::with_capacity(items.len());
                    for (index, item) in items.iter().enumerate() {
                        let field = location.push(Key::Index(index));
                        let value = self.literal(item, item_type, field)?;
                        values.push(value);
                    }
                    Some(Value::List(values.into_boxed_slice()))
                }
                Type::Bytes { max } => {
                    let mut bytes = Vec::with_capacity(items.len());
                    for (index, item) in items.iter().enumerate() {
                        let field = location.push(Key::Index(index));
                        match item.as_u64() {
                            Some(value) if value <= 255 => bytes.push(value as u8),
                            _ => {
                                self.diags.error(
                                    code::TYPE_MISMATCH,
                                    field,
                                    "a bytes literal is an array of integers from 0 to 255",
                                );
                                return None;
                            }
                        }
                    }
                    if max.is_some_and(|limit| bytes.len() as u32 > limit) {
                        self.diags.error(
                            code::RANGE_INVALID,
                            location,
                            format!("{} bytes exceeds the declared limit", bytes.len()),
                        );
                        return None;
                    }
                    Some(Value::Bytes(bytes.into_boxed_slice()))
                }
                other => {
                    self.diags.error(
                        code::TYPE_MISMATCH,
                        location,
                        format!("a list literal cannot be assigned to {}", other.label()),
                    );
                    None
                }
            },
            serde_json::Value::Object(_) => {
                self.diags.error(
                    code::SURFACE_BAD_VALUE,
                    location,
                    "an object is not a value in UAR; declare a unit and relate it instead",
                );
                None
            }
        }
    }

    fn mismatch(&mut self, expected: &Type, got: Value, location: Loc) -> Option<Value> {
        self.diags.error(
            code::TYPE_MISMATCH,
            location,
            format!("{got} is not a valid {}", expected.label()),
        );
        None
    }
}

/// Recover the document key path from a `Loc::Field`, so a nested expression error can be
/// attributed to the declaration that contains it.
fn location_keys(location: &Loc) -> Option<Vec<Key>> {
    match location {
        Loc::Field(keys) => Some(keys.clone()),
        Loc::Expr { field, .. } => Some(field.clone()),
        _ => None,
    }
}

/// Identity of a path without claiming it exists. Used by tests and tooling.
pub fn peek_identity(app: &str, kind: Kind, name: &str) -> SymbolId {
    fingerprint(&canonical(app, kind, name))
}
