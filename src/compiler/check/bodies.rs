//! What an operation body is allowed to do, checked statement by statement.
//!
//! # Why a body needs a pass of its own
//!
//! Every other declaration the checker reads is an expression: it denotes a value, and the only questions are
//! what it denotes and whether that was declared. A statement *changes* something, so two questions arise that
//! no expression can ask. Which effect does this write, and did the signature promise it? And which names does
//! this statement already have, given the statements above it and the arm it happens to sit in? Neither is
//! answerable per expression, because both are answered about the body as a sequence.
//!
//! So this pass walks [`Body::steps`](crate::definition::statement::Body::steps) — the one numbering the
//! checker and the [image](crate::compiler::image) share — holding the names introduced so far and attributing
//! every resolution to the statement that made it.
//! The image later asks the same question under the same identity, which is what makes an access it compiles
//! one the checker granted.
//!
//! # Where the two footprint rules differ
//!
//! A **write** is checked structurally, verb by verb, against `writes`
//! ([`OPERATION_BODY_OUTSIDE_FOOTPRINT`](crate::diagnostic::code::OPERATION_BODY_OUTSIDE_FOOTPRINT))
//! — the same claim [`Frame::may`](crate::execution::Frame::may) makes at run time from the declared write set,
//! moved earlier so the author reads it as a rejected definition rather than a failed call.
//!
//! A **read** is checked against what resolution *proved*, not against the paths the author spelled
//! ([`OPERATION_BODY_UNDECLARED_READ`](crate::diagnostic::code::OPERATION_BODY_UNDECLARED_READ)). Spelling is
//! unreliable here: `purchases` reads the links and the membership, and a rule keyed on the text would accept a
//! body whose second source was never promised. The
//! accesses recorded under this statement are the checker's own conclusions, so they are what gets compared.
//!
//! # What an empty body means, and why it is not an error
//!
//! A command that declares writes and states no body is the shape every definition written before milestone 8
//! has. Its signature is not a lie — nothing is written outside it — it is simply not yet kept, so the finding
//! is a [warning](crate::diagnostic::code::OPERATION_MUTATES_WITHOUT_BODY). Refusing it would invalidate a
//! build that works, and §6's rule is that a milestone lands beside the fixtures it predates.

use super::*;
use crate::definition::expression::Path;
use crate::definition::statement::{Binding, Step, Stmt, names_field};
use crate::dependency::Source;

/// The footprint one operation declared, copied out before the walk.
///
/// The walk needs `&mut self` to report, so no borrow of `self.ir` may be held across a statement — and the
/// two names a body is described by (`name`, `id`) are needed in every message.
struct Declared {
    index: usize,
    name: Box<str>,
    id: SymbolId,
    mode: Mode,
    reads: Vec<Effect>,
    writes: Vec<Effect>,
    /// What the caller receives back, in the position each one holds.
    outputs: Vec<(Box<str>, Type)>,
    inputs: Vec<(SymbolId, Box<str>, Type)>,
}

impl Declared {
    /// Did the signature promise this effect at all? Writes imply reads: a body that may change a row has to
    /// be able to look at it.
    fn allows(&self, effect: Effect) -> bool {
        self.reads.contains(&effect) || self.writes.contains(&effect)
    }
}

