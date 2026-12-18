//! Operation bodies: the statements a command is written in.
//!
//! # Why this is a module beside [`crate::definition::expression`] and not another form inside it
//!
//! An expression answers a question about state that already exists. It cannot create an instance, cannot
//! move a number into a stored field, and cannot fail on purpose — which is exactly why
//! [`expression`](crate::definition::expression) may be total, may be evaluated twice, and may be cached. A
//! body is the opposite kind of thing: its purpose is to change *which* facts hold. Folding the two into one
//! grammar would give every rule in a definition the possibility of an effect, and the
//! [Dependency Engine](crate::dependency) would no longer know whether a derivation it recomputed was a
//! recomputation or a write.
//!
//! So this module keeps them apart, and reuses [`expression`](crate::definition::expression) for everything
//! *inside* a statement. The operands of `where`, `to`, `if` and `refuse` are ordinary expressions: one
//! grammar for rules, one grammar for steps, and an author never learns a third way to write
//! `stock.sku == sku`.
//!
//! # The ten verbs
//!
//! | verb | spelled | what it decides |
//!|---|---|---|
//!| find | `{"find": "stock", "as": "row", "where": "stock.sku == sku"}` | one instance of a declared effect becomes a name in scope |
//!| create | `{"create": "stock", "as": "row"}` | a new instance of a unit exists, and is the name in scope |
//!| set | `{"set": "row.quantity", "to": "row.quantity + quantity"}` | a stored cell takes a value |
//!| unset | `{"unset": "row.note"}` | a stored cell stops holding one |
//!| erase | `{"erase": "row"}` | an instance stops existing |
//!| link | `{"link": "contains", "from": "order", "to": "product"}` | an edge exists |
//!| unlink | `{"unlink": "contains", "from": "order", "to": "product"}` | an edge stops existing |
//!| if | `{"if": "row.quantity >= quantity", "then": [...], "else": [...]}` | which of two lists runs |
//!| refuse | `{"refuse": "row.quantity < quantity", "message": "..."}` | the call fails, and says why |
//!| return | `{"return": ["row.label", "quantity"]}` | which values answer the call |
//!
//! A statement object carries **exactly one** verb, and every key it carries belongs to that verb:
//! `{"find": "stock", "create": "stock"}` and `{"set": "row.count", "where": "..."}` are both refused rather
//! than resolved by precedence. [`surface`](crate::definition::surface) enforces that an unknown key is an
//! error with `deny_unknown_fields`; the lowering in [`crate::compiler::lower`] enforces the same discipline
//! across verbs, because a body whose meaning depends on which key a reader noticed first is a body nobody
//! can review.
//!
//! # What a body cannot say
//!
//! **Iteration.** No `for`, no `while`, no range. Every statement acts on one instance, because a name bound
//! to a set whose size depends on data turns each later `set` into a claim about an unknown number of rows.
//! Work over a collection belongs to the [Dependency Engine](crate::dependency), which recomputes a closure
//! it can count before it runs. A loop inside an activation would be the one construct that can outlive the
//! transaction's read snapshot without the runtime learning about it.
//!
//! **Calling another operation.** Two commands in one activation means either a nested transaction, whose
//! conflict rules the caller cannot see, or a write the declaration never admitted. Compose at the level
//! where a footprint can show the writes.
//!
//! **Committing, or reading the file.** [`transaction`](crate::transaction) owns the bracket and
//! [`memory`](crate::memory) owns the bytes. A body stages records inside whichever bracket the coordinator
//! opened and stops there, which is what keeps a trap, a refused constraint and a panic on one path: nothing
//! reached the file because a body was never the thing that could reach it.
//!
//! # Identity inside a body
//!
//! A name a statement *introduces* (`as`) is resolved to a [`SymbolId`] while lowering, because the execution
//! image has to name it in an instruction and the instruction stream must be reproducible from the definition
//! bytes. A name a statement *consumes* (`erase`, `from`, `to`, `return`, the root of a `set` path) stays a
//! string, because what it means depends on the statements around it: `row` is `row` only after something
//! introduced it. Scope is a property of a whole body, so scope is resolved over the whole body by
//! [`crate::compiler::check`] — and a name nobody introduced is reported there, against the statement that
//! misspelled it.
//!
//! The walk that resolves it is [`Body::steps`], and there is exactly one. A check records what a statement
//! reached for under that statement's own identity, and the [image](crate::compiler::image) later asks the
//! same question by the same identity; two passes that each counted the statements their own way would compile
//! an access the checker never granted.

