//! Milestone 1 integration: complete definitions through the complete front end.
//!
//! The unit tests inside `src/` prove each pass in isolation. These prove the thing an author
//! actually touches: a document goes in, and either an activatable IR comes out or every problem
//! is named by a stable code with a location that points at the offending declaration.
//!
//! Two properties matter more than coverage count:
//!
//! 1. **Every reserved diagnostic code has a trigger.** A code that can never be emitted is a
//!    promise the runtime cannot keep, and tools written against the list would be written for
//!    nothing. `every_rejection_code_has_a_trigger` walks the whole list.
//! 2. **Rejection is never silent and never a panic.** Malformed input must produce a diagnostic,
//!    because an application runtime that accepts a definition it cannot honour will fail later,
//!    against live state.

use serde_json::{Value, json};
use uar::diagnostic::{Diagnostic, Severity, code};

/// The smallest definition that must be accepted, and that every rejection case is a single edit
/// away from. Keeping the base clean is what lets a case assert *one* unexpected error: if a
/// mutation produced two diagnostics, the second would be evidence of a noisy rule.
fn base() -> Value {
    json!({
        "format": "uar/1",
        "app": { "name": "demo", "version": "0.1.0" },
        "units": [
            {
                "name": "thing",
                "properties": [
                    { "name": "label", "type": "text(32)", "required": true },
                    { "name": "count", "type": "int", "required": true, "default": 0 }
                ]
            }
        ]
    })
}

/// Step into a child for mutation. serde_json only indexes objects by key, so arrays are walked
/// by position here; a segment that is not in range is a broken test rather than a silent miss.
fn walk<'v>(node: &'v mut Value, key: &str) -> &'v mut Value {
    match node {
        Value::Array(items) => items
            .get_mut(
                key.parse::<usize>()
                    .expect("an array segment must be a position"),
            )
            .expect("position within the array"),
        other => &mut other[key],
    }
}

/// Assign at a dotted path. Missing object keys are created; a position equal to an array's length
/// appends, which is how a case adds a declaration without restating the whole document.
fn set(doc: &mut Value, path: &str, value: Value) {
    let mut keys = path.split('.').collect::<Vec<_>>();
    let last = keys.pop().expect("a path has at least one segment");
    let mut node = doc;
    for key in keys {
        node = walk(node, key);
    }
    match node {
        Value::Array(items) => match last.parse::<usize>() {
            Ok(index) if index < items.len() => items[index] = value,
            Ok(index) if index == items.len() => items.push(value),
            other => panic!(
                "position {other:?} is not reachable in an array of {}",
                items.len()
            ),
        },
        _ => node[last] = value,
    }
}

fn remove(doc: &mut Value, path: &str, key: &str) {
    let mut node = doc;
    for segment in path.split('.') {
        node = walk(node, segment);
    }
    node.as_object_mut()
        .expect("object")
        .remove(key)
        .expect("key exists");
}

/// Append to the array at a dotted path.
fn push(doc: &mut Value, path: &str, value: Value) {
    let mut node = doc;
    for segment in path.split('.') {
        node = walk(node, segment);
    }
    node.as_array_mut().expect("array").push(value);
}

/// The smallest command a body can be attached to: declared, protected by a capability, and granted the
/// writes its statements make. Named because a body case must report *one* problem — a document missing its
/// capability would report `UAR501` beside the defect under test, which the audit rightly calls a noisy rule.
fn guard(doc: &mut Value, operation: &str) {
    set(
        doc,
        "capabilities",
        json!([{ "name": "clerk", "operations": [operation] }]),
    );
    set(
        doc,
        "operations",
        json!([{ "name": operation, "mode": "command", "requires": "clerk",
             "reads": ["unit:thing"], "writes": ["unit:thing"] }]),
    );
}

fn lower(doc: &Value) -> (Option<uar::definition::ir::ApplicationIr>, Vec<Diagnostic>) {
    // The whole pipeline rather than the front end: milestone 2 added dependency analysis and image
    // generation, and a case list that stopped at the checker would prove those passes unreachable.
    let outcome = uar::pipeline(&doc.to_string());
    (outcome.ir, outcome.diagnostics.items().to_vec())
}

fn codes(items: &[Diagnostic], severity: Severity) -> Vec<&'static str> {
    items
        .iter()
        .filter(|item| item.severity == severity)
        .map(|item| item.code)
        .collect()
}

fn errors(items: &[Diagnostic]) -> Vec<&'static str> {
    codes(items, Severity::Error)
}

fn warnings(items: &[Diagnostic]) -> Vec<&'static str> {
    codes(items, Severity::Warning)
}

struct Case {
    code: &'static str,
    /// The authoring mistake, stated so that a failing case reads as a sentence.
    what: &'static str,
    /// `Warning` for the rules that advise rather than block, which must still be reported.
    severity: Severity,
    /// Codes that may legitimately accompany this one because they describe the same mistake from
    /// a second angle. Empty for every case where the rule must stand alone.
    extra_ok: &'static [&'static str],
    doc: Value,
}

fn case(code: &'static str, what: &'static str, mutate: impl Fn(&mut Value)) -> Case {
    let mut doc = base();
    mutate(&mut doc);
    Case {
        code,
        what,
        severity: Severity::Error,
        extra_ok: &[],
        doc,
    }
}

/// A case whose rule is reported together with a root cause, so the root cause is not a defect.
fn case_with_extra(
    code: &'static str,
    what: &'static str,
    extra: &'static [&'static str],
    mutate: impl Fn(&mut Value),
) -> Case {
    let mut item = case(code, what, mutate);
    item.extra_ok = extra;
    item
}

fn advisory(code: &'static str, what: &'static str, mutate: impl Fn(&mut Value)) -> Case {
    let mut item = case(code, what, mutate);
    item.severity = Severity::Warning;
    item
}

/// A unit whose only property is `label`, ready to be given a problem type.
fn property(spec: impl Into<Value>) -> Value {
    json!({ "name": "extra", "type": spec.into() })
}

