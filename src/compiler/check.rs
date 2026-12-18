//! Semantic analysis and type validation of the UAR-IR.
//!
//! # What "validated before activation" has to mean
//!
//! The runtime's central promise is that a definition cannot be activated unless it is
//! coherent. Coherence decomposes into four questions, answered here in order:
//!
//! 1. **Does every name denote something?** Every path in a constraint, derived property,
//!    precondition or UI binding resolves to a declared concept, or the definition is
//!    rejected. Because identity is content-addressed, a dangling reference is decidable at
//!    compile time; there is no excuse for discovering it while a user is waiting.
//! 2. **Does every expression have a type?** Inference is bottom-up and never guesses:
//!    `stock >= 0` is only meaningful because `stock` was declared `int`.
//! 3. **Is every effect declared?** A guard may only read what the operation declared in
//!    `reads`. This is not tidiness — the dependency engine recomputes exactly the declared
//!    footprint, so an undeclared read means a stale derived value after a commit, which is a
//!    correctness bug that no test would ever catch.
//! 4. **Is the state graph safe to mutate?** A relation may not cascade in both directions, and a
//!    `unique` claim must be one an index could back. Both are reachability questions about a graph the
//!    memory engine now really builds, so a rule that only *looks* enforceable is refused here rather
//!    than discovered at the first write.
//!
//! # Two things the checker deliberately refuses
//!
//! **Implicit null.** An optional property reads as `T?`, and arithmetic, comparison or
//! concatenation on `T?` is rejected with a hint to write `coalesce(x, d)` or `is_set(x)`. A
//! runtime that treats absence as zero invents facts, and an application whose invented facts
//! are persisted cannot be recovered honestly.
//!
//! **The division operator.** `/` parses and is then rejected. Integer division truncates and
//! decimal division needs a scale and a rounding mode; both are the application's decision. The
//! functions `div(a, b, scale)`, `div_down` and `div_even` force that choice into the text.
//!
//! # Navigation is not implied by a dot
//!
//! `product.price` means "the price property of the product collection". It never means "walk
//! from a product to something related". Reachability between units is expressed by a declared
//! relation, so the dependency graph stays complete: if the runtime cannot see a step, the step
//! does not exist, and an incremental update can therefore be proven sufficient.
//!
//! # How the directory is cut
//!
//! One file per question above, plus the three shared halves: inference (what is the type of this
//! expression), resolution (what does this name denote) and the statement walk (which names exist yet). A pass
//! reads the IR and reports; the IR is never repaired. What a pass must hand onward — the references it proved
//! — is recorded as [dependency facts](crate::dependency::Fact) rather than recomputed later, because a second
//! resolver would eventually disagree with the type checker about what a name meant.
//!
//! Two files answer questions the four above do not contain: `bodies` walks an operation's own
//! statements, and `migrations` reads the only declaration whose subject is an *earlier* version of
//! the document. Both stop short of the whole judgement, for the same reason in different words: whether a body's
//! write is legal is the Memory Engine's answer at commit time, and whether a declared rename can be walked is
//! the [Lifecycle Engine's](crate::lifecycle::alias) answer against a store that exists. A compiler pass may only
//! decide what is decidable inside a document.

use std::collections::HashSet;

use crate::definition::expression::{BinOp, Expr, ExprKind, Func};
use crate::definition::ir::{
    ApplicationIr, Cardinality, Effect, FieldOwner, Mode, OnDelete, OperationIr, PropertyIr,
    RelationIr, Severity, UnitIr,
};
use crate::dependency::{Fact, Observer};
use crate::diagnostic::{Diagnostic, Key, Loc, code};
use crate::identity::SymbolId;
use crate::value::{MAX_DECIMAL_SCALE, Type, Value};

mod bodies;
mod declarations;
mod experience;
mod graph;
mod inference;
mod migrations;
mod observe;
mod operations;
mod resolution;

/// What the checker hands the rest of the pipeline.
///
/// Two views of one set of resolutions, produced in the same instant, so they cannot disagree:
/// [`facts`](Fact) drive ordering, [`accesses`](Access) drive code generation.
pub struct Analysis {
    pub facts: Vec<Fact>,
    pub accesses: Vec<Access>,
}