use std::fmt;

use crate::definition::expression::{BinOp, Expr, ExprKind, Path};
use crate::definition::ir::Effect;
use crate::identity::SymbolId;

/// How deeply `if` may nest. Bodies arrive from JSON, so this bounds somebody else's file, and lowering walks
/// it recursively: [`expression`](crate::definition::expression) sets its own bound for the same reason, and
/// the image pass bounds the whole plan ([`crate::compiler::image::MAX_STEPS`]) — none of the three may be
/// the only guard.
pub const MAX_DEPTH: usize = 16;

/// The verbs a statement object may spell, in the order [`surface`](crate::definition::surface) reads them.
pub const VERBS: [&str; 10] = [
    "find", "create", "set", "unset", "erase", "link", "unlink", "if", "refuse", "return",
];

/// A declared concept a statement names, with the spelling that named it.
///
/// The identity is what an instruction carries and the name is what a diagnostic says, so both are kept, as
/// every other IR type keeps them. A statement that stored only an identity could not be reprinted for the
/// author who wrote it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectRef {
    pub effect: Effect,
    pub name: Box<str>,
}

impl EffectRef {
    pub fn symbol(&self) -> SymbolId {
        self.effect.symbol()
    }
}

/// A name a statement introduces into its body's scope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binding {
    pub id: SymbolId,
    pub name: Box<str>,
}

/// One lowered statement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stmt {
    /// `{"find": "stock", "as": "row", "where": "stock.sku == sku"}`
    ///
    /// Exactly one instance answers. No instance and more than one are both refusals at run time: a `find`
    /// that quietly bound nothing would make every later statement in the body a statement about nothing,
    /// and that reports as success.
    Find {
        from: EffectRef,
        binding: Binding,
        r#where: Option<Expr>,
    },
    /// `{"create": "stock", "as": "row"}`
    ///
    /// A unit, never a relation — an edge is brought into existence by [`Stmt::Link`], which states both
    /// endpoints, because an edge with one end is not a fact about the world.
    Create { unit: EffectRef, binding: Binding },
    /// `{"set": "row.quantity", "to": "row.quantity + quantity"}`
    Set { target: Path, value: Expr },
    /// `{"unset": "row.note"}`
    Unset { target: Path },
    /// `{"erase": "row"}`
    ///
    /// Deletion follows the relation's declared `on_delete`: the body names the instance and the
    /// [graph](crate::memory) decides what the edge rules oblige, because cascading is a property of the
    /// relation and not of whichever command happened to ask first.
    Erase { target: Box<str> },
    /// `{"link": "contains", "from": "order", "to": "product"}`
    Link {
        relation: EffectRef,
        from: Box<str>,
        to: Box<str>,
    },
    /// `{"unlink": "contains", "from": "order", "to": "product"}`
    Unlink {
        relation: EffectRef,
        from: Box<str>,
        to: Box<str>,
    },
    /// `{"if": "row.quantity >= quantity", "then": [...], "else": [...]}`
    ///
    /// Both branches are complete statement lists. There is no `switch` and no condition-free `else if`
    /// chain: a chain is written as a nested `else`, which keeps the lowering — and the join the image
    /// checks between the branches — a rule about two paths rather than a rule about *n*.
    If {
        cond: Expr,
        then: Vec<Stmt>,
        otherwise: Vec<Stmt>,
    },
    /// `{"refuse": "row.quantity < quantity", "message": "not enough stock"}`
    ///
    /// The body's own guard. A declared `precondition` is what the *caller* promised and is reported to the
    /// caller; this is what the application requires of its own state partway through, and the two arrive
    /// with different explanations even though the mechanism is the same trap.
    Refuse { when: Expr, message: Box<str> },
    /// `{"return": ["row.label", "quantity"]}`
    ///
    /// The values that answer the call, by name. Position comes from the declared `outputs`, which is why this
    /// is a list of names and not of expressions: an output has a type the declaration already settled, and an
    /// expression here would be a second, unchecked way to produce a value. A name is either an argument of the
    /// call or `<row>.<property>` — a row itself answers nothing, because no output can be declared to hold an
    /// instance.
    Return { values: Vec<Box<str>> },
}