fn cases() -> Vec<Case> {
    let mut all: Vec<Case> = Vec::new();

    // ------------------------------------------------------ identity and surface format
    all.push(case(
        code::SURFACE_MALFORMED,
        "a format tag this runtime cannot read",
        |d| {
            set(d, "format", json!("uar/2"));
        },
    ));
    all.push(case(
        code::SURFACE_UNKNOWN_FIELD,
        "a field that is not part of the format",
        |d| {
            set(d, "units.0.reqired", json!(true));
        },
    ));
    all.push(case(
        code::SURFACE_MISSING_FIELD,
        "a required field left out",
        |d| {
            remove(d, "app", "name");
        },
    ));
    all.push(case(
        code::SURFACE_BAD_VALUE,
        "a field holding the wrong kind of value",
        |d| {
            set(d, "app", json!("demo"));
        },
    ));
    all.push(case(
        code::FLOAT_LITERAL,
        "a JSON float, which cannot be exact",
        |d| {
            set(d, "units.0.properties.1.default", json!(1.5));
        },
    ));
    all.push(case(
        code::IDENTITY_CONFLICT,
        "two units with the same name",
        |d| {
            push(
                d,
                "units",
                json!({ "name": "thing", "properties": [property("int")] }),
            );
        },
    ));
    all.push(case(
        code::IDENTITY_INVALID_NAME,
        "a unit name that is not lowercase",
        |d| {
            set(d, "units.0.name", json!("Thing"));
        },
    ));
    all.push(case(
        code::VERSION_INVALID,
        "a version that is not MAJOR.MINOR.PATCH",
        |d| {
            set(d, "app.version", json!("1.0"));
        },
    ));
    all.push(advisory(
        code::EMPTY_UNIT,
        "an application that declares no units",
        |d| {
            set(d, "units", json!([]));
        },
    ));
    all.push(advisory(
        code::EMPTY_UNIT,
        "a unit that declares no properties",
        |d| {
            push(d, "units", json!({ "name": "hollow", "properties": [] }));
        },
    ));

    // ------------------------------------------------------ declared types
    all.push(case(
        code::UNKNOWN_UNIT,
        "a reference to a unit that is not declared",
        |d| {
            set(
                d,
                "units.0.properties.2",
                property(json!({ "type": "unit", "unit": "ghost" })),
            );
        },
    ));
    all.push(case(
        code::SCALE_EXCEEDED,
        "a decimal scale above the runtime limit",
        |d| {
            set(
                d,
                "units.0.properties.2",
                property(json!({ "type": "decimal", "scale": 20 })),
            );
        },
    ));
    all.push(case(
        code::SURFACE_MISSING_FIELD,
        "a decimal that never states its scale",
        |d| {
            set(
                d,
                "units.0.properties.2",
                property(json!({ "type": "decimal" })),
            );
        },
    ));
    all.push(case(code::ENUM_EMPTY, "an enum with no variants", |d| {
        set(
            d,
            "units.0.properties.2",
            property(json!({ "type": "enum", "values": [] })),
        );
    }));
    all.push(case(
        code::ENUM_DUPLICATE,
        "an enum that lists a variant twice",
        |d| {
            set(
                d,
                "units.0.properties.2",
                property(json!({ "type": "enum", "values": ["a", "a"] })),
            );
        },
    ));
    all.push(case(
        code::PROPERTY_UNIQUE_UNSUPPORTED,
        "uniqueness over a type with no index",
        |d| {
            set(
                d,
                "units.0.properties.2",
                json!({ "name": "flag", "type": "bool", "unique": true }),
            );
        },
    ));
    all.push(case(
        code::RANGE_INVALID,
        "bounds on a type that has no order",
        |d| {
            set(
                d,
                "units.0.properties.2",
                json!({ "name": "flag", "type": "bool", "min": true }),
            );
        },
    ));
    all.push(case(
        code::RANGE_INVALID,
        "a minimum above the maximum",
        |d| {
            set(
                d,
                "units.0.properties.2",
                json!({ "name": "limited", "type": "int", "min": 5, "max": 1 }),
            );
        },
    ));
    all.push(case(
        code::TYPE_MISMATCH,
        "a default that does not fit its type",
        |d| {
            set(
                d,
                "units.0.properties.2",
                json!({ "name": "n", "type": "int", "default": "abc" }),
            );
        },
    ));
    all.push(case(
        code::UNKNOWN_ENUM_VARIANT,
        "a rule comparing an enum to a variant it lacks",
        |d| {
            push(
                d,
                "units.0.properties",
                json!({ "name": "kind", "type": { "type": "enum", "values": ["a", "b"] } }),
            );
            set(
                d,
                "constraints",
                json!([{ "name": "impossible", "on": "unit:thing", "check": "kind == \"z\"" }]),
            );
        },
    ));
    all.push(advisory(
        code::PROPERTY_DERIVED_DEFAULT,
        "a derivation that can never see its default",
        |d| {
            set(
                d,
                "units.0.properties.2",
                json!({ "name": "twice", "type": "int", "derived": "count + 1", "default": 0 }),
            );
        },
    ));
    all.push(case(
        code::PROPERTY_UNIQUE_UNSUPPORTED,
        "uniqueness over a derived property",
        |d| {
            set(
                d,
                "units.0.properties.2",
                json!({ "name": "twice", "type": "int", "derived": "count + 1", "unique": true }),
            );
        },
    ));

    // ------------------------------------------------------ derivation and expressions
    all.push(case(
        code::UNKNOWN_PROPERTY,
        "a derivation naming a property that is not there",
        |d| {
            set(
                d,
                "units.0.properties.2",
                json!({ "name": "twice", "type": "int", "derived": "ghost + 1" }),
            );
        },
    ));
    all.push(case(
        code::TYPE_MISMATCH,
        "a derivation whose result type differs from the declaration",
        |d| {
            set(
                d,
                "units.0.properties.2",
                json!({ "name": "shout", "type": "int", "derived": "label" }),
            );
        },
    ));
    all.push(case(
        code::UNKNOWN_PROPERTY,
        "a derivation naming a relation that is not declared",
        |d| {
            set(
                d,
                "units.0.properties.2",
                json!({ "name": "total", "type": "int", "derived": "sum(ghost.count)" }),
            );
        },
    ));
    all.push(case(
        code::DIVISION_ROUNDING_REQUIRED,
        "a bare '/' with no stated rounding",
        |d| {
            set(
                d,
                "units.0.properties.2",
                json!({ "name": "half", "type": "int", "derived": "count / 2" }),
            );
        },
    ));

    // ------------------------------------------------------ operation bodies (milestone 8)
    // A statement is the only place in this format where a value is a program, so the refusals here are
    // about shape rather than meaning: one verb, that verb's own operands, and a nesting this build will read.
    all.push(case(
        code::SURFACE_BAD_VALUE,
        "a statement that spells two verbs",
        |d| {
            guard(d, "restock");
            set(
                d,
                "operations.0.body",
                json!([{ "find": "thing", "create": "thing" }]),
            );
        },
    ));
    all.push(case(
        code::SURFACE_UNKNOWN_FIELD,
        "an operand borrowed from another verb",
        |d| {
            guard(d, "restock");
            set(
                d,
                "operations.0.body",
                json!([{ "set": "row.count", "where": "count > 0" }]),
            );
        },
    ));
    all.push(case(
        code::SURFACE_MISSING_FIELD,
        "a set with no value to store",
        |d| {
            guard(d, "restock");
            set(d, "operations.0.body", json!([{ "set": "row.count" }]));
        },
    ));
    all.push(case(
        code::SURFACE_BAD_VALUE,
        "a create naming a relation, which has no single instance to make",
        |d| {
            push(
                d,
                "units",
                json!({ "name": "holder", "properties": [
                    { "name": "name", "type": "text(32)", "required": true }
                ]}),
            );
            set(
                d,
                "relations",
                json!([{ "name": "owns", "from": "holder", "to": "thing", "cardinality": "1:n" }]),
            );
            guard(d, "restock");
            set(d, "operations.0.body", json!([{ "create": "owns" }]));
        },
    ));
    all.push(case(
        code::SURFACE_BAD_VALUE,
        "a set target that computes instead of naming",
        |d| {
            guard(d, "restock");
            set(
                d,
                "operations.0.body",
                json!([{ "set": "count + 1", "to": "1" }]),
            );
        },
    ));
    all.push(case(
        code::SURFACE_BAD_VALUE,
        "a set target that names no property",
        |d| {
            guard(d, "restock");
            set(d, "operations.0.body", json!([{ "set": "row", "to": "1" }]));
        },
    ));
    all.push(case(
        code::SURFACE_BAD_VALUE,
        "an if whose then branch holds nothing to do",
        |d| {
            guard(d, "restock");
            set(
                d,
                "operations.0.body",
                json!([{ "if": "count > 0", "then": [] }]),
            );
        },
    ));
    all.push(case(
        code::SURFACE_MISSING_FIELD,
        "an if with no then branch at all",
        |d| {
            guard(d, "restock");
            set(d, "operations.0.body", json!([{ "if": "count > 0" }]));
        },
    ));
    all.push(case(
        code::SURFACE_BAD_VALUE,
        "a statement with no verb, only operands",
        |d| {
            guard(d, "restock");
            set(d, "operations.0.body", json!([{ "as": "row" }]));
        },
    ));
    all.push(case(
        code::SURFACE_UNKNOWN_FIELD,
        "a misspelled verb, refused as an unknown key rather than as a verbless statement",
        |d| {
            guard(d, "restock");
            set(d, "operations.0.body", json!([{ "fnd": "thing" }]));
        },
    ));
    all.push(case(
        code::OPERATION_BODY_TOO_DEEP,
        "a body whose `if` branches nest past the limit",
        |d| {
            // Seventeen levels, each deciding nothing but which nesting to enter next. The format can spell
            // it; this build refuses it, because lowering walks the nesting recursively and an author is
            // entitled to an error rather than a stack overflow. The conditions read an argument, so that
            // the depth is the only thing wrong with the body.
            let limit = uar::definition::statement::MAX_DEPTH;
            let mut statement = json!({ "refuse": "level > 0", "message": "too deep" });
            for level in 0..limit {
                statement = json!({ "if": format!("level > {level}"), "then": [statement] });
            }
            guard(d, "restock");
            set(
                d,
                "operations.0.inputs",
                json!([{ "name": "level", "type": "int", "required": true }]),
            );
            set(d, "operations.0.body", json!([statement]));
        },
    ));
    all.push(advisory(
        code::OPERATION_MUTATES_WITHOUT_BODY,
        "a command promising writes that states no body",
        |d| {
            // Every definition written before milestone 8 is in this state, which is why it advises.
            guard(d, "restock");
        },
    ));
    all.push(case(
        code::OPERATION_BODY_OUTSIDE_FOOTPRINT,
        "a body that creates an instance of a unit its writes never granted",
        |d| {
            push(
                d,
                "units",
                json!({ "name": "holder", "properties": [
                    { "name": "name", "type": "text(32)", "required": true }
                ]}),
            );
            guard(d, "restock");
            set(
                d,
                "operations.0.body",
                json!([{ "create": "holder", "as": "new" }]),
            );
        },
    ));
    all.push(case(
        code::OPERATION_BODY_UNDECLARED_READ,
        "a body that finds from a unit its signature never mentioned",
        |d| {
            push(
                d,
                "units",
                json!({ "name": "holder", "properties": [
                    { "name": "name", "type": "text(32)", "required": true }
                ]}),
            );
            guard(d, "restock");
            set(
                d,
                "operations.0.body",
                json!([{ "find": "holder", "as": "row" }]),
            );
        },
    ));
    all.push(case(
        code::OPERATION_OUTPUT_UNBOUND,
        "a signature declaring an output its body never fills",
        |d| {
            guard(d, "restock");
            set(
                d,
                "operations.0.outputs",
                json!([{ "name": "label", "type": "text(32)" }]),
            );
            set(
                d,
                "operations.0.body",
                json!([{ "find": "thing", "as": "row" }, { "set": "row.count", "to": "1" }]),
            );
        },
    ));
    all.push(case(
        code::OPERATION_OUTPUT_UNBOUND,
        "a body returning a row, which no output can be declared to hold",
        |d| {
            guard(d, "restock");
            set(
                d,
                "operations.0.outputs",
                json!([{ "name": "label", "type": "text(32)" }]),
            );
            set(
                d,
                "operations.0.body",
                json!([{ "find": "thing", "as": "row" }, { "return": ["row"] }]),
            );
        },
    ));
    all.push(case(
        code::OPERATION_BODY_UNKNOWN_NAME,
        "a statement writing to a row nothing ever found",
        |d| {
            guard(d, "restock");
            set(
                d,
                "operations.0.body",
                json!([{ "set": "row.count", "to": "1" }]),
            );
        },
    ));
    all.push(case(
        code::OPERATION_BODY_WRITES_DERIVED,
        "a body writing a property the definition derives",
        |d| {
            set(
                d,
                "units.0.properties.2",
                json!({ "name": "twice", "type": "int", "derived": "count * 2" }),
            );
            guard(d, "restock");
            set(
                d,
                "operations.0.body",
                json!([{ "find": "thing", "as": "row" }, { "set": "row.twice", "to": "row.count" }]),
            );
        },
    ));
    all.push(case(
        code::OPERATION_BODY_FIND_RULE,
        "a find whose rule tests two fields at once",
        |d| {
            guard(d, "restock");
            set(
                d,
                "operations.0.body",
                json!([{ "find": "thing", "as": "row", "where": "row.label == \"a\" and row.count == 1" }]),
            );
        },
    ));
    all.push(case(
        code::OPERATION_BODY_FIND_RULE,
        "a find whose rule is an ordering, which cannot single out one instance",
        |d| {
            guard(d, "restock");
            set(
                d,
                "operations.0.body",
                json!([{ "find": "thing", "as": "row", "where": "row.count > 1" }]),
            );
        },
    ));
    all.push(case(
        code::TYPE_INCOMPATIBLE_OPERAND,
        "adding a number to text",
        |d| {
            set(
                d,
                "units.0.properties.2",
                json!({ "name": "nope", "type": "text(32)", "derived": "label + 1" }),
            );
        },
    ));
    all.push(case(
        code::EXPR_UNEXPECTED_TOKEN,
        "an expression that stops mid-operator",
        |d| {
            set(
                d,
                "units.0.properties.2",
                json!({ "name": "nope", "type": "int", "derived": "count +" }),
            );
        },
    ));
    all.push(case(
        code::EXPR_UNTERMINATED,
        "a string literal that never closes",
        |d| {
            set(
                d,
                "units.0.properties.2",
                json!({ "name": "nope", "type": "text(32)", "derived": "\"abc" }),
            );
        },
    ));
    all.push(case(
        code::EXPR_UNKNOWN_FUNCTION,
        "a call to a function the grammar does not have",
        |d| {
            set(
                d,
                "units.0.properties.2",
                json!({ "name": "nope", "type": "int", "derived": "nope(count)" }),
            );
        },
    ));
    all.push(case(
        code::EXPR_ARITY,
        "a function given no argument",
        |d| {
            set(
                d,
                "units.0.properties.2",
                json!({ "name": "nope", "type": "int", "derived": "len()" }),
            );
        },
    ));
    all.push(case(
        code::EXPR_TOO_LONG,
        "an expression past the size limit",
        |d| {
            let long = vec!["true"; 1_000].join(" and ");
            set(
                d,
                "units.0.properties.2",
                json!({ "name": "nope", "type": "bool", "derived": long }),
            );
        },
    ));
    all.push(case(
        code::UNKNOWN_PROPERTY,
        "a path that walks further than one relation",
        |d| {
            set(
                d,
                "units.0.properties.2",
                json!({ "name": "nope", "type": "int", "derived": "label.a.b" }),
            );
        },
    ));

    // ---------------------------------------------------- declared migrations (milestone 8)
    // What the compiler decides about a migration is what is untrue *inside the document*: that a step joins two
    // versions, that it is stated once, that its targets are declared. Whether a step can be walked is a question
    // about a store, and `src/lifecycle/alias.rs` answers it there.
    all.push(case(
        code::VERSION_INVALID,
        "a migration version that is not MAJOR.MINOR.PATCH",
        |d| {
            set(d, "migrations", json!([{ "from": "0.2", "to": "0.1.0" }]));
        },
    ));
    all.push(case(
        code::VERSION_INVALID,
        "a migration that carries a version into itself",
        |d| {
            set(d, "migrations", json!([{ "from": "0.1.0", "to": "0.1.0" }]));
        },
    ));
    all.push(case(
        code::VERSION_INVALID,
        "a migration arriving at a version nothing here leaves",
        |d| {
            set(d, "migrations", json!([{ "from": "0.2.0", "to": "0.3.0" }]));
        },
    ));
    all.push(case(
        code::IDENTITY_CONFLICT,
        "one migration step declared twice",
        |d| {
            set(
                d,
                "migrations",
                json!([{ "from": "0.2.0", "to": "0.1.0" }, { "from": "0.2.0", "to": "0.1.0" }]),
            );
        },
    ));
    all.push(case(
        code::UNKNOWN_PROPERTY,
        "a rename onto a concept this version does not declare",
        |d| {
            set(
                d,
                "migrations",
                json!([{ "from": "0.2.0", "to": "0.1.0",
                          "renames": [{ "from": "thing.caption", "to": "thing.labelled" }] }]),
            );
        },
    ));

    // ------------------------------------------------------ relations
    all.push(case(
        code::RELATION_ENDPOINT_MISSING,
        "a relation reaching an undeclared unit",
        |d| {
            set(
                d,
                "relations",
                json!([{ "name": "owns", "from": "thing", "to": "ghost" }]),
            );
        },
    ));
    all.push(case(code::SELF_RELATION_UNSUPPORTED, "a relation that joins a unit to itself", |d| {
        set(d, "relations", json!([{ "name": "relates", "from": "thing", "to": "thing", "cardinality": "n:n" }]));
    }));
    all.push(case(code::RELATION_CASCADE_CYCLE, "a relation that cascades in both directions", |d| {
        push(d, "units", json!({ "name": "other", "properties": [property("int")] }));
        set(
            d,
            "relations",
            json!([{ "name": "owns", "from": "thing", "to": "other", "on_delete": "cascade", "on_delete_inverse": "cascade" }]),
        );
    }));
    all.push(advisory(code::RELATION_ATTRIBUTE_CONFLICT, "an edge that vanishes without leaving a fact", |d| {
        push(d, "units", json!({ "name": "other", "properties": [property("int")] }));
        set(
            d,
            "relations",
            json!([{ "name": "owns", "from": "thing", "to": "other", "cardinality": "1:1", "on_delete": "detach" }]),
        );
    }));
    all.push(case(
        code::RELATION_ATTRIBUTE_CONFLICT,
        "a relation rule that traverses itself",
        |d| {
            push(
                d,
                "units",
                json!({ "name": "other", "properties": [property("int")] }),
            );
            set(
                d,
                "relations",
                json!([{ "name": "owns", "from": "thing", "to": "other", "cardinality": "n:n",
                     "attributes": [property("int")] }]),
            );
            set(
                d,
                "constraints",
                json!([{ "name": "self_traversal", "on": "rel:owns", "check": "owns.count >= 0" }]),
            );
        },
    ));
    all.push(case(
        code::PROPERTY_UNIQUE_UNSUPPORTED,
        "uniqueness declared on a relationship attribute",
        |d| {
            push(
                d,
                "units",
                json!({ "name": "other", "properties": [property("int")] }),
            );
            set(
                d,
                "relations",
                json!([{ "name": "owns", "from": "thing", "to": "other", "cardinality": "1:n",
                     "attributes": [{ "name": "rank", "type": "int", "unique": true }] }]),
            );
        },
    ));

    // ------------------------------------------------------ constraints
    all.push(case(
        code::CONSTRAINT_ON_UNKNOWN,
        "a constraint attached to nothing",
        |d| {
            set(
                d,
                "constraints",
                json!([{ "name": "loose", "on": "unit:ghost", "check": "count >= 0" }]),
            );
        },
    ));
    all.push(case(
        code::CONSTRAINT_NOT_BOOLEAN,
        "a constraint that is not a condition",
        |d| {
            set(
                d,
                "constraints",
                json!([{ "name": "not_a_rule", "on": "unit:thing", "check": "label" }]),
            );
        },
    ));
    all.push(advisory(code::CONSTRAINT_UNREFERENCED, "a rule that only ever warns", |d| {
        set(
            d,
            "constraints",
            json!([{ "name": "soft", "on": "unit:thing", "check": "count >= 0", "severity": "warning" }]),
        );
    }));
    all.push(case(
        code::CONSTRAINT_SCOPE_MISSING,
        "'this' used where no instance is in scope",
        |d| {
            set(
                d,
                "constraints",
                json!([{ "name": "floating", "check": "is_set(this)" }]),
            );
        },
    ));
    all.push(case(
        code::UNKNOWN_RELATION,
        "a relation that reaches nothing from where it is named",
        |d| {
            push(
                d,
                "units",
                json!({ "name": "other", "properties": [property("int")] }),
            );
            set(
                d,
                "relations",
                json!([{ "name": "owns", "from": "thing", "to": "other", "cardinality": "1:n" }]),
            );
            set(
                d,
                "capabilities",
                json!([{ "name": "clerk", "operations": ["touch"] }]),
            );
            set(
                d,
                "operations",
                json!([{ "name": "touch", "mode": "command", "requires": "clerk",
                     "reads": ["unit:thing", "rel:owns"], "writes": ["unit:thing"],
                     "precondition": "exists(owns)" }]),
            );
        },
    ));

    // ------------------------------------------------------ operations and capabilities
    all.push(case(
        code::UNKNOWN_CAPABILITY,
        "an operation requiring a capability nobody grants",
        |d| {
            set(
                d,
                "operations",
                json!([{ "name": "touch", "mode": "command", "requires": "ghost",
                                     "writes": ["unit:thing"] }]),
            );
        },
    ));
    all.push(case(
        code::UNKNOWN_OPERATION,
        "a capability that grants a nonexistent operation",
        |d| {
            set(
                d,
                "capabilities",
                json!([{ "name": "clerk", "operations": ["ghost"] }]),
            );
        },
    ));
    all.push(case(
        code::OPERATION_EFFECT_UNKNOWN,
        "a footprint naming a unit that does not exist",
        |d| {
            set(
                d,
                "operations",
                json!([{ "name": "touch", "mode": "command", "requires": "clerk",
                                     "writes": ["unit:ghost"] }]),
            );
            set(
                d,
                "capabilities",
                json!([{ "name": "clerk", "operations": ["touch"] }]),
            );
        },
    ));
    all.push(case_with_extra(
        code::OPERATION_EFFECT_UNKNOWN,
        "a precondition reading past the declared footprint",
        &[code::UNKNOWN_PROPERTY],
        |d| {
            push(d, "units", json!({ "name": "other", "properties": [property("int")] }));
            set(d, "capabilities", json!([{ "name": "clerk", "operations": ["touch"] }]));
            set(
                d,
                "operations",
                json!([{ "name": "touch", "mode": "command", "requires": "clerk", "reads": ["unit:thing"],
                         "writes": ["unit:thing"], "inputs": [property("int")],
                         "precondition": "extra < other.count" }]),
            );
        },
    ));
    all.push(case(code::OPERATION_DUPLICATE_FIELD, "an operation that declares one input twice", |d| {
        set(
            d,
            "operations",
            json!([{ "name": "touch", "mode": "command", "requires": "clerk", "writes": ["unit:thing"],
                     "inputs": [property("int"), property("text(4)")] }]),
        );
        set(d, "capabilities", json!([{ "name": "clerk", "operations": ["touch"] }]));
    }));
    all.push(case(code::OPERATION_OUTPUT_QUERY, "a query that declares writes", |d| {
        set(
            d,
            "operations",
            json!([{ "name": "peek", "mode": "query", "requires": "shopper", "writes": ["unit:thing"] }]),
        );
        set(d, "capabilities", json!([{ "name": "shopper", "operations": ["peek"] }]));
    }));
    all.push(advisory(
        code::OPERATION_OUTPUT_QUERY,
        "a command that writes nothing",
        |d| {
            set(
                d,
                "capabilities",
                json!([{ "name": "clerk", "operations": ["touch"] }]),
            );
            set(
                d,
                "operations",
                json!([{ "name": "touch", "mode": "command", "requires": "clerk" }]),
            );
        },
    ));
    all.push(advisory(
        code::OPERATION_UNPROTECTED,
        "a command that asks for no capability",
        |d| {
            set(
                d,
                "operations",
                json!([{ "name": "touch", "mode": "command", "writes": ["unit:thing"] }]),
            );
        },
    ));
    all.push(advisory(
        code::OPERATION_UNPROTECTED,
        "a capability that grants nothing",
        |d| {
            set(
                d,
                "capabilities",
                json!([{ "name": "nobody", "operations": [] }]),
            );
        },
    ));
    all.push(case(code::TYPE_NOT_BOOLEAN, "a precondition that is not a condition", |d| {
        set(d, "capabilities", json!([{ "name": "clerk", "operations": ["touch"] }]));
        set(
            d,
            "operations",
            json!([{ "name": "touch", "mode": "command", "requires": "clerk", "writes": ["unit:thing"],
                     "inputs": [property("int")], "precondition": "extra" }]),
        );
    }));

    // ------------------------------------------------------ experience
    all.push(case(
        code::VIEW_UNIT_UNKNOWN,
        "a view of a unit that does not exist",
        |d| {
            set(
                d,
                "views",
                json!([{ "name": "screen", "unit": "ghost", "kind": "list" }]),
            );
        },
    ));
    all.push(case(code::WIDGET_UNSUPPORTED, "an element kind nothing can render", |d| {
        set(
            d,
            "views",
            json!([{ "name": "screen", "unit": "thing", "elements": [{ "kind": "carousel", "name": "spin" }] }]),
        );
    }));
    all.push(case(
        code::VIEW_BIND_UNRESOLVED,
        "a table bound to a single value",
        |d| {
            set(
                d,
                "views",
                json!([{ "name": "screen", "unit": "thing",
                     "elements": [{ "kind": "table", "name": "grid", "bind": "label" }] }]),
            );
        },
    ));
    all.push(case(
        code::VIEW_BIND_UNRESOLVED,
        "a button that invokes nothing",
        |d| {
            set(
                d,
                "views",
                json!([{ "name": "screen", "unit": "thing",
                     "elements": [{ "kind": "button", "name": "go", "label": "Go" }] }]),
            );
        },
    ));
    all.push(case(
        code::VIEW_BIND_UNRESOLVED,
        "a field bound to a whole collection",
        |d| {
            set(
                d,
                "views",
                json!([{ "name": "screen", "unit": "thing",
                     "elements": [{ "kind": "field", "name": "f", "bind": "thing" }] }]),
            );
        },
    ));
    all.push(case(code::VIEW_BIND_NOT_WRITABLE, "a writable field over a derived value", |d| {
        set(d, "units.0.properties.2", json!({ "name": "twice", "type": "int", "derived": "count + 1" }));
        set(
            d,
            "views",
            json!([{ "name": "screen", "unit": "thing",
                     "elements": [{ "kind": "field", "name": "f", "bind": "twice", "writable": true }] }]),
        );
    }));
    all.push(case(
        code::OPERATION_OUTPUT_QUERY,
        "an interaction wired to a query",
        |d| {
            set(
                d,
                "capabilities",
                json!([{ "name": "shopper", "operations": ["peek"] }]),
            );
            set(
                d,
                "operations",
                json!([{ "name": "peek", "mode": "query", "requires": "shopper",
                                     "reads": ["unit:thing"] }]),
            );
            set(
                d,
                "views",
                json!([{ "name": "screen", "unit": "thing",
                     "elements": [{ "kind": "button", "name": "go", "operation": "peek" }] }]),
            );
        },
    ));
    all.push(advisory(code::VIEW_DUPLICATE_FIELD, "a heading that binds a value it never shows", |d| {
        set(
            d,
            "views",
            json!([{ "name": "screen", "unit": "thing",
                     "elements": [{ "kind": "heading", "name": "h", "label": "T", "bind": "label" }] }]),
        );
    }));
    all.push(advisory(
        code::VIEW_BIND_UNRESOLVED,
        "a field that binds no state at all",
        |d| {
            set(
                d,
                "views",
                json!([{ "name": "screen", "unit": "thing",
                     "elements": [{ "kind": "field", "name": "f", "label": "Nothing" }] }]),
            );
        },
    ));

    // ------------------------------------------- dependency analysis (milestone 2)
    // These fire only once the checker is happy: a cycle between two well-typed derivations is not a
    // typing mistake, it is a definition with no evaluation order, and no order means no image.
    all.push(case(
        code::DEP_CYCLE,
        "two derivations that each wait for the other",
        |d| {
            set(
                d,
                "units.0.properties.2",
                json!({ "name": "plus", "type": "int", "derived": "minus + 1" }),
            );
            set(
                d,
                "units.0.properties.3",
                json!({ "name": "minus", "type": "int", "derived": "plus - 1" }),
            );
        },
    ));
    all.push(case(
        code::DEP_CYCLE,
        "a derivation defined in terms of itself",
        |d| {
            set(
                d,
                "units.0.properties.2",
                json!({ "name": "loop", "type": "int", "derived": "loop + 1" }),
            );
        },
    ));
    all.push(case(code::DEP_DEPTH_EXCEEDED, "a derivation chain longer than the runtime will walk", |d| {
        let mut props = vec![json!({ "name": "a0", "type": "int", "required": true, "default": 0 })];
        for level in 1..=40 {
            props.push(json!({ "name": format!("a{level}"), "type": "int", "derived": format!("a{} + 1", level - 1) }));
        }
        set(d, "units.0.properties", Value::Array(props));
    }));

    // ------------------------------------------- execution image (milestone 2)
    all.push(case(code::IMAGE_UNDECLARED_READ, "a write whose correctness needs a relation never declared", |d| {
        // `holder.tally` aggregates over `owns`, so granting `unit:thing` is not enough: keeping the
        // tally correct means following edges, and an operation may not read state it never admitted to.
        push(d, "units", json!({ "name": "holder", "properties": [
            { "name": "name", "type": "text(32)", "required": true },
            { "name": "tally", "type": "int", "derived": "sum(owns.count)" }
        ]}));
        set(d, "relations", json!([{ "name": "owns", "from": "holder", "to": "thing", "cardinality": "1:n" }]));
        set(d, "capabilities", json!([{ "name": "clerk", "operations": ["touch"] }]));
        set(d, "operations", json!([{ "name": "touch", "mode": "command", "requires": "clerk", "writes": ["unit:thing"] }]));
    }));
    all.push(case(
        code::IMAGE_STEP_LIMIT,
        "a plan too large for any author to audit",
        |d| {
            let inputs = (0..200)
                .map(
                    |index| json!({ "name": format!("a{index}"), "type": "int", "required": true }),
                )
                .collect::<Vec<_>>();
            set(
                d,
                "capabilities",
                json!([{ "name": "clerk", "operations": ["touch"] }]),
            );
            set(
                d,
                "operations",
                json!([{ "name": "touch", "mode": "command", "requires": "clerk",
                     "writes": ["unit:thing"], "inputs": inputs }]),
            );
        },
    ));

    all
}

