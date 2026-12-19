//! Operation-body lowering: turning one statement list into `statement::Stmt`s.
//!
//! The identity helpers (`path`, `declare`, `reference`, `name_check`, `effect`) and the expression
//! lowering live elsewhere in this module; this child holds the verbs — find, create, set, link, if,
//! refuse, return — and the checks that keep a statement's operands exactly those its verb takes.

use crate::definition::expression::{ExprKind, Path};
use crate::definition::ir::Effect;
use crate::definition::statement;
use crate::definition::surface::StmtWire;
use crate::diagnostic::{Diagnostic, Key, Loc, code};
use crate::identity::Kind;

use super::Lower;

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
    /// Lower an operation body. The order is preserved because the order *is* the semantics: a pass that
    /// sorted statements would be free to move a write ahead of the read that justified it.
    ///
    /// Nothing here checks what the body does against what the signature declared. That is
    /// [`crate::compiler::check`]'s job, and the split matters: this pass can say whether a statement is
    /// well-formed on its own, while only a pass holding the whole operation can say whether `row` was ever
    /// introduced or whether `stock` was granted to be read.
    pub(super) fn body(
        &mut self,
        wire: &[StmtWire],
        owner: &str,
        location: &Loc,
    ) -> statement::Body {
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
}