impl Stmt {
    /// The name this statement introduces, if it introduces one.
    pub fn introduces(&self) -> Option<&Binding> {
        match self {
            Stmt::Find { binding, .. } | Stmt::Create { binding, .. } => Some(binding),
            _ => None,
        }
    }

    /// The two halves of a `find`'s rule, in the order the instruction needs them: the field searched, then
    /// the value it is searched for.
    ///
    /// [`check`](crate::compiler::check) refuses every other shape — one field of the collection against one
    /// value, which is what makes the answer provably one row — so `None` means a definition that has already
    /// been rejected rather than a body that compiles another way. Stating the split once, in the grammar, is
    /// what keeps the checker's rule and the image's `MEM.FIND` from disagreeing about which side of an `==`
    /// carries a field, which is the difference between searching a column and searching a value.
    pub fn find_rule(&self) -> Option<(&Expr, &Expr)> {
        let Stmt::Find {
            from,
            binding,
            r#where: Some(expr),
        } = self
        else {
            return None;
        };
        let ExprKind::Bin {
            op: BinOp::Eq,
            lhs,
            rhs,
            ..
        } = &expr.kind
        else {
            return None;
        };
        let roots = [&*from.name, &*binding.name];
        if names_field(lhs, roots) {
            Some((lhs, rhs))
        } else if names_field(rhs, roots) {
            Some((rhs, lhs))
        } else {
            None
        }
    }

    /// Every expression the statement evaluates, including the expressions inside its branches. The footprint
    /// check in [`crate::compiler::check`] walks this: a body may only read what the operation declared, and
    /// a read hidden three `if`s deep is the case that makes a signature a lie.
    pub fn each_expr(&self, visit: &mut impl FnMut(&Expr)) {
        match self {
            Stmt::Find { r#where, .. } => {
                if let Some(expr) = r#where {
                    visit(expr);
                }
            }
            Stmt::Set { value, .. } => visit(value),
            Stmt::If {
                cond,
                then,
                otherwise,
            } => {
                visit(cond);
                for statement in then.iter().chain(otherwise) {
                    statement.each_expr(visit);
                }
            }
            Stmt::Refuse { when, .. } => visit(when),
            Stmt::Create { .. }
            | Stmt::Unset { .. }
            | Stmt::Erase { .. }
            | Stmt::Link { .. }
            | Stmt::Unlink { .. }
            | Stmt::Return { .. } => {}
        }
    }

    /// The paths this statement's expressions read, in the order first met, with repeats dropped. Shaped like
    /// [`Expr::reads_all`], so one comparison against a declared footprint covers both.
    pub fn reads(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        self.each_expr(&mut |expr| {
            for path in expr.reads_all() {
                if !out.contains(&path) {
                    out.push(path);
                }
            }
        });
        out
    }

    /// Whether this statement can change the state.
    pub fn mutates(&self) -> bool {
        match self {
            Stmt::Create { .. }
            | Stmt::Set { .. }
            | Stmt::Unset { .. }
            | Stmt::Erase { .. }
            | Stmt::Link { .. }
            | Stmt::Unlink { .. } => true,
            Stmt::If {
                then, otherwise, ..
            } => then.iter().any(Stmt::mutates) || otherwise.iter().any(Stmt::mutates),
            Stmt::Find { .. } | Stmt::Refuse { .. } | Stmt::Return { .. } => false,
        }
    }

    /// Whether this statement hands values back to the caller, anywhere in it.
    pub fn returns(&self) -> bool {
        match self {
            Stmt::Return { .. } => true,
            Stmt::If {
                then, otherwise, ..
            } => then.iter().any(Stmt::returns) || otherwise.iter().any(Stmt::returns),
            _ => false,
        }
    }

    /// How deeply the branches below this statement nest, counting this statement's own level.
    pub fn depth(&self) -> usize {
        match self {
            Stmt::If {
                then, otherwise, ..
            } => {
                1 + then
                    .iter()
                    .map(Stmt::depth)
                    .chain(otherwise.iter().map(Stmt::depth))
                    .max()
                    .unwrap_or(0)
            }
            _ => 1,
        }
    }
}