#[test]
fn the_base_definition_is_accepted_without_a_single_diagnostic() {
    let (ir, items) = lower(&base());
    assert!(
        items.is_empty(),
        "the reference document must be clean, got {items:?}"
    );
    let ir = ir.expect("the reference document must build an IR");
    assert_eq!(&*ir.app.name, "demo");
    assert_eq!(ir.units.len(), 1);
}

/// Every verb the grammar promises, in one document that must be accepted.
///
/// This is the case for the whole table, not for ten rules: an author who writes a body and gets one
/// diagnostic per statement, where the statements were well-formed, has learned that the format has two
/// grammars when it has one.
#[test]
fn every_statement_verb_lowers_in_the_order_written() {
    let mut doc = base();
    set(
        &mut doc,
        "units.0.properties.2",
        json!({ "name": "note", "type": "text(32)" }),
    );
    push(
        &mut doc,
        "units",
        json!({ "name": "holder", "properties": [
            { "name": "name", "type": "text(32)", "required": true }
        ]}),
    );
    set(
        &mut doc,
        "relations",
        json!([{ "name": "owns", "from": "holder", "to": "thing", "cardinality": "1:n" }]),
    );
    guard(&mut doc, "restock");
    // A body may only touch what the signature admitted, so the grants are widened to match the statements.
    doc["operations"][0]["reads"] = json!(["unit:thing", "unit:holder", "rel:owns"]);
    doc["operations"][0]["writes"] = json!(["unit:thing", "rel:owns"]);
    set(
        &mut doc,
        "operations.0.inputs",
        json!([{ "name": "amount", "type": "int", "required": true }]),
    );
    set(
        &mut doc,
        "operations.0.outputs",
        json!([
            { "name": "label", "type": "text(32)" },
            { "name": "given", "type": "int" }
        ]),
    );
    set(
        &mut doc,
        "operations.0.body",
        json!([
            { "find": "thing", "as": "row", "where": "row.count == 0" },
            { "find": "holder", "as": "keeper", "where": "keeper.name == \"main\"" },
            { "create": "thing", "as": "spare" },
            { "set": "row.count", "to": "row.count + amount" },
            { "unset": "row.note" },
            { "link": "owns", "from": "keeper", "to": "row" },
            { "unlink": "owns", "from": "keeper", "to": "spare" },
            { "if": "row.count > 0", "then": [{ "erase": "spare" }], "else": [{ "refuse": "amount < 0", "message": "nothing to add" }] },
            { "return": ["row.label", "amount"] }
        ]),
    );
    let (ir, items) = lower(&doc);
    assert!(
        items.is_empty(),
        "a well-formed body must be clean, got {items:?}"
    );
    let ir = ir.expect("the document must build an IR");
    let operation = ir
        .operations
        .iter()
        .find(|op| &*op.name == "restock")
        .expect("the document declares restock");
    let statements: Vec<String> = operation
        .body
        .statements
        .iter()
        .map(|statement| statement.to_string())
        .collect();
    assert_eq!(
        statements,
        vec![
            "find thing as row where (row.count == 0)",
            "find holder as keeper where (keeper.name == \"main\")",
            "create thing as spare",
            "set row.count = (row.count + amount)",
            "unset row.note",
            "link owns from keeper to row",
            "unlink owns from keeper to spare",
            "if (row.count > 0) then [erase spare] else [refuse (amount < 0) : \"nothing to add\"]",
            "return row.label, amount",
        ],
        "a body that reorders, renames or drops a statement is a body that no longer matches its file"
    );
    assert_eq!(operation.body.len(), 9);
    assert!(operation.body.mutates());
    let mut read = operation.body.reads();
    read.sort();
    assert_eq!(
        read,
        vec![
            "amount".to_string(),
            "keeper.name".to_string(),
            "row.count".to_string()
        ],
        "a read inside a branch is still a read the footprint must cover"
    );
}