impl Analysis {
    /// The reads one declaration proved for one written path.
    ///
    /// A path spelled identically twice in the same expression denotes the same thing, because the
    /// scope cannot change mid-expression — so the first record answers for both. Across a *body* it need not:
    /// a [statement](Reader::Body) is its own reader precisely because `row.count` means one binding in the
    /// statement that found `row` and nothing at all in the statement before it.
    pub fn access(&self, reader: Reader, path: &str) -> Option<&Access> {
        self.accesses
            .iter()
            .find(|access| access.reader == reader && &*access.path == path)
    }

    /// Every read recorded for one declaration, in the order they were first met.
    pub fn for_reader(&self, reader: Reader) -> Vec<&Access> {
        self.accesses
            .iter()
            .filter(|access| access.reader == reader)
            .collect()
    }
}

/// Report every problem in a constructed IR, and record every state reference the checker proved.
///
/// The IR is not mutated, even where a check could plausibly repair a declaration: a definition
/// that needs repair is not the definition the author wrote, and silent repair is how runtimes
/// end up executing something nobody designed.
pub fn check(ir: &ApplicationIr, diagnostics: &mut crate::diagnostic::Diagnostics) -> Analysis {
    let mut checker = Checker {
        ir,
        diagnostics,
        reader: None,
        locals: Vec::new(),
        facts: Vec::new(),
        accesses: Vec::new(),
    };
    checker.units();
    checker.relations();
    checker.constraints();
    checker.operations();
    checker.bodies();
    checker.capabilities();
    checker.views();
    checker.migrations();
    Analysis {
        facts: checker.facts,
        accesses: checker.accesses,
    }
}

/// One reference the checker resolved, kept as written so the image can emit its instructions
/// without resolving anything a second time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Access {
    /// The declaration that performed the read.
    pub reader: Reader,
    /// The dotted reference as the author spelled it.
    pub path: Box<str>,
    /// What it denoted, in the order the runtime needs it: a traversal reads the links before it
    /// reads the membership it lands on.
    pub sources: Vec<crate::dependency::Source>,
    /// Whether the reference yields a set rather than one value. This is the one thing a source
    /// cannot imply: `order.total` and `this.total` name the same field and fetch it differently.
    ///
    /// A body's own names always answer `false`: a binding holds one instance, which is the whole
    /// reason a body can write to what it found.
    pub set: bool,
    /// The activation slot the reference was read through, when the path started at a body's own name.
    pub slot: Option<Slot>,
    pub location: Loc,
}

/// The name a body's reference started at, and the instance it denotes.
///
/// Carried on the [access](Access) rather than re-derived by the image, because which statement bound
/// `row` is a fact about the body's order and scope — exactly what this pass has already worked out. The
/// image needs both halves: the binding to put the instance back on the stack, and the unit to stand on it,
/// since every write a body makes lands on the instance the activation stands on rather than on one the
/// instruction names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot {
    /// The binding the path was rooted at: the operand of `LOG.BIND` and `LOG.LOCAL`.
    pub local: SymbolId,
    /// The unit its instance belongs to: the operand of `MEM.STAND`.
    pub unit: SymbolId,
}

/// A name one statement of the body being checked introduced, and what it denotes.
///
/// Held on the checker beside [`reader`](Checker::reader) rather than passed down as another
/// [`Scope`] variant: a body's scope is not a kind of declaration, and threading it through every
/// inference call site would make a statement's lexical reach look like the thing it is checked *against*
/// rather than the thing it happens to be inside.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Local {
    /// Interned while lowering, and what an instruction names.
    pub binding: SymbolId,
    /// The unit the instance belongs to. For a `find` across a relation this is the unit the relation
    /// reaches, because that is the kind of instance the traversal hands back.
    pub unit: SymbolId,
    pub name: Box<str>,
}