/// Does this operand name one field of the collection a `find` reaches into?
///
/// Spelled either by the effect (`stock.sku`) or by the row it is about to bind (`row.sku`), because
/// `{"find": "stock"}` binds `stock` and an author who then writes `stock.sku` has said the same thing twice.
/// Which of the two the root is makes no difference to the instruction, which names a field.
pub(crate) fn names_field(expr: &Expr, roots: [&str; 2]) -> bool {
    match &expr.kind {
        ExprKind::Path(path) => {
            path.segments.len() == 2 && roots.iter().any(|root| &*path.segments[0].text == *root)
        }
        _ => false,
    }
}

impl fmt::Display for Stmt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Stmt::Find {
                from,
                binding,
                r#where,
            } => {
                write!(f, "find {} as {}", from.name, binding.name)?;
                if let Some(expr) = r#where {
                    write!(f, " where {expr}")?;
                }
                Ok(())
            }
            Stmt::Create { unit, binding } => write!(f, "create {} as {}", unit.name, binding.name),
            Stmt::Set { target, value } => write!(f, "set {} = {value}", target.joined()),
            Stmt::Unset { target } => write!(f, "unset {}", target.joined()),
            Stmt::Erase { target } => write!(f, "erase {target}"),
            Stmt::Link { relation, from, to } => {
                write!(f, "link {} from {from} to {to}", relation.name)
            }
            Stmt::Unlink { relation, from, to } => {
                write!(f, "unlink {} from {from} to {to}", relation.name)
            }
            Stmt::If {
                cond,
                then,
                otherwise,
            } => {
                write!(f, "if {cond} then [")?;
                render(f, then)?;
                write!(f, "]")?;
                if !otherwise.is_empty() {
                    write!(f, " else [")?;
                    render(f, otherwise)?;
                    write!(f, "]")?;
                }
                Ok(())
            }
            Stmt::Refuse { when, message } => write!(f, "refuse {when} : \"{message}\""),
            Stmt::Return { values } => {
                write!(f, "return")?;
                for (at, name) in values.iter().enumerate() {
                    write!(f, "{}{name}", if at == 0 { " " } else { ", " })?;
                }
                Ok(())
            }
        }
    }
}

/// Statements inside brackets: separated by `;`, so that a branch stays on its statement's line and a body's
/// line count is its statement count wherever it is printed.
fn render(f: &mut fmt::Formatter<'_>, statements: &[Stmt]) -> fmt::Result {
    for (at, statement) in statements.iter().enumerate() {
        write!(f, "{}{statement}", if at == 0 { "" } else { "; " })?;
    }
    Ok(())
}

/// One statement, with the number its place in the run order gives it and the arms below it.
///
/// A tree and not a flat list, because a body's scope is a tree: a row found inside a `then` arm is not a row
/// after the join, and a pass that was handed a list could not tell the two apart without re-deriving the
/// nesting. The statements a branch selects between are carried here rather than reached through
/// [`Stmt::If`] so that a walk visits each statement exactly once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step<'b> {
    /// Position in the run order, counting a branch before the arms it selects between — the order the
    /// machine meets statements in, and therefore the number a resolution is recorded against.
    pub at: u32,
    pub statement: &'b Stmt,
    /// The `then` arm. Empty unless this statement is an `if`.
    pub then: Vec<Step<'b>>,
    /// The `else` arm, spelled `"else"` here and in the document so a location agrees with the lowering.
    pub otherwise: Vec<Step<'b>>,
}

impl<'b> Step<'b> {
    /// The arms this statement selects between, with the key each is spelled by. One accessor, so that the
    /// pass checking a body and the pass emitting one address the same statement identically.
    pub fn branches(&self) -> [(&'static str, &[Step<'b>]); 2] {
        [("then", &self.then), ("else", &self.otherwise)]
    }

    /// Whether this statement decides between arms.
    pub fn is_branch(&self) -> bool {
        matches!(self.statement, Stmt::If { .. })
    }
}

/// The lowered body of one operation: its statements, in the order written.
///
/// A type rather than a `Vec`, because the questions that matter are asked of a body as a whole — does it
/// write anything, what does it read, is it empty — and each belongs to the body rather than to whoever holds
/// the list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Body {
    pub statements: Vec<Stmt>,
}

impl Body {
    pub fn new(statements: Vec<Stmt>) -> Self {
        Body { statements }
    }

    pub fn is_empty(&self) -> bool {
        self.statements.is_empty()
    }