/// A body is behaviour, not identity.
///
/// The claim milestone 8's migration tool rests on: because a [`SymbolId`](uar::identity::SymbolId) is a
/// fingerprint of the path an author wrote, adding, changing or deleting a body moves no symbol, so a store
/// written before the body still means the same thing after it. The names a body introduces are interned and
/// never declared, which is what keeps them out of that identity entirely.
#[test]
fn adding_a_body_changes_no_concept_identity() {
    let with = {
        let mut doc = base();
        guard(&mut doc, "restock");
        set(
            &mut doc,
            "operations.0.body",
            json!([{ "find": "thing", "as": "row" }, { "set": "row.count", "to": "1" }]),
        );
        lower(&doc).0.expect("the body must lower")
    };
    let without = {
        let mut doc = base();
        guard(&mut doc, "restock");
        lower(&doc).0.expect("the signature alone must build")
    };
    assert_eq!(with.operations.len(), without.operations.len());
    assert_eq!(
        with.operations[0].id, without.operations[0].id,
        "the operation itself must keep its identity across a body being written"
    );
    assert_eq!(
        with.unit_by_name("thing").map(|u| u.id),
        without.unit_by_name("thing").map(|u| u.id),
        "and so must every concept the body names"
    );

    let row = with.operations[0].body.statements[0]
        .introduces()
        .expect("a find introduces a name");
    let path = uar::identity::canonical("demo", uar::identity::Kind::Local, "restock.row");
    assert_eq!(
        with.symbol_path(row.id),
        path,
        "a binding is identified by the operation that owns its scope"
    );
    assert!(
        !with.symbols.is_declared(row.id),
        "a body's name is interned for the image and never declared as a concept"
    );
}