impl Checker<'_> {
    pub(super) fn bodies(&mut self) {
        // Held out of `self` so the walk can report while the statement list is borrowed.
        let ir = self.ir;
        for (index, operation) in ir.operations.iter().enumerate() {
            let declared = Declared {
                index,
                name: operation.name.clone(),
                id: operation.id,
                mode: operation.mode,
                reads: operation.reads.clone(),
                writes: operation.writes.clone(),
                outputs: operation
                    .outputs
                    .iter()
                    .map(|field| (field.name.clone(), field.type_.clone()))
                    .collect(),
                inputs: operation
                    .inputs
                    .iter()
                    .map(|field| (field.id, field.name.clone(), field.type_.clone()))
                    .collect(),
            };
            let location = Loc::field(["operations", &*declared.name, "body"]);
            if operation.body.is_empty() {
                if declared.mode == Mode::Command && !declared.writes.is_empty() {
                    self.warn(
                        code::OPERATION_MUTATES_WITHOUT_BODY,
                        location,
                        format!(
                            "command '{}' declares {} effect(s) to write and states no body, so a call \
                             opens a transaction and changes nothing",
                            declared.name,
                            declared.writes.len()
                        ),
                    );
                }
                continue;
            }
            self.locals.clear();
            let steps = operation.body.steps();
            self.arm(&declared, &steps, &location);
            // Every declared output has to be answerable somewhere. A body that returns from one arm of an
            // `if` and not the other is the case this catches for a path rather than for a statement — which
            // is why the rule is "somewhere" and not "on every path": the machine's own join check refuses a
            // branch whose two arms leave different shapes behind, and a receipt is not a shape.
            if !declared.outputs.is_empty() && !operation.body.returns() {
                self.error(
                    code::OPERATION_OUTPUT_UNBOUND,
                    location,
                    format!(
                        "'{}' declares {} output(s) and its body never returns, so a successful call \
                         answers nothing for them",
                        declared.name,
                        declared.outputs.len()
                    ),
                );
            }
        }
    }

    /// One list of statements at the same nesting level, in the order the machine meets them.
    ///
    /// The names this level introduces are dropped when it ends, which is what makes a body's scope lexical:
    /// a row found inside a `then` arm is not a row after the join, and a body that could reach one would
    /// write whichever instance the branch happened not to have found.
    fn arm(&mut self, declared: &Declared, steps: &[Step<'_>], location: &Loc) {
        let marks = self.locals.len();
        for (at, step) in steps.iter().enumerate() {
            let here = location.push(Key::Index(at));
            self.statement(declared, step, &here);
        }
        self.locals.truncate(marks);
    }

    /// One statement, observed as a reader of its own.
    ///
    /// A statement is its own reader, because a body's scope changes line to line: the access recorded under
    /// this number is the one this statement's names resolved to, which is what lets the
    /// [image](crate::compiler::image) read an operand off the record instead of resolving it a second time.
    /// The whole verb is observed and not only the expressions inside it, because the verbs that state no
    /// expression — `unset`, `erase`, `link`, `return` — record their own reads, and a read taken while nothing
    /// was observing is dropped. Dropping one is not a lost diagnostic: the image asks for it by name and
    /// reports `UAR902` for a permission the checker did grant.
    fn statement(&mut self, declared: &Declared, step: &Step<'_>, location: &Loc) {
        let reader = Reader::Body {
            operation: declared.id,
            statement: step.at,
        };
        self.observing(reader, |this| this.verb(declared, step, reader, location));
    }

    fn verb(&mut self, declared: &Declared, step: &Step<'_>, reader: Reader, location: &Loc) {
        let seen = self.accesses.len();
        // Set when this statement's own verb was refused for one effect, so that the effect's reads are not
        // reported again underneath it.
        let mut skip = None;
        match step.statement {
            Stmt::Find {
                from,
                binding,
                r#where,
            } => {
                // Reaching into a collection is reading it, whether or not a rule narrowed the answer.
                if !declared.allows(from.effect) {
                    self.error(
                        code::OPERATION_BODY_UNDECLARED_READ,
                        location.clone(),
                        format!(
                            "'{}' finds from '{}', which its signature neither reads nor writes",
                            declared.name, from.name
                        ),
                    );
                    // The verb is the mistake. Reaching into that collection is the same mistake seen from the
                    // footprint, and two messages for one comma is one too many.
                    skip = Some(from.effect);
                }
                // Bound before its rule is read, because a rule is written about the row it finds —
                // `{"find": "product", "as": "product", "where": "product.sku == sku"}` is the ordinary case —
                // and the [image](crate::compiler::lower) interns the name at the same point for the same reason.
                self.introduce(from.effect, binding);
                if r#where.is_some() {
                    // Asked of the statement rather than of the destructured parts, because the split the rule
                    // is checked against is the grammar's own: a checker and an image asking about two views of
                    // one `find` is how they come to disagree about which side searches.
                    self.find_rule(declared, step.statement, reader, location);
                }
            }
            Stmt::Create { unit, binding } => {
                if !declared.writes.contains(&unit.effect) {
                    self.error(
                        code::OPERATION_BODY_OUTSIDE_FOOTPRINT,
                        location.clone(),
                        format!(
                            "'{}' creates an instance of '{}', which its signature never declared it \
                             writes",
                            declared.name, unit.name
                        ),
                    );
                }
                self.introduce(unit.effect, binding);
            }
            Stmt::Set { target, value } => {
                let written = self.write_target(declared, target, location);
                let inferred = self.operand(declared, value, reader, location);
                // `MEM.STORE` checks the value against the declaration, so a disagreement here is a body that
                // would trap on its first call: the definition is wrong, not the state.
                if let (Some(written), false) = (written.as_ref(), self.is_failed(&inferred)) {
                    if inferred.set {
                        self.error(
                            code::TYPE_MISMATCH,
                            location.clone(),
                            format!(
                                "'{}' stores a whole collection into '{}', which holds one {}",
                                declared.name,
                                target.joined(),
                                written.type_
                            ),
                        );
                    } else if !compatible(&inferred.type_, &written.type_) {
                        self.error(
                            code::TYPE_MISMATCH,
                            location.clone(),
                            format!(
                                "'{}' stores {} into '{}', which holds {}",
                                declared.name,
                                inferred.type_,
                                target.joined(),
                                written.type_
                            ),
                        );
                    }
                }
            }
            Stmt::Unset { target } => {
                self.write_target(declared, target, location);
            }
            Stmt::Erase { target } => {
                if let Some(local) = self.reached(target, declared, location) {
                    let effect = Effect::Unit(local.unit);
                    if !declared.writes.contains(&effect) {
                        self.error(
                            code::OPERATION_BODY_OUTSIDE_FOOTPRINT,
                            location.clone(),
                            format!(
                                "'{}' erases '{target}', which is a '{}' it never declared it writes",
                                declared.name,
                                self.effect_label(effect)
                            ),
                        );
                        // The verb is the mistake, and `reached` has already recorded the row's membership as
                        // a read of the same effect: reporting the read too would be two messages for one verb.
                        skip = Some(effect);
                    }
                }
            }
            Stmt::Link { relation, from, to }
            | Stmt::Unlink {
                relation, from, to, ..
            } => {
                let verb = if matches!(step.statement, Stmt::Link { .. }) {
                    "links"
                } else {
                    "unlinks"
                };
                if !declared.writes.contains(&relation.effect) {
                    self.error(
                        code::OPERATION_BODY_OUTSIDE_FOOTPRINT,
                        location.clone(),
                        format!(
                            "'{}' {verb} '{}', which its signature never declared it writes",
                            declared.name, relation.name
                        ),
                    );
                }
                for name in [from, to] {
                    self.reached(name, declared, location);
                }
            }
            Stmt::If { cond, .. } => {
                let inferred = self.operand(declared, cond, reader, location);
                if !self.is_failed(&inferred) {
                    self.expect_bool(&inferred, location.clone());
                }
                // The arms are checked with this level's names already in hand, and their own names dropped
                // on the way out — so a row bound in one arm cannot be reached from the other.
                for (key, branch) in step.branches() {
                    let spot = location.push(Key::name(key));
                    self.arm(declared, branch, &spot);
                }
            }
            Stmt::Refuse { when, .. } => {
                let inferred = self.operand(declared, when, reader, location);
                if !self.is_failed(&inferred) {
                    self.expect_bool(&inferred, location.clone());
                }
            }
            Stmt::Return { values } => {
                // Position, not name, is what an output means: the declaration fixed the type and the order,
                // and a receipt the caller cannot name a field of is worse than no receipt.
                if values.len() != declared.outputs.len() {
                    self.error(
                        code::OPERATION_OUTPUT_UNBOUND,
                        location.clone(),
                        format!(
                            "'{}' declares {} output(s) and returns {} value(s)",
                            declared.name,
                            declared.outputs.len(),
                            values.len()
                        ),
                    );
                }
                for (at, name) in values.iter().enumerate() {
                    self.returned(at, name, declared, location);
                }
            }
        }
        self.footprint(declared, seen, skip);
    }

    // -------------------------------------------------------------------- names

    /// The name a statement introduces, and the kind of instance it will hold.
    ///
    /// A `find` across a relation binds an instance of the side the relation reaches — the same reading an
    /// unqualified relation name already has at application scope, and the only one available here, since an
    /// operation stands on no instance to walk away from.
    fn introduce(&mut self, effect: Effect, binding: &Binding) {
        let unit = match effect {
            Effect::Unit(id) => Some(id),
            Effect::Relation(id) => self.ir.relation(id).map(|relation| relation.to),
        };
        let Some(unit) = unit else {
            // The effect does not exist, which `operations()` has already refused. The name is still bound,
            // so that the rest of the body is checked rather than reported as a pile of unknown names.
            self.locals.push(Local {
                binding: binding.id,
                unit: effect.symbol(),
                name: binding.name.clone(),
            });
            return;
        };
        self.locals.push(Local {
            binding: binding.id,
            unit,
            name: binding.name.clone(),
        });
    }

    /// The name a statement consumes, refusing one nothing introduced.
    fn reached(&mut self, name: &str, declared: &Declared, location: &Loc) -> Option<Local> {
        let Some(local) = self.local(name) else {
            self.unknown_name(declared, name, location);
            return None;
        };
        let slot = Slot {
            local: local.binding,
            unit: local.unit,
        };
        // Recorded as a read of the instance, which is what the statement reaches for: `erase row` and
        // `link … to row` both need `row` to be one, and the image needs the slot to put it on the stack.
        self.read_slot(
            name,
            &[Source::Members(local.unit)],
            false,
            Some(slot),
            location,
        );
        Some(local)
    }

    /// The value that fills one declared output, spelled as a path.
    ///
    /// Two spellings answer an output: the name of an argument the call supplied, and `<row>.<property>` for a
    /// field of a row the body reached. A bare row cannot, because no output can be declared with a unit type
    /// — [`is_typable`](crate::value::literal::is_typable) refuses one at the boundary — so returning an
    /// instance would hand the caller a receipt with a column nobody can name, which is the fault `UAR510` is
    /// about.
    fn returned(&mut self, at: usize, name: &str, declared: &Declared, location: &Loc) {
        let (root, property) = match name.split_once('.') {
            Some((root, property)) => (root, Some(property)),
            None => (name, None),
        };
        let local = self.local(root);
        let mut value = match (local, property) {
            (Some(_), None) => {
                self.error(
                    code::OPERATION_OUTPUT_UNBOUND,
                    location.clone(),
                    format!(
                        "'{name}' is an instance, which no output of '{}' can be declared to hold; return \
                         a field of it, as 'row.label' is",
                        declared.name
                    ),
                );
                return;
            }
            (Some(local), Some(property)) => {
                let field = self
                    .ir
                    .unit(local.unit)
                    .and_then(|unit| unit.property(property))
                    .map(|field| (field.id, field.type_.clone()));
                let Some((id, type_)) = field else {
                    let unit = self.effect_label(Effect::Unit(local.unit));
                    self.error(
                        code::UNKNOWN_PROPERTY,
                        location.clone(),
                        format!("unit '{unit}' has no property '{property}'"),
                    );
                    return;
                };
                let slot = Slot {
                    local: local.binding,
                    unit: local.unit,
                };
                self.read_slot(name, &[Source::Field(id)], false, Some(slot), location);
                type_
            }
            (None, None) => {
                let argument = declared
                    .inputs
                    .iter()
                    .find(|(_, arg, _)| &**arg == name)
                    .map(|(id, _, type_)| (*id, type_.clone()));
                let Some((id, type_)) = argument else {
                    self.unknown_name(declared, name, location);
                    return;
                };
                // An argument is state the caller supplied, so it is recorded for the image and earns no
                // footprint claim.
                self.read(name, &[Source::Field(id)], false, location);
                type_
            }
            (None, Some(_)) => {
                self.error(
                    code::OPERATION_OUTPUT_UNBOUND,
                    location.clone(),
                    format!(
                        "'{name}' cannot answer an output of '{}': a returned value is an argument of the \
                         call or a field of a row the body found",
                        declared.name
                    ),
                );
                return;
            }
        };
        if let Some((_, declared_type)) = declared.outputs.get(at) {
            if matches!(value, Type::Error) {
                value = declared_type.clone();
            }
            if !compatible(&value, declared_type) {
                self.error(
                    code::TYPE_MISMATCH,
                    location.clone(),
                    format!(
                        "'{}' returns {value} for its output '{}', which holds {}",
                        declared.name, name, declared_type
                    ),
                );
            }
        }
    }

    fn local(&self, name: &str) -> Option<Local> {
        // Last introduced wins, so `{"find": "product", "as": "product"}` reads as the row it found from
        // there on. A body is a sequence, and the sequence is what the author wrote.
        self.locals
            .iter()
            .rev()
            .find(|local| &*local.name == name)
            .cloned()
    }

    fn unknown_name(&mut self, declared: &Declared, name: &str, location: &Loc) {
        self.error(
            code::OPERATION_BODY_UNKNOWN_NAME,
            location.clone(),
            format!(
                "'{name}' is not a name the body of '{}' has introduced by that point; a statement \
                 reaches only what an earlier one found or created, or an argument of the call",
                declared.name
            ),
        );
    }

    // -------------------------------------------------------------------- writes

    /// The stored property a `set`/`unset` names, and the write it obliges.
    ///
    /// Only a body's own name can root the path. A unit name roots a *collection*, and writing through a
    /// collection is the loop this grammar refuses to have.
    fn write_target(&mut self, declared: &Declared, path: &Path, location: &Loc) -> Option<Ty> {
        if path.segments.len() != 2 {
            self.error(
                code::UNKNOWN_PROPERTY,
                location.clone(),
                format!(
                    "'{}' names no single stored property; a write target is a name and a property, as \
                     'row.quantity' is",
                    path.joined()
                ),
            );
            return None;
        }
        let root = path.root();
        let name = &*path.segments[1].text;
        let Some(local) = self.local(root) else {
            self.unknown_name(declared, root, location);
            return None;
        };
        let property = self
            .ir
            .unit(local.unit)
            .and_then(|unit| unit.property(name))
            .map(|property| {
                (
                    property.id,
                    Ty::property(property.type_.clone(), property.is_derived()),
                    self.ir.unit(local.unit).map(|u| u.name.to_string()),
                )
            });
        let Some((field, inferred, unit_name)) = property else {
            let unit = self.effect_label(Effect::Unit(local.unit));
            self.error(
                code::UNKNOWN_PROPERTY,
                location.clone(),
                format!("unit '{unit}' has no property '{name}'"),
            );
            return None;
        };
        let slot = Slot {
            local: local.binding,
            unit: local.unit,
        };
        if !inferred.stored {
            self.error(
                code::OPERATION_BODY_WRITES_DERIVED,
                location.clone(),
                format!(
                    "'{}' writes '{}' through '{root}', which the definition derives; a body writes a \
                     stored property and leaves the derivation to the dependency engine, because the \
                     write would be kept until the next recomputation discarded it",
                    declared.name,
                    path.joined()
                ),
            );
            return None;
        }
        let effect = Effect::Unit(local.unit);
        if !declared.writes.contains(&effect) {
            self.error(
                code::OPERATION_BODY_OUTSIDE_FOOTPRINT,
                location.clone(),
                format!(
                    "the body of '{}' writes '{}' onto a '{}' it never declared it writes",
                    declared.name,
                    path.joined(),
                    unit_name.unwrap_or_default()
                ),
            );
            return None;
        }
        // Recorded last: the image emits `MEM.STORE` from this access, and an access for a write the checker
        // refused would be an instruction built on a permission nobody granted.
        self.read_slot(
            &path.joined(),
            &[Source::Field(field)],
            false,
            Some(slot),
            location,
        );
        Some(inferred)
    }

    // -------------------------------------------------------------------- reads

    /// One operand of one statement, inferred so that every reference it resolves is recorded under the
    /// statement that wrote it.
    fn operand(&mut self, declared: &Declared, expr: &Expr, reader: Reader, location: &Loc) -> Ty {
        let probe = expr.clone();
        let spot = location.clone();
        let index = declared.index;
        self.observing(reader, move |this| {
            this.infer(&probe, Scope::Operation(index), spot)
        })
    }

    /// `MEM.FIND` carries one field and one value, and that is what makes a found row provably one row. A rule
    /// an instruction could not carry is refused rather than approximated by a scan, because the approximation
    /// is the difference between a refusal and a write to the wrong product.
    ///
    /// # Why the rule is not inferred as an expression
    ///
    /// `part.sku == sku` reads a *column* on its left, and every other `==` in the grammar refuses one: an
    /// operator cannot compare a whole collection against a value and mean anything. A `find` means something
    /// by it — the statement selects the rows holding that value, which is the only thing the instruction can
    /// do — so the two sides are inferred apart and compared as the values a row holds. The alternative was
    /// letting the operator rule answer, which would have refused the one rule `MEM.FIND` exists to state.
    ///
    /// An optional column is comparable for the same reason: [`Frame::find`](crate::execution::Frame::find)
    /// skips a row that holds nothing rather than failing the call, so `note == 'x'` is a selection over the
    /// rows that answered, which is what an author means by it.
    fn find_rule(&mut self, declared: &Declared, statement: &Stmt, reader: Reader, location: &Loc) {
        let Stmt::Find {
            from,
            binding,
            r#where: Some(expr),
        } = statement
        else {
            return;
        };
        let roots = [&*from.name, &*binding.name];
        // Exactly one side, not at least one: `stock.sku == row.sku` names two columns and `MEM.FIND` carries
        // one, so accepting it would compile a rule the instruction cannot state. The predicate itself lives in
        // the grammar, because the [image](crate::compiler::image) splits the same rule by the same test and
        // the two passes disagreeing about which side searches is the difference between a column and a value.
        let shaped = match &expr.kind {
            ExprKind::Bin {
                op: BinOp::Eq,
                lhs,
                rhs,
            } => names_field(lhs, roots) ^ names_field(rhs, roots),
            _ => false,
        };
        if !shaped {
            self.error(
                code::OPERATION_BODY_FIND_RULE,
                location.clone(),
                format!(
                    "the rule of a 'find' from '{}' has to be exactly one of its fields against one value, \
                     as '{}.label == 3' is",
                    from.name, from.name
                ),
            );
            // Still walked, because what a refused rule *reads* is a second question: a body reaching outside
            // its footprint is reported against the footprint even when its shape was already wrong.
            self.operand(declared, expr, reader, location);
            return;
        }
        // The split is the grammar's, so that the field this pass compared types on is the one the image puts
        // in the word.
        let Some((column, value)) = statement.find_rule() else {
            return;
        };
        let searched = self.operand(declared, column, reader, location);
        let wanted = self.operand(declared, value, reader, location);
        if !self.is_failed(&searched)
            && !self.is_failed(&wanted)
            && !compatible(&wanted.type_, &searched.type_)
        {
            self.error(
                code::TYPE_MISMATCH,
                location.clone(),
                format!(
                    "'{}' searches '{}' for {}, which its '{}' column cannot hold",
                    declared.name, column, wanted.type_, searched.type_
                ),
            );
        }
    }

    /// Every reference the statement resolved had to be inside the footprint.
    ///
    /// `except` is the effect this statement's verb was already refused for; see [`statement`](Self::statement).
    fn footprint(&mut self, declared: &Declared, since: usize, except: Option<Effect>) {
        if self.accesses.len() == since {
            return;
        }
        // Cloned so that reporting may take the checker back.
        let fresh = self.accesses[since..].to_vec();
        for access in fresh {
            for source in access.sources {
                let Some(effect) = self.owner(source) else {
                    // An operation argument is state the caller supplied, not state the footprint governs.
                    continue;
                };
                if except == Some(effect) {
                    continue;
                }
                if !declared.allows(effect) {
                    self.error(
                        code::OPERATION_BODY_UNDECLARED_READ,
                        access.location.clone(),
                        format!(
                            "the body of '{}' reads '{}' there, which resolves to '{}' its signature \
                             neither reads nor writes",
                            declared.name,
                            access.path,
                            self.effect_label(effect)
                        ),
                    );
                }
            }
        }
    }

    /// The declared effect a reference depends on.
    fn owner(&self, source: Source) -> Option<Effect> {
        match source {
            Source::Field(id) => self.ir.field_owner(id).map(|owner| match owner {
                FieldOwner::Unit(index, _) => Effect::Unit(self.ir.units[index].id),
                FieldOwner::Relation(index, _) => Effect::Relation(self.ir.relations[index].id),
            }),
            Source::Members(id) => Some(Effect::Unit(id)),
            Source::Links(id) => Some(Effect::Relation(id)),
        }
    }

    fn effect_label(&self, effect: Effect) -> String {
        match effect {
            Effect::Unit(id) => format!("unit '{}'", self.ir.symbol_path(id)),
            Effect::Relation(id) => format!("relation '{}'", self.ir.symbol_path(id)),
        }
    }
}