    pub fn len(&self) -> usize {
        self.statements.len()
    }

    /// Every path read anywhere in the body, in the order first met, with repeats dropped.
    pub fn reads(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for statement in &self.statements {
            for path in statement.reads() {
                if !out.contains(&path) {
                    out.push(path);
                }
            }
        }
        out
    }

    /// Whether any statement in the body can change the state.
    pub fn mutates(&self) -> bool {
        self.statements.iter().any(Stmt::mutates)
    }

    /// The deepest branch nesting, which is what [`MAX_DEPTH`] bounds.
    pub fn depth(&self) -> usize {
        self.statements.iter().map(Stmt::depth).max().unwrap_or(0)
    }

    /// Every statement, numbered in the order a machine will run it, with its arms attached.
    ///
    /// A branch is numbered before the statements it selects between because it is met before them: the
    /// instruction that decides comes first, and the arms follow. Nothing else in the body is skipped, so the
    /// numbering is total — a statement that cannot be reached has no number to be recorded under.
    pub fn steps(&self) -> Vec<Step<'_>> {
        let mut at = 0;
        Body::arm(&self.statements, &mut at)
    }

    /// One list of statements at the same nesting level, numbered as they are met.
    fn arm<'b>(statements: &'b [Stmt], at: &mut u32) -> Vec<Step<'b>> {
        statements
            .iter()
            .map(|statement| {
                let mine = *at;
                *at += 1;
                let (then, otherwise) = match statement {
                    Stmt::If {
                        then, otherwise, ..
                    } => (Body::arm(then, at), Body::arm(otherwise, at)),
                    _ => (Vec::new(), Vec::new()),
                };
                Step {
                    at: mine,
                    statement,
                    then,
                    otherwise,
                }
            })
            .collect()
    }

    /// Whether the body returns anything at all, which is what makes a declared output answerable.
    pub fn returns(&self) -> bool {
        self.statements.iter().any(Stmt::returns)
    }
}