#[test]
fn every_rejection_code_has_a_trigger() {
    let mut problems: Vec<String> = Vec::new();
    for item in cases() {
        let (_, diagnostics) = lower(&item.doc);
        let found = codes(&diagnostics, item.severity);
        if !found.contains(&item.code) {
            problems.push(format!(
                "{} for {}: expected {} among {found:?}\n  {}",
                item.code,
                item.what,
                item.code,
                diagnostics
                    .iter()
                    .map(|d| d.to_string())
                    .collect::<Vec<_>>()
                    .join("\n  ")
            ));
            continue;
        }
        // Anything else reported as an error means the rule is either noisy or the case is not
        // as isolated as it claims to be. Both are worth seeing.
        let extras: Vec<&'static str> = diagnostics
            .iter()
            .filter(|d| {
                d.severity == Severity::Error
                    && d.code != item.code
                    && !item.extra_ok.contains(&d.code)
            })
            .map(|d| d.code)
            .collect();
        if !extras.is_empty() {
            problems.push(format!(
                "{} for {}: unexpected extra errors {extras:?}",
                item.code, item.what
            ));
        }
        // The gate is the whole pipeline, not the presence of an IR: a rejected definition still has an
        // IR to show, and `dump` prints it. What must never happen is an error that still activates.
        let activatable = uar::build(&item.doc.to_string()).is_ok();
        if item.severity == Severity::Error && activatable {
            problems.push(format!(
                "{} for {}: reported as an error, yet the definition activated",
                item.code, item.what
            ));
        }
        if item.severity == Severity::Warning && !activatable {
            problems.push(format!(
                "{} for {}: a warning blocked activation",
                item.code, item.what
            ));
        }
        // A diagnostic without a location cannot be acted on, and one without a message cannot be
        // shown to anyone.
        for diagnostic in diagnostics.iter().filter(|d| d.code == item.code) {
            if diagnostic.message.is_empty() || diagnostic.location.to_string().is_empty() {
                problems.push(format!(
                    "{} for {}: diagnostic carries no message or location",
                    item.code, item.what
                ));
            }
        }
    }
    assert!(
        problems.is_empty(),
        "{} case(s) did not behave:\n{}",
        problems.len(),
        problems.join("\n")
    );
}