/// Whose reads a resolution belongs to.
///
/// The distinction is not bookkeeping. A [`crate::dependency::Observer`] is a declaration the
/// dependency graph *orders*, so what it reads becomes an edge and a staleness obligation. A guard is
/// read at call time and can never be stale, so its reads are recorded for code generation only —
/// which is why they must still come from the checker rather than from a later pass that would have
/// to re-resolve them and could quietly disagree.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reader {
    /// A derived field, a constraint or a binding: its reads become facts.
    State(Observer),
    /// An operation precondition: its reads are compiled, never ordered.
    Guard(SymbolId),
    /// One statement of an operation body: compiled like a guard, and attributed to the statement rather
    /// than to the operation because a body's scope changes from one line to the next.
    ///
    /// `statement` is the position [`steps`](crate::definition::statement::Body::steps) assigns, which is
    /// the one numbering the checker and the image share.
    Body { operation: SymbolId, statement: u32 },
}

/// What a bare name may resolve to. Indexes, not references, so that resolution can report
/// diagnostics while it reads the IR.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Scope {
    /// Application-wide: only named collections exist.
    App,
    /// One instance of a unit; `this` is that instance.
    Unit(usize),
    /// One edge of a relation; `this` is the edge, `focus` is the endpoint being quantified.
    Relation { relation: usize, focus: usize },
    /// Inside an operation signature or precondition.
    Operation(usize),
}

/// An inferred expression, with the two facts the runtime needs beyond its type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Ty {
    pub(super) type_: Type,
    /// A multiset: instances of a unit, or a projection over a traversal. Only aggregating
    /// functions may consume one.
    pub(super) set: bool,
    /// A stored property of the scope instance, and therefore a legal write target.
    pub(super) stored: bool,
}

impl Ty {
    pub(super) fn value(type_: Type) -> Self {
        Ty {
            type_,
            set: false,
            stored: false,
        }
    }

    pub(super) fn collection(type_: Type) -> Self {
        Ty {
            type_,
            set: true,
            stored: false,
        }
    }

    pub(super) fn property(type_: Type, derived: bool) -> Self {
        Ty {
            type_,
            set: false,
            stored: !derived,
        }
    }

    pub(super) fn failed() -> Self {
        Ty {
            type_: Type::Error,
            set: false,
            stored: false,
        }
    }
}

pub(super) struct Checker<'a> {
    pub(super) ir: &'a ApplicationIr,
    pub(super) diagnostics: &'a mut crate::diagnostic::Diagnostics,
    /// The declaration whose expression is being inferred, while one is being inferred. Every
    /// resolved reference is attributed to it, which is what makes the recorded facts the checker's
    /// own conclusions rather than a later pass' guess.
    pub(super) reader: Option<Reader>,
    /// The names the statements of the body in hand have introduced so far, innermost last.
    ///
    /// Empty for every other declaration, which is what keeps `this` and `_input` the only roots a rule,
    /// a binding or a precondition can start at.
    pub(super) locals: Vec<Local>,
    pub(super) facts: Vec<Fact>,
    /// One entry per resolved reference, in the order they were first met.
    pub(super) accesses: Vec<Access>,
}

impl Checker<'_> {
    pub(super) fn error(&mut self, code: &'static str, location: Loc, message: impl Into<String>) {
        self.diagnostics
            .push(Diagnostic::error(code, location, message));
    }

    pub(super) fn warn(&mut self, code: &'static str, location: Loc, message: impl Into<String>) {
        self.diagnostics
            .push(Diagnostic::warning(code, location, message));
    }

    pub(super) fn unit(&self, index: usize) -> Option<&UnitIr> {
        self.ir.units.get(index)
    }

    pub(super) fn scope_unit(&self, scope: Scope) -> Option<&UnitIr> {
        match scope {
            Scope::Unit(index) => self.unit(index),
            Scope::Relation { focus, .. } => self.unit(focus),
            _ => None,
        }
    }

    pub(super) fn scope_relation(&self, scope: Scope) -> Option<&RelationIr> {
        match scope {
            Scope::Relation { relation, .. } => self.ir.relations.get(relation),
            _ => None,
        }
    }

    /// Re-attribute an offset inside a declaration string to the enclosing document field, so
    /// that a diagnostic points at the sub-expression rather than the whole rule.
    pub(super) fn at(&self, location: &Loc, offset: usize) -> Loc {
        match location {
            Loc::Expr {
                field,
                offset: base,
            } => Loc::Expr {
                field: field.clone(),
                offset: *base + offset,
            },
            other => other.clone(),
        }
    }

    /// Is a reference being resolved from inside an operation body?
    ///
    /// The one place a name may denote a statement's own binding, and therefore the one place an unknown
    /// name is worth saying differently: *"`row` is not a name this body introduced"* is a sentence about
    /// the statement above it, where *"not a property in scope"* is not.
    pub(super) fn in_body(&self) -> bool {
        matches!(self.reader, Some(Reader::Body { .. }))
    }
}