impl fmt::Display for Body {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (at, statement) in self.statements.iter().enumerate() {
            if at > 0 {
                writeln!(f)?;
            }
            write!(f, "{statement}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::definition::expression::{self, ExprKind};
    use crate::value::Value;

    fn expr(text: &str) -> Expr {
        expression::parse(text).expect("test expression parses")
    }

    fn path(text: &str) -> Path {
        match expr(text).kind {
            ExprKind::Path(path) => path,
            other => panic!("expected a path, got {other:?}"),
        }
    }

    fn stock() -> EffectRef {
        EffectRef {
            effect: Effect::Unit(SymbolId(7)),
            name: "stock".into(),
        }
    }

    fn contains() -> EffectRef {
        EffectRef {
            effect: Effect::Relation(SymbolId(11)),
            name: "contains".into(),
        }
    }

    fn row() -> Binding {
        Binding {
            id: SymbolId(23),
            name: "row".into(),
        }
    }

    fn find() -> Stmt {
        Stmt::Find {
            from: stock(),
            binding: row(),
            r#where: Some(expr("stock.sku == sku")),
        }
    }

    #[test]
    fn introduced_name_keeps_both_its_identity_and_its_spelling() {
        let statement = find();
        let binding = statement.introduces().expect("a find introduces");
        assert_eq!(binding.id, SymbolId(23));
        assert_eq!(&*binding.name, "row");
        // A statement that only reads, or only names something already in scope, introduces nothing.
        assert!(
            Stmt::Erase {
                target: "row".into()
            }
            .introduces()
            .is_none()
        );
    }

    #[test]
    fn reads_reach_inside_a_branch() {
        let statement = Stmt::If {
            cond: expr("row.quantity >= quantity"),
            then: vec![Stmt::Set {
                target: path("row.quantity"),
                value: expr("row.quantity - quantity"),
            }],
            otherwise: vec![Stmt::Refuse {
                when: expr("row.note == \"\""),
                message: "not enough".into(),
            }],
        };
        let mut met = statement.reads();
        met.sort();
        assert_eq!(
            met,
            vec![
                "quantity".to_string(),
                "row.note".to_string(),
                "row.quantity".to_string()
            ],
            "a read inside a branch is still a read the footprint has to cover"
        );
    }

    #[test]
    fn a_read_is_counted_once_however_often_it_appears() {
        let body = Body::new(vec![
            find(),
            Stmt::Set {
                target: path("row.quantity"),
                value: expr("row.quantity + quantity"),
            },
        ]);
        let mut names = body.reads();
        names.sort();
        assert_eq!(
            names,
            vec![
                "quantity".to_string(),
                "row.quantity".to_string(),
                "sku".to_string(),
                "stock.sku".to_string()
            ]
        );
        assert_eq!(body.reads().len(), 4, "row.quantity appears twice");
    }

    #[test]
    fn mutation_is_a_property_of_the_statement_that_writes() {
        assert!(
            Stmt::Create {
                unit: stock(),
                binding: row(),
            }
            .mutates()
        );
        assert!(!find().mutates(), "reading is not writing");
        assert!(
            !Stmt::Refuse {
                when: expr("true"),
                message: "no".into()
            }
            .mutates(),
            "a refusal stops a call; it changes nothing"
        );
        // A branch that writes makes the test that chose it a statement that writes.
        assert!(
            Stmt::If {
                cond: expr("count > 0"),
                then: vec![Stmt::Erase {
                    target: "row".into()
                }],
                otherwise: vec![find()],
            }
            .mutates()
        );
        assert!(
            !Stmt::If {
                cond: expr("count > 0"),
                then: vec![find()],
                otherwise: vec![Stmt::Return {
                    values: vec!["row".into()]
                }],
            }
            .mutates()
        );
    }

    #[test]
    fn depth_counts_branch_levels_and_a_flat_body_is_one() {
        let leaf = Stmt::Set {
            target: path("row.note"),
            value: expr("\"held\""),
        };
        assert_eq!(leaf.depth(), 1);
        let once = Stmt::If {
            cond: expr("count > 0"),
            then: vec![leaf.clone()],
            otherwise: vec![],
        };
        assert_eq!(once.depth(), 2);
        assert_eq!(
            Stmt::If {
                cond: expr("count > 0"),
                then: vec![once.clone()],
                otherwise: vec![leaf],
            }
            .depth(),
            3
        );
        assert_eq!(Body::new(vec![once]).depth(), 2);
        assert_eq!(Body::default().depth(), 0);
    }

    #[test]
    fn a_body_prints_one_statement_per_line() {
        let body = Body::new(vec![
            find(),
            Stmt::Create {
                unit: stock(),
                binding: row(),
            },
            Stmt::If {
                cond: expr("row.quantity >= quantity"),
                then: vec![Stmt::Set {
                    target: path("row.quantity"),
                    value: expr("row.quantity - quantity"),
                }],
                otherwise: vec![Stmt::Refuse {
                    when: expr("row.quantity < quantity"),
                    message: "not enough stock".into(),
                }],
            },
            Stmt::Return {
                values: vec!["row".into(), "quantity".into()],
            },
        ]);
        let said = body.to_string();
        let lines: Vec<&str> = said.lines().collect();
        assert_eq!(lines.len(), 4, "{said}");
        assert_eq!(lines[0], "find stock as row where (stock.sku == sku)");
        assert_eq!(lines[1], "create stock as row");
        assert_eq!(lines[3], "return row, quantity");
        // A branch stays on its statement's line, so a body's line count is its statement count.
        assert!(lines[2].starts_with("if (row.quantity >= quantity) then ["));
        assert!(lines[2].contains("] else ["));
    }

    #[test]
    fn every_verb_has_a_rendering() {
        let statements = vec![
            find(),
            Stmt::Create {
                unit: stock(),
                binding: row(),
            },
            Stmt::Set {
                target: path("row.quantity"),
                value: expr("1"),
            },
            Stmt::Unset {
                target: path("row.note"),
            },
            Stmt::Erase {
                target: "row".into(),
            },
            Stmt::Link {
                relation: contains(),
                from: "order".into(),
                to: "stock".into(),
            },
            Stmt::Unlink {
                relation: contains(),
                from: "order".into(),
                to: "stock".into(),
            },
            Stmt::If {
                cond: expr("true"),
                then: vec![],
                otherwise: vec![],
            },
            Stmt::Refuse {
                when: expr("true"),
                message: "no".into(),
            },
            Stmt::Return {
                values: vec!["row".into()],
            },
        ];
        assert_eq!(statements.len(), VERBS.len());
        for statement in &statements {
            let said = statement.to_string();
            let verb = said.split(' ').next().expect("a rendering is never empty");
            assert!(VERBS.contains(&verb), "'{said}' does not start with a verb");
            assert!(
                !said.contains("SymbolId(") && !said.contains("  "),
                "'{said}' leaks a debug shape or a double space"
            );
        }
        // `Display` is not `Debug`: a diagnostic quotes a statement to the person who wrote it.
        assert_ne!(statements[0].to_string(), format!("{:?}", statements[0]));
    }

    #[test]
    fn operands_use_the_one_expression_grammar() {
        let statement = Stmt::Set {
            target: path("row.note"),
            value: expr("\"held\""),
        };
        assert_eq!(statement.to_string(), "set row.note = \"held\"");
        // Nothing in this module re-parses an operand: an expression that came from `expression::parse`
        // carries the same tree a constraint carries, including its literals.
        assert!(matches!(
            expr("1 + 2").kind,
            ExprKind::Bin {
                op: expression::BinOp::Add,
                ..
            }
        ));
        assert_eq!(expr("1 + 2").to_string(), "(1 + 2)");
        assert_eq!(Value::Int(3).render(), "3");
    }

    #[test]
    fn steps_number_a_branch_before_the_arms_it_selects_between() {
        let inner = Stmt::If {
            cond: expr("count > 0"),
            then: vec![Stmt::Erase {
                target: "spare".into(),
            }],
            otherwise: vec![],
        };
        let body = Body::new(vec![
            find(),
            Stmt::If {
                cond: expr("row.count > 0"),
                then: vec![
                    Stmt::Set {
                        target: path("row.count"),
                        value: expr("1"),
                    },
                    inner,
                ],
                otherwise: vec![Stmt::Refuse {
                    when: expr("count > 1"),
                    message: "nothing to add".into(),
                }],
            },
            Stmt::Return {
                values: vec!["row".into()],
            },
        ]);
        let steps = body.steps();
        // The outer `if` is met before either arm, and the whole `then` arm before the `else`: this is the
        // order the program counter runs in, so it is the order a resolution is filed under.
        assert_eq!(
            steps.iter().map(|step| step.at).collect::<Vec<_>>(),
            vec![0, 1, 6],
            "the top level is numbered by where its statements sit"
        );
        assert_eq!(
            steps[1].then.iter().map(|s| s.at).collect::<Vec<_>>(),
            vec![2, 3]
        );
        assert_eq!(
            steps[1].otherwise.iter().map(|s| s.at).collect::<Vec<_>>(),
            vec![5]
        );
        assert_eq!(
            steps[1].then[1]
                .then
                .iter()
                .map(|s| s.at)
                .collect::<Vec<_>>(),
            vec![4]
        );
        assert_eq!(steps[1].then[1].otherwise, Vec::new());
        // Every statement is met once, so every statement has exactly one number to be recorded under.
        let counted = steps.len() + 2 + 1 + 1;
        assert_eq!(counted, 7, "seven statements, none double-counted");
        assert!(!steps[0].is_branch());
        assert!(steps[1].is_branch());
        // The keys are the ones the lowering spelled, so a diagnostic lands on the arm it means.
        assert_eq!(steps[1].branches()[0].0, "then", "{}", steps[1].statement);
        assert_eq!(steps[1].branches()[1].0, "else");
        assert_eq!(steps[1].branches()[0].1.len(), 2);
    }

    #[test]
    fn a_flat_body_numbers_in_the_order_written_and_an_empty_one_not_at_all() {
        let body = Body::new(vec![
            find(),
            Stmt::Return {
                values: vec!["row".into()],
            },
        ]);
        let steps = body.steps();
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0].at, 0);
        assert_eq!(steps[1].at, 1);
        assert!(body.returns(), "its last statement hands a row back");
        // A body that states nothing answers the question the checker asks of it.
        assert_eq!(Body::default().steps().len(), 0);
        assert!(!Body::default().returns());
        assert!(
            Body::new(vec![Stmt::Return {
                values: vec!["row".into()]
            }])
            .returns()
        );
        // …including when only one arm does, because a path that returns nothing is still a path.
        assert!(
            Body::new(vec![Stmt::If {
                cond: expr("count > 0"),
                then: vec![],
                otherwise: vec![Stmt::Return {
                    values: vec!["row".into()]
                }],
            }])
            .returns()
        );
    }
}