#[test]
fn every_reserved_code_is_triggered_or_explained() {
    // `reserved_codes()` is a second copy of the library's list, kept because a test that read `code::ALL`
    // directly could not say which band it was auditing. Showing the two agree is what stops a code being
    // reserved in the library and missed by both audits.
    let mut here = reserved_codes();
    let mut reserved: Vec<&'static str> = code::ALL
        .iter()
        .copied()
        .filter(|code| !code.starts_with("UAR0"))
        .collect();
    here.sort();
    reserved.sort();
    assert_eq!(
        here, reserved,
        "`code::ALL` and this file's list of compiler-band codes disagree"
    );

    let triggered: Vec<&'static str> = cases().iter().map(|item| item.code).collect();
    let missing: Vec<&'static str> = reserved_codes()
        .iter()
        .copied()
        .filter(|code| !triggered.contains(code))
        .collect();
    let mut expected = codes_awaiting_an_execution_body();
    expected.extend(codes_guarding_a_compiler_invariant());
    // Two ways a code can legitimately have no document case, and each is named so that a third cannot
    // slip in quietly: a rule the surface format cannot yet express, and a rule that can only be broken
    // by the compiler itself. Both still have tests — one at the level the rule will fire at.
    assert_eq!(
        missing, expected,
        "the reachable-diagnostic set changed: {missing:?}"
    );
}