/// Can a value inferred as `from` be stored where `into` was declared?
pub(super) fn compatible(from: &Type, into: &Type) -> bool {
    if matches!(from, Type::Error) || matches!(into, Type::Error) {
        return true;
    }
    match (from, into) {
        (Type::Decimal(from_scale), Type::Decimal(into_scale)) => from_scale <= into_scale,
        (Type::Int, Type::Decimal(_)) => true,
        (Type::Text { .. }, Type::Text { .. }) => true,
        (Type::Enum { variants: a }, Type::Enum { variants: b }) => a
            .iter()
            .all(|variant| b.iter().any(|other| other == variant)),
        (Type::Enum { .. }, Type::Text { .. }) | (Type::Text { .. }, Type::Enum { .. }) => true,
        (Type::Optional(a), Type::Optional(b)) => compatible(a, b),
        (Type::List(a), Type::List(b)) => compatible(a, b),
        (Type::Unit(a), Type::Unit(b)) => a == b,
        (a, b) => a == b,
    }
}

/// Are two types safe to compare with the runtime's total ordering?
pub(super) fn comparable(left: &Type, right: &Type) -> bool {
    if matches!(left, Type::Error) || matches!(right, Type::Error) {
        return true;
    }
    let (left, right) = (left.inner(), right.inner());
    match (left, right) {
        (Type::Bool, Type::Bool)
        | (Type::Int, Type::Int)
        | (Type::Decimal(_), Type::Decimal(_))
        | (Type::Int, Type::Decimal(_))
        | (Type::Decimal(_), Type::Int)
        | (Type::Text { .. }, Type::Text { .. })
        | (Type::Bytes { .. }, Type::Bytes { .. })
        | (Type::Date, Type::Date)
        | (Type::Timestamp, Type::Timestamp) => true,
        (Type::Enum { .. }, Type::Text { .. }) | (Type::Text { .. }, Type::Enum { .. }) => true,
        (Type::Unit(a), Type::Unit(b)) => a == b,
        (Type::List(a), Type::List(b)) => comparable(a, b),
        (Type::Optional(a), Type::Optional(b)) => comparable(a, b),
        _ => false,
    }
}

/// The type that can hold either operand.
pub(super) fn wider(left: &Type, right: &Type) -> Type {
    match (left.inner(), right.inner()) {
        (Type::Decimal(a), Type::Decimal(b)) => Type::Decimal((*a).max(*b)),
        (Type::Decimal(scale), Type::Int) | (Type::Int, Type::Decimal(scale)) => {
            Type::Decimal(*scale)
        }
        (Type::Text { .. }, Type::Text { .. }) => Type::Text { max: None },
        _ => left.clone(),
    }
}

// ------------------------------------------------------------------ public helpers

/// The declaration that owns a property or attribute identity. Used by the experience engine to
/// label a control from its schema, and by the dependency engine to group invalidations.
pub fn owner(ir: &ApplicationIr, property: SymbolId) -> Option<FieldOwner> {
    ir.field_owner(property)
}

/// Both endpoints of a relation, in declaration order.
pub fn endpoints<'a>(
    ir: &'a ApplicationIr,
    relation: &RelationIr,
) -> (Option<&'a UnitIr>, Option<&'a UnitIr>) {
    (ir.unit(relation.from), ir.unit(relation.to))
}

/// How a failed rule will be described to a user.
pub fn describe_severity(severity: Severity) -> &'static str {
    match severity {
        Severity::Error => "must hold",
        Severity::Warning => "should hold",
    }
}