#[test]
fn the_three_uniqueness_refusals_say_which_rule_was_broken() {
    // All three report `UAR308`, so the code cannot tell an author what to change — and the relationship case is
    // the one most likely to be met first, because declaring a unique edge attribute reads as a reasonable thing
    // to want. Each sentence has to name its own cause.
    let mut attribute = base();
    push(
        &mut attribute,
        "units",
        json!({ "name": "other", "properties": [property("int")] }),
    );
    set(
        &mut attribute,
        "relations",
        json!([{ "name": "owns", "from": "thing", "to": "other", "cardinality": "1:n",
             "attributes": [{ "name": "rank", "type": "int", "unique": true }] }]),
    );
    let said = uniqueness_said(&attribute);
    assert!(said.contains("owns.rank"), "{said}");
    assert!(said.contains("relationship attribute"), "{said}");
    assert!(said.contains("edge"), "{said}");

    let mut unindexable = base();
    set(
        &mut unindexable,
        "units.0.properties.2",
        json!({ "name": "flag", "type": "bool", "unique": true }),
    );
    let said = uniqueness_said(&unindexable);
    assert!(said.contains("no index is defined"), "{said}");
    assert!(
        !said.contains("relationship attribute"),
        "a bool on a unit is not being refused for being an edge: {said}"
    );

    let mut derived = base();
    set(
        &mut derived,
        "units.0.properties.2",
        json!({ "name": "twice", "type": "int", "derived": "count + 1", "unique": true }),
    );
    let said = uniqueness_said(&derived);
    assert!(said.contains("derived"), "{said}");
    assert!(
        !said.contains("no index is defined"),
        "an int is indexable; what is refused is the derivation: {said}"
    );
}

/// The one `UAR308` a document earns, as a sentence.
fn uniqueness_said(doc: &Value) -> String {
    let (_, diagnostics) = lower(doc);
    let mut said: Vec<&str> = diagnostics
        .iter()
        .filter(|d| d.code == code::PROPERTY_UNIQUE_UNSUPPORTED)
        .map(|d| d.message.as_str())
        .collect();
    assert_eq!(said.len(), 1, "expected exactly one uniqueness refusal");
    said.pop().expect("one").to_string()
}

/// Rules the surface format can spell but no document can reach alone.
///
/// [`TYPE_AMBIGUOUS_NUMBER`](code::TYPE_AMBIGUOUS_NUMBER) needs a literal whose type is inferred with nothing
/// to anchor it, which every declaration in this format has. [`OPERATION_INPUT_UNUSED`](code::OPERATION_INPUT_UNUSED)
/// needs the body walk to say which arguments a statement never read; it is reported once the image emits a
/// body's instructions, so that "unused" means "never reached the machine" rather than "never mentioned".
fn codes_awaiting_an_execution_body() -> Vec<&'static str> {
    vec![code::TYPE_AMBIGUOUS_NUMBER, code::OPERATION_INPUT_UNUSED]
}

/// Defensive codes: they report a pass-ordering mistake inside the compiler, so no author can write a
/// definition that reaches them. Each is proven by a unit test that hands the pass the lie directly —
/// `dependency::graph` for an ungrounded fact, `compiler::image::code` for an unrecorded resolution.
/// They stay reserved because a compiler is allowed to be wrong, and when it is, it must refuse.
fn codes_guarding_a_compiler_invariant() -> Vec<&'static str> {
    vec![
        code::DEP_SOURCE_UNGROUNDED,
        code::IMAGE_UNRESOLVED_REFERENCE,
    ]
}

/// Codes the runtime has promised. Declared here rather than in `error.rs` so that adding one
/// without a test is a visible decision.
fn reserved_codes() -> Vec<&'static str> {
    vec![
        code::SURFACE_MALFORMED,
        code::SURFACE_UNKNOWN_FIELD,
        code::SURFACE_MISSING_FIELD,
        code::SURFACE_BAD_VALUE,
        code::FLOAT_LITERAL,
        code::IDENTITY_CONFLICT,
        code::IDENTITY_INVALID_NAME,
        code::VERSION_INVALID,
        code::UNKNOWN_UNIT,
        code::UNKNOWN_PROPERTY,
        code::UNKNOWN_RELATION,
        code::UNKNOWN_OPERATION,
        code::UNKNOWN_CAPABILITY,
        code::UNKNOWN_ENUM_VARIANT,
        code::RELATION_ENDPOINT_MISSING,
        code::RELATION_ATTRIBUTE_CONFLICT,
        code::EMPTY_UNIT,
        code::SELF_RELATION_UNSUPPORTED,
        code::RELATION_CASCADE_CYCLE,
        code::TYPE_MISMATCH,
        code::TYPE_INCOMPATIBLE_OPERAND,
        code::TYPE_NOT_BOOLEAN,
        code::TYPE_AMBIGUOUS_NUMBER,
        code::SCALE_EXCEEDED,
        code::ENUM_EMPTY,
        code::ENUM_DUPLICATE,
        code::RANGE_INVALID,
        code::PROPERTY_UNIQUE_UNSUPPORTED,
        code::PROPERTY_DERIVED_DEFAULT,
        code::CONSTRAINT_NOT_BOOLEAN,
        code::CONSTRAINT_UNREFERENCED,
        code::CONSTRAINT_ON_UNKNOWN,
        code::CONSTRAINT_SCOPE_MISSING,
        code::OPERATION_EFFECT_UNKNOWN,
        code::OPERATION_UNPROTECTED,
        code::OPERATION_OUTPUT_QUERY,
        code::OPERATION_DUPLICATE_FIELD,
        code::OPERATION_INPUT_UNUSED,
        code::DIVISION_ROUNDING_REQUIRED,
        code::OPERATION_BODY_TOO_DEEP,
        code::OPERATION_BODY_OUTSIDE_FOOTPRINT,
        code::OPERATION_BODY_UNDECLARED_READ,
        code::OPERATION_MUTATES_WITHOUT_BODY,
        code::OPERATION_OUTPUT_UNBOUND,
        code::OPERATION_BODY_UNKNOWN_NAME,
        code::OPERATION_BODY_WRITES_DERIVED,
        code::OPERATION_BODY_FIND_RULE,
        code::VIEW_UNIT_UNKNOWN,
        code::VIEW_BIND_UNRESOLVED,
        code::VIEW_BIND_NOT_WRITABLE,
        code::VIEW_DUPLICATE_FIELD,
        code::WIDGET_UNSUPPORTED,
        code::EXPR_UNEXPECTED_TOKEN,
        code::EXPR_UNTERMINATED,
        code::EXPR_UNKNOWN_FUNCTION,
        code::EXPR_ARITY,
        code::EXPR_TOO_LONG,
        code::DEP_CYCLE,
        code::DEP_DEPTH_EXCEEDED,
        code::DEP_SOURCE_UNGROUNDED,
        code::IMAGE_UNDECLARED_READ,
        code::IMAGE_STEP_LIMIT,
        code::IMAGE_UNRESOLVED_REFERENCE,
    ]
}

#[test]
fn shop_example_is_the_milestone_acceptance_case() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/examples/shop.uar");
    let source = std::fs::read_to_string(path).expect("the shop example ships with the crate");
    let (ir, diagnostics) = uar::compile_verbose(&source);
    assert!(
        !diagnostics.has_errors(),
        "shop must compile: {:?}",
        diagnostics.items()
    );
    let ir = ir.expect("shop must build");
    let counts = ir.counts();
    assert_eq!(counts.units, 4);
    assert_eq!(counts.relations, 4);
    assert_eq!(counts.operations, 7);
    assert_eq!(counts.capabilities, 3);
    assert_eq!(counts.views, 2);
    // One advisory is expected: `wish_rank_is_within_ten` warns instead of blocking. The other one this
    // example used to carry, UAR508, is gone because every operation that declares writes now states a body
    // for them — which is precisely what milestone 8A set out to prove about the shop.
    assert_eq!(
        warnings(diagnostics.items()),
        vec![code::CONSTRAINT_UNREFERENCED]
    );
    assert!(
        errors(diagnostics.items()).is_empty(),
        "no error may survive in the example"
    );
}

#[test]
fn every_declared_concept_carries_an_identity_the_ir_can_resolve() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/examples/shop.uar");
    let source = std::fs::read_to_string(path).expect("the shop example ships with the crate");
    let (ir, _) = uar::compile_verbose(&source);
    let ir = ir.expect("shop builds");
    let mut checked = 0;
    for unit in &ir.units {
        assert!(!unit.id.is_nil());
        assert!(ir.symbol_path(unit.id).contains(&*unit.name));
        checked += 1;
        for property in &unit.properties {
            assert!(!property.id.is_nil());
            assert_ne!(
                property.id, unit.id,
                "a property cannot share its unit's identity"
            );
            checked += 1;
        }
    }
    for relation in &ir.relations {
        assert!(!relation.id.is_nil());
        assert_ne!(
            relation.from, relation.to,
            "a self-edge is refused, not guessed"
        );
        checked += 1;
        for attribute in &relation.attributes {
            assert!(!attribute.id.is_nil());
            checked += 1;
        }
    }
    for operation in &ir.operations {
        assert!(!operation.id.is_nil());
        checked += 1;
    }
    for constraint in &ir.constraints {
        assert!(!constraint.id.is_nil());
        checked += 1;
    }
    for view in &ir.views {
        assert!(!view.id.is_nil());
        checked += 1;
        for element in &view.elements {
            assert!(
                !element.id.is_nil(),
                "an element without identity loses its live state"
            );
            checked += 1;
        }
    }
    let counts = ir.counts();
    assert_eq!(
        checked,
        counts.units
            + counts.properties
            + counts.relations
            + counts.attributes
            + counts.operations
            + counts.constraints
            + counts.views
            + counts.elements,
        "identity must reach exactly the declared set of concepts"
    );
}

#[test]
fn ir_dump_is_byte_reproducible() {
    let (ir, _) = lower(&base());
    let first = ir.expect("base builds").dump();
    let (ir, _) = lower(&base());
    assert_eq!(first, ir.expect("base builds").dump());
    assert!(first.starts_with("uar-ir/2 application app.demo version 0.1.0"));
}

#[test]
fn an_unrelated_reorder_does_not_change_identities() {
    // Identity is content-addressed on the canonical path, so moving a declaration must not
    // change any symbol. If this ever fails, a rename or a reorder would rewrite live state.
    let mut moved = base();
    set(&mut moved, "units.0.doc", json!("declared after the fact"));
    let (a, _) = lower(&base());
    let (b, _) = lower(&moved);
    let ids = |ir: &uar::definition::ir::ApplicationIr| {
        ir.units
            .iter()
            .flat_map(|unit| unit.properties.iter().map(|p| p.id).chain([unit.id]))
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&a.unwrap()), ids(&b.unwrap()));
}

#[test]
fn a_dotted_name_cannot_steal_another_concepts_identity() {
    // `thing.b` as a unit and `b` on unit `thing`... both spell `demo.prop.thing.b`, so the second
    // declaration must be refused rather than silently sharing an identity with the first.
    let doc = json!({
        "format": "uar/1",
        "app": { "name": "demo", "version": "0.1.0" },
        "units": [
            { "name": "thing", "properties": [{ "name": "b.c", "type": "int" }] },
            { "name": "thing.b", "properties": [{ "name": "c", "type": "int" }] }
        ]
    });
    let (ir, diagnostics) = lower(&doc);
    assert!(
        uar::compile(&doc.to_string()).is_err(),
        "a colliding identity must not activate"
    );
    assert!(
        ir.is_some(),
        "the first declaration still exists, so an IR is printable"
    );
    assert!(
        errors(&diagnostics).contains(&code::IDENTITY_CONFLICT),
        "{diagnostics:?}"
    );
}

#[test]
fn broken_documents_are_diagnosed_and_never_panic() {
    let broken = [
        "",
        "   ",
        "{",
        "}",
        "null",
        "[]",
        "5",
        "\"a string\"",
        "true",
        "{\"format\": }",
        "{\"format\": \"uar/1\" ",
        "{\"format\": \"uar/1\", \"app\": {\"name\": \"a\", \"version\": \"0.0.0\"}} extra",
        "{\"format\": \"uar/1\", \"app\": {\"name\": \"a\", \"version\": \"0.0.0\"}, \"units\": []}",
        "{\"format\": \"uar/1\", \"app\": {\"name\": \"a\", \"version\": \"0.0.0\"}, \"units\": {}}",
        "{\"format\": \"uar/1\", \"app\": 1, \"units\": []}",
        "{\"format\": \"uar/1\", \"app\": {\"name\": \"a\", \"version\": \"0.0.0\"}, \"units\": [1]}",
        "[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]",
        "{\"format\": \"\\ud800\"}",
        "{\"format\": \"uar/1\", \"app\": {\"name\": \"a\", \"version\": \"0.0.0\"}, \"units\": [], \"units\": []}",
        "{\"format\": \"uar/1\", \"app\": {\"name\": \"a\", \"version\": \"0.0.0\"}, \"nope\": 1e400}",
    ];
    for source in broken {
        let (ir, diagnostics) = uar::compile_verbose(source);
        // Nothing may be refused in silence, and nothing may be accepted while still carrying an
        // error: those are the two ways a front end loses an author's trust.
        assert!(
            ir.is_some() || !diagnostics.is_empty(),
            "input {source:?} was refused without an explanation"
        );
        if diagnostics.has_errors() {
            assert!(
                uar::compile(source).is_err(),
                "input {source:?} reported errors but still compiled"
            );
        }
        if let Some(ir) = &ir {
            // Anything accepted has to be complete enough to render as an IR.
            let dump = ir.dump();
            assert!(
                dump.contains("application "),
                "input {source:?} dumped a hollow IR"
            );
        }
    }
}

#[test]
fn warnings_never_activate_a_broken_definition_but_never_hide_either() {
    let mut doc = base();
    doc["units"].as_array_mut().unwrap().push(json!({
        "name": "open",
        "properties": [{ "name": "n", "type": "int" }]
    }));
    doc["operations"] = json!([{ "name": "touch", "mode": "command", "writes": ["unit:open"] }]);
    let (ir, diagnostics) = lower(&doc);
    assert!(ir.is_some(), "warnings must not block activation");
    assert_eq!(
        warnings(&diagnostics),
        vec![
            code::OPERATION_UNPROTECTED,
            code::OPERATION_MUTATES_WITHOUT_BODY
        ],
        "the unprotected command must still be named: {diagnostics:?}"
    );
}

#[test]
fn diagnostics_are_ordered_errors_first_then_by_location() {
    let doc = json!({
        "format": "uar/1",
        "app": { "name": "demo", "version": "0.0.0" },
        "units": [
            { "name": "Bad", "properties": [{ "name": "n", "type": "int", "default": "x" }] },
            { "name": "also", "properties": [] }
        ]
    });
    let (_, diagnostics) = lower(&doc);
    let severities: Vec<Severity> = diagnostics.iter().map(|d| d.severity).collect();
    let mut sorted = severities.clone();
    sorted.sort_by(|a, b| b.cmp(a));
    assert_eq!(
        severities, sorted,
        "errors must precede warnings: {diagnostics:?}"
    );
    assert!(errors(&diagnostics).contains(&code::IDENTITY_INVALID_NAME));
}
