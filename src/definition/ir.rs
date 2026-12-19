//! UAR-IR: the typed representation that is the source of truth for an application.
//!
//! # What this is, and what it is emphatically not
//!
//! The IR is not "the JSON, but in structs". It is the point where the runtime has *decided*
//! things the surface format could only suggest:
//!
//! * every concept owns a [`SymbolId`] that will not change when the app restarts;
//! * every declared type name has become a closed [`Type`], so nothing downstream re-parses
//!   the string `"decimal"`;
//! * every expression has been parsed once and its reads extracted, so the dependency engine
//!   can build edges without walking source text;
//! * every cross-reference has been resolved to an identity, so no later engine performs name
//!   lookups and no later engine can disagree about what a name meant.
//!
//! Because of that, the IR is immutable, fully indexed, and printable in a canonical order.
//! Two compilations of the same bytes produce identical output, which is what makes it
//! possible to *diff* an application between versions — the first real payoff of unified
//! identity.
//!
//! # The three graphs, and how one IR holds them
//!
//! The architecture names three structures that must share identity:
//!
//! | Structure | Lives as | Mutated by |
//!|---|---|---|
//! | Definition graph | this module: units, properties, relations, constraints | recompilation only |
//! | Execution representation | derived instruction arrays (milestone 2/3) | optimisation, never semantics |
//! | Live state graph | object and relation memory keyed by the same symbols (milestone 4) | transactions |
//!
//! The definition graph is the only one stored here. The other two are *derived* from it and
//! keyed by its identities, which is the concrete meaning of "one unified representation".
//!
//! # What a body changes, and what it does not
//!
//! An operation's [`body`](OperationIr::body) is carried here and it is *lowered*: the grammar
//! ([`statement`](crate::definition::statement)) numbers the statements, the plan assembler emits one
//! instruction sequence through them in the order the author wrote them, and both machines run the result.
//! What the declaration owns stays owned by it — gate, arguments, guard, the granted reads, the recomputation
//! the writes oblige and the verification — so a body cannot widen its own footprint, and the projected
//! columns a bodiless command answers with are replaced by the values its own `return` names.
//!
//! The mutating opcodes come from a body and nowhere else: `MEM.STORE`, `MEM.CREATE`, `MEM.DROP`, `GR.LINK`
//! and `GR.UNLINK` are emitted for a statement an author wrote and never for one the compiler imagined,
//! which is the boundary milestone 3 set, stated in code. `MEM.MEMBERS` is milestone 8's addition beside
//! `MEM.SCAN`: a statement's own root reads the whole unit, because the set some earlier declared read left
//! in scope is not the collection the statement named.
//!
//! # What a migration states, and what it does not do
//!
//! [`migrations`](ApplicationIr::migrations) are the definition's own account of how an *earlier* version of
//! itself becomes this one: which version it starts at and the renames that moved. They are held here for the
//! same reason bodies are — the meaning of stored bytes is part of the application, so it is compiled with it
//! and not configured beside it — and they are inert here for the same reason: the IR states the step, and the
//! [Lifecycle Engine](crate::lifecycle) is the only code that may act on it.
//!
//! A rename stores [`SymbolId`]s and no text, because by the time the IR exists every name has an identity. That
//! is what lets the rewrite work by identity alone and refuse a rename whose target this version does not
//! declare: the answer is already in the indexes, and a migration that had to re-resolve spelling would be a
//! second, weaker model of the same lookup.

use std::collections::HashMap;
use std::fmt::{self, Write};

use crate::definition::expression::Expr;
use crate::definition::migration::Migration;
use crate::definition::statement::Body;
use crate::identity::{AppVersion, Kind, ObjId, SymbolId, SymbolTable, canonical, fingerprint};
use crate::value::Type;

/// Reserved application-level symbol path prefix.
pub fn app_path(app: &str) -> String {
    format!("app.{app}")
}

/// Identity and declared version of the application as a whole.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppDecl {
    pub id: SymbolId,
    pub name: Box<str>,
    pub version: AppVersion,
}

/// A declared thing that carries a type: a unit property or a relation attribute.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PropertyIr {
    pub id: SymbolId,
    pub name: Box<str>,
    pub type_: Type,
    /// Absence is rejected on write unless a default exists.
    pub required: bool,
    /// A uniqueness rule is a claim about the live state graph: at most one live instance may hold a given
    /// value. The memory engine builds the structure the claim needs — [`Indexes::holders`] maps a field's value
    /// to the instances holding it — the checker refuses a rule no index could ever back
    /// ([`PROPERTY_UNIQUE_UNSUPPORTED`]), and the transaction engine enforces the rest: at commit it scans the
    /// whole working graph with [`Indexes::clash`](crate::memory::Indexes::clash) and refuses the write set under
    /// [`UAR056`](crate::diagnostic::code::TX_UNIQUE_CONFLICT) before a frame reaches the log. Enforcement is
    /// therefore at the boundary where state becomes durable rather than at the instruction that wrote one cell,
    /// because a duplicate needs two cells to exist and they can arrive in two different instructions.
    ///
    /// A relationship attribute may not carry this: an edge has no identity of its own, so unlinking would
    /// release the value as a side effect and the rule would have to be re-proved on every link rewrite. The
    /// checker refuses the declaration rather than letting a store hold a promise nothing keeps.
    ///
    /// [`Indexes::holders`]: crate::memory::Indexes::holders
    /// [`PROPERTY_UNIQUE_UNSUPPORTED`]: crate::diagnostic::code::PROPERTY_UNIQUE_UNSUPPORTED
    pub unique: bool,
    /// A default is a *literal*, not an expression. A computed starting value would need a
    /// scope (`this` does not exist yet during creation) and would silently become a second
    /// derivation; `derived` is the honest way to say "computed".
    pub default: Option<crate::value::Value>,
    /// Computed on read from declared inputs; never stored.
    pub derived: Option<Expr>,
    pub min: Option<crate::value::Value>,
    pub max: Option<crate::value::Value>,
    pub doc: Option<Box<str>>,
}

impl PropertyIr {
    pub fn is_derived(&self) -> bool {
        self.derived.is_some()
    }
}

/// An entity-like concept: a namespace of properties with its own instance identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnitIr {
    pub id: SymbolId,
    pub name: Box<str>,
    pub properties: Vec<PropertyIr>,
    /// Which property labels an instance. The renderer falls back to the instance id when
    /// this is absent, so a missing title degrades instead of breaking.
    pub title: Option<SymbolId>,
    pub doc: Option<Box<str>>,
}

impl UnitIr {
    pub fn property(&self, name: &str) -> Option<&PropertyIr> {
        self.properties.iter().find(|p| &*p.name == name)
    }

    pub fn property_by_id(&self, id: SymbolId) -> Option<&PropertyIr> {
        self.properties.iter().find(|p| p.id == id)
    }
}

/// How many instances may participate on each side.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cardinality {
    OneToOne,
    OneToMany,
    ManyToOne,
    ManyToMany,
}

impl Cardinality {
    pub fn from_str_name(text: &str) -> Option<Self> {
        Some(match text {
            "1:1" | "one_to_one" => Cardinality::OneToOne,
            "1:n" | "one_to_many" => Cardinality::OneToMany,
            "n:1" | "many_to_one" => Cardinality::ManyToOne,
            "n:n" | "many_to_many" => Cardinality::ManyToMany,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Cardinality::OneToOne => "1:1",
            Cardinality::OneToMany => "1:n",
            Cardinality::ManyToOne => "n:1",
            Cardinality::ManyToMany => "n:n",
        }
    }

    pub fn from_many(self) -> bool {
        matches!(self, Cardinality::ManyToOne | Cardinality::ManyToMany)
    }

    pub fn to_many(self) -> bool {
        matches!(self, Cardinality::OneToMany | Cardinality::ManyToMany)
    }
}

/// What happens to the far side when the near side is deleted.
///
/// This is deliberately explicit. The master architecture declares relationships but says
/// nothing about their lifecycle, and a relationship with no stated deletion rule silently
/// becomes either dangling state or an accidental cascade — the two most destructive failure
/// modes a data model can ship. UAR's default is `Restrict`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum OnDelete {
    /// Refuse the deletion while edges exist.
    #[default]
    Restrict,
    /// Delete the far-side instances too, transitively.
    ///
    /// Declared, not yet executed. An erase drops every edge touching the instance it removes — the
    /// graph may not keep an edge pointing at nothing — and the far side of a `cascade` edge survives
    /// that exactly as it survives a `detach`. Walking the chain needs the cycle proof the checker
    /// cannot yet give: it refuses one relation cascading in both directions ([`UAR214`]) but does not
    /// follow a cycle that spans two or more relations, so a deletion could chase itself forever.
    /// Until both halves land, `cascade` is a promise a definition makes and the runtime does not keep.
    ///
    /// [`UAR214`]: crate::diagnostic::code::RELATION_CASCADE_CYCLE
    Cascade,
    /// Keep the far side, drop the edge.
    Detach,
}

impl OnDelete {
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "restrict" => OnDelete::Restrict,
            "cascade" => OnDelete::Cascade,
            "detach" => OnDelete::Detach,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            OnDelete::Restrict => "restrict",
            OnDelete::Cascade => "cascade",
            OnDelete::Detach => "detach",
        }
    }
}

/// A named, attributed edge between two units.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelationIr {
    pub id: SymbolId,
    pub name: Box<str>,
    pub from: SymbolId,
    pub to: SymbolId,
    pub cardinality: Cardinality,
    /// Rule applied when a `from` instance is deleted.
    pub on_delete: OnDelete,
    /// Rule applied when a `to` instance is deleted.
    pub on_delete_inverse: OnDelete,
    pub attributes: Vec<PropertyIr>,
    pub doc: Option<Box<str>>,
}

impl RelationIr {
    pub fn attribute(&self, name: &str) -> Option<&PropertyIr> {
        self.attributes.iter().find(|a| &*a.name == name)
    }
}

/// A rule that must hold over the live state graph.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConstraintIr {
    pub id: SymbolId,
    pub name: Box<str>,
    /// The concept whose instances the rule quantifies over. `None` means an application-wide
    /// rule, which the execution engine evaluates only when its declared inputs change.
    pub on: Option<SymbolId>,
    pub expr: Expr,
    pub severity: Severity,
    pub message: Box<str>,
    /// Paths the rule reads, extracted once at construction. Milestone 6 turns these into
    /// invalidation edges; milestone 2 turns them into instruction inputs.
    pub reads: Vec<Box<str>>,
}

/// Whether a failed rule blocks a commit.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Severity {
    #[default]
    Error,
    Warning,
}

impl Severity {
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "error" => Severity::Error,
            "warn" | "warning" => Severity::Warning,
            _ => return None,
        })
    }
}

/// A grant of authority. Operations are reachable only through a capability.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapabilityIr {
    pub id: SymbolId,
    pub name: Box<str>,
    pub operations: Vec<SymbolId>,
    pub doc: Option<Box<str>>,
}

/// Whether an operation may change state.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Mode {
    /// Read-only. Never enters the transaction engine.
    Query,
    /// May mutate authoritative state, so it commits or aborts as a unit.
    #[default]
    Command,
}

/// An operation's declared footprint on the state graph.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Effect {
    Unit(SymbolId),
    Relation(SymbolId),
}

impl Effect {
    /// The concept the effect names, whatever its kind. Footprints are ordered and compared by this.
    pub fn symbol(self) -> SymbolId {
        match self {
            Effect::Unit(id) | Effect::Relation(id) => id,
        }
    }

    pub fn is_unit(self) -> bool {
        matches!(self, Effect::Unit(_))
    }

    pub fn is_relation(self) -> bool {
        matches!(self, Effect::Relation(_))
    }
}

/// One declared argument or result of an operation.
///
/// The bounds are carried here for the same reason they are carried on a property: an argument's `min` is a
/// fact the author declared, and `SEM.MATCH` is the instruction that enforces it. A surface key that the IR
/// dropped would be a limit that reads as declared and is in fact nothing but documentation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldIr {
    pub id: SymbolId,
    pub name: Box<str>,
    pub type_: Type,
    pub required: bool,
    pub min: Option<crate::value::Value>,
    pub max: Option<crate::value::Value>,
    pub doc: Option<Box<str>>,
}

/// A named, typed, guarded, footprint-declared transformation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OperationIr {
    pub id: SymbolId,
    pub name: Box<str>,
    pub mode: Mode,
    pub inputs: Vec<FieldIr>,
    pub outputs: Vec<FieldIr>,
    /// Everything the body is permitted to read. Exceeding this at lowering time is a
    /// compiler error, which is what keeps the dependency engine sound.
    pub reads: Vec<Effect>,
    /// Everything the body is permitted to write. This is the transaction's write-set
    /// declaration, checked against the journal at commit.
    pub writes: Vec<Effect>,
    pub requires: Option<SymbolId>,
    pub precondition: Option<Expr>,
    /// What the operation does, statement by statement. Empty means the author wrote no body, which the
    /// [image](crate::compiler::image) must not repair by guessing one: a signature describes what a call may
    /// touch, and only a body says what it touches for.
    pub body: Body,
    /// Replaying the same call must not duplicate an effect. Requires an idempotency key
    /// supplied by the caller, which the transaction engine will store.
    pub idempotent: bool,
    pub doc: Option<Box<str>>,
}

/// The kind of a generated experience element.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ViewKind {
    #[default]
    List,
    Detail,
    Form,
}

impl ViewKind {
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "list" => ViewKind::List,
            "detail" => ViewKind::Detail,
            "form" => ViewKind::Form,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ViewKind::List => "list",
            ViewKind::Detail => "detail",
            ViewKind::Form => "form",
        }
    }
}

/// What an experience element renders.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ElementKind {
    Heading,
    Field,
    Table,
    Button,
    Status,
}

impl ElementKind {
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "heading" => ElementKind::Heading,
            "field" => ElementKind::Field,
            "table" => ElementKind::Table,
            "button" => ElementKind::Button,
            "status" => ElementKind::Status,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ElementKind::Heading => "heading",
            ElementKind::Field => "field",
            ElementKind::Table => "table",
            ElementKind::Button => "button",
            ElementKind::Status => "status",
        }
    }
}

/// One node of a generated UI tree. It has a [`SymbolId`] like everything else, which is how
/// a change to one property updates one element instead of re-rendering a screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ElementIr {
    pub id: SymbolId,
    pub kind: ElementKind,
    pub label: Option<Box<str>>,
    pub bind: Option<Expr>,
    /// A writable element may only bind to a stored, non-derived property.
    pub writable: bool,
    /// For a button: the operation it invokes. Interactions never write state directly.
    pub operation: Option<SymbolId>,
}

impl ElementIr {
    /// The name this element goes by when it is shown or reported: the label it declared, or the last part of
    /// its identity path when it declared none. Stated on the declaration rather than in the engine that prints
    /// it, because two engines that each invent a fallback end up naming one element two ways in one report.
    pub fn display(&self, path: &str) -> String {
        match &self.label {
            Some(label) => label.to_string(),
            None => path.rsplit('.').next().unwrap_or(path).to_string(),
        }
    }
}

/// A declared presentation of one unit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewIr {
    pub id: SymbolId,
    pub name: Box<str>,
    pub unit: SymbolId,
    pub kind: ViewKind,
    pub elements: Vec<ElementIr>,
    pub doc: Option<Box<str>>,
}

/// A compiled application definition.
#[derive(Clone, Debug)]
pub struct ApplicationIr {
    pub app: AppDecl,
    pub identity_scheme: u32,
    pub format: Box<str>,
    pub symbols: SymbolTable,
    /// Canonical order: sorted by name, so dumps and derived artifacts are reproducible.
    pub units: Vec<UnitIr>,
    pub relations: Vec<RelationIr>,
    pub constraints: Vec<ConstraintIr>,
    pub capabilities: Vec<CapabilityIr>,
    pub operations: Vec<OperationIr>,
    pub views: Vec<ViewIr>,
    /// Declared steps from earlier schema versions, in `from`-then-`to` order. A definition that declares none
    /// can have its state carried by nothing, which is what a version mismatch refuses with today.
    pub migrations: Vec<Migration>,
    indexes: Indexes,
}

/// Resolution tables built once at construction. Kept private so nothing can mutate the IR
/// without rebuilding them, which is what makes "resolved identity" a guarantee rather than a
/// convention. Values are positions in the canonical vectors, so iteration order of the IR
/// never depends on hash order.
#[derive(Clone, Debug, Default)]
struct Indexes {
    units: HashMap<SymbolId, usize>,
    relations: HashMap<SymbolId, usize>,
    operations: HashMap<SymbolId, usize>,
    capabilities: HashMap<SymbolId, usize>,
    views: HashMap<SymbolId, usize>,
    constraints: HashMap<SymbolId, usize>,
    /// Property and attribute identity to its declaration site, so that a state key can be
    /// traced back to the unit or relation that declared it without a second search.
    fields: HashMap<SymbolId, FieldOwner>,
    /// Element identity to its declaration site, for the same reason: an element is named by a later
    /// engine — the dependency graph narrows a repaint to it, the experience engine lays it out — and
    /// neither may have to guess which view it belonged to.
    elements: HashMap<SymbolId, (usize, usize)>,
}

/// Where a property or attribute was declared.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FieldOwner {
    /// (index into [`ApplicationIr::units`], index into that unit's properties).
    Unit(usize, usize),
    /// (index into [`ApplicationIr::relations`], index into that relation's attributes).
    Relation(usize, usize),
}

impl ApplicationIr {
    pub fn new(app: AppDecl, symbols: SymbolTable, body: IrBody) -> Self {
        let mut indexes = Indexes::default();
        for (i, unit) in body.units.iter().enumerate() {
            indexes.units.insert(unit.id, i);
            for (j, prop) in unit.properties.iter().enumerate() {
                indexes.fields.insert(prop.id, FieldOwner::Unit(i, j));
            }
        }
        for (i, relation) in body.relations.iter().enumerate() {
            indexes.relations.insert(relation.id, i);
            for (j, attr) in relation.attributes.iter().enumerate() {
                indexes.fields.insert(attr.id, FieldOwner::Relation(i, j));
            }
        }
        for (i, item) in body.constraints.iter().enumerate() {
            indexes.constraints.insert(item.id, i);
        }
        for (i, item) in body.capabilities.iter().enumerate() {
            indexes.capabilities.insert(item.id, i);
        }
        for (i, item) in body.operations.iter().enumerate() {
            indexes.operations.insert(item.id, i);
        }
        for (i, item) in body.views.iter().enumerate() {
            indexes.views.insert(item.id, i);
            for (j, element) in item.elements.iter().enumerate() {
                indexes.elements.insert(element.id, (i, j));
            }
        }
        ApplicationIr {
            app,
            identity_scheme: crate::identity::IDENTITY_SCHEME,
            format: crate::IR_FORMAT.to_string().into_boxed_str(),
            symbols,
            units: body.units,
            relations: body.relations,
            constraints: body.constraints,
            capabilities: body.capabilities,
            operations: body.operations,
            views: body.views,
            migrations: body.migrations,
            indexes,
        }
    }

    pub fn symbol_path(&self, id: SymbolId) -> &str {
        self.symbols.path(id).unwrap_or("<uninterned symbol>")
    }

    pub fn unit(&self, id: SymbolId) -> Option<&UnitIr> {
        self.indexes.units.get(&id).and_then(|i| self.units.get(*i))
    }

    pub fn unit_by_name(&self, name: &str) -> Option<&UnitIr> {
        self.units.iter().find(|u| &*u.name == name)
    }

    pub fn relation(&self, id: SymbolId) -> Option<&RelationIr> {
        self.indexes
            .relations
            .get(&id)
            .and_then(|i| self.relations.get(*i))
    }

    pub fn relation_by_name(&self, name: &str) -> Option<&RelationIr> {
        self.relations.iter().find(|r| &*r.name == name)
    }

    pub fn operation(&self, id: SymbolId) -> Option<&OperationIr> {
        self.indexes
            .operations
            .get(&id)
            .and_then(|i| self.operations.get(*i))
    }

    pub fn operation_by_name(&self, name: &str) -> Option<&OperationIr> {
        self.operations.iter().find(|o| &*o.name == name)
    }

    pub fn capability(&self, id: SymbolId) -> Option<&CapabilityIr> {
        self.indexes
            .capabilities
            .get(&id)
            .and_then(|i| self.capabilities.get(*i))
    }

    pub fn view(&self, id: SymbolId) -> Option<&ViewIr> {
        self.indexes.views.get(&id).and_then(|i| self.views.get(*i))
    }

    pub fn view_by_name(&self, name: &str) -> Option<&ViewIr> {
        self.views.iter().find(|v| &*v.name == name)
    }

    /// The view and element an experience element identity was declared as.
    pub fn element(&self, id: SymbolId) -> Option<(&ViewIr, &ElementIr)> {
        let (view, element) = *self.indexes.elements.get(&id)?;
        let view = self.views.get(view)?;
        Some((view, view.elements.get(element)?))
    }

    /// Which unit an element presents rows of, if it presents rows at all.
    ///
    /// One rule, stated once, for every engine that has to ask: a button invokes an operation and a heading
    /// carries a label, so neither stands on rows — and an element with no binding cannot answer one per row
    /// whatever its kind says. Anything naming rows presents the rows of the view that declared it.
    pub fn element_unit(&self, id: SymbolId) -> Option<SymbolId> {
        let (view, element) = self.element(id)?;
        match element.kind {
            ElementKind::Button => None,
            _ if element.bind.is_none() => None,
            _ => Some(view.unit),
        }
    }

    /// Every property and attribute in the application, by identity.
    pub fn field(&self, id: SymbolId) -> Option<&PropertyIr> {
        match self.indexes.fields.get(&id)? {
            FieldOwner::Unit(i, j) => self.units.get(*i)?.properties.get(*j),
            FieldOwner::Relation(i, j) => self.relations.get(*i)?.attributes.get(*j),
        }
    }

    /// The declaration that owns a property or attribute identity.
    pub fn field_owner(&self, id: SymbolId) -> Option<FieldOwner> {
        self.indexes.fields.get(&id).copied()
    }

    pub fn constraint(&self, id: SymbolId) -> Option<&ConstraintIr> {
        self.indexes
            .constraints
            .get(&id)
            .and_then(|i| self.constraints.get(*i))
    }

    /// Whether this version declares `id` as a concept of `kind`.
    ///
    /// Asked twice about one rename, from two modules: the [checker](crate::compiler::check) wants to know that a
    /// rename's *target* exists, and the [alias table](crate::lifecycle::alias) wants to know that its *source*
    /// survived into the version it renames into. Both are the same question about the same indexes, so it is
    /// stated once here — two engines each walking a declaration list would eventually disagree about whether a
    /// name was declared, and that disagreement is a state moved onto a concept nobody declared.
    pub fn declares(&self, kind: Kind, id: SymbolId) -> bool {
        match kind {
            Kind::Unit => self.unit(id).is_some(),
            Kind::Relation => self.relation(id).is_some(),
            Kind::Property | Kind::Attribute => self.field(id).is_some(),
            Kind::View => self.view(id).is_some(),
            Kind::Element => self.element(id).is_some(),
            // A rename is only ever resolved to one of the kinds above (`compiler::lower` refuses to guess a
            // sixth), so nothing asks this about an operation, a constraint or a body's own name.
            _ => false,
        }
    }

    /// Relations that mention a unit on either side. Used to find what must be revalidated
    /// when a unit changes, and what blocks its deletion.
    pub fn relations_of(&self, unit: SymbolId) -> Vec<&RelationIr> {
        self.relations
            .iter()
            .filter(|r| r.from == unit || r.to == unit)
            .collect()
    }

    /// Constraints attached to a unit or relation.
    pub fn constraints_on(&self, id: SymbolId) -> Vec<&ConstraintIr> {
        self.constraints
            .iter()
            .filter(|c| c.on == Some(id))
            .collect()
    }

    /// Capabilities that grant an operation. Kept as a query rather than a field so that the
    /// relationship stays one-directional in storage and derived on demand.
    pub fn capabilities_granting(&self, operation: SymbolId) -> Vec<&CapabilityIr> {
        self.capabilities
            .iter()
            .filter(|c| c.operations.contains(&operation))
            .collect()
    }

    /// The step this definition declares for carrying a store from `from` to `to`.
    ///
    /// One lookup rather than a scan each caller writes, because a migration is the decision that must not be
    /// reasoned about twice: two engines each choosing which step applies are two models of one declaration,
    /// and the store can only be migrated once.
    pub fn migration(&self, from: AppVersion, to: AppVersion) -> Option<&Migration> {
        self.migrations.iter().find(|step| step.reaches(from, to))
    }

    pub fn counts(&self) -> IrCounts {
        IrCounts {
            units: self.units.len(),
            properties: self.units.iter().map(|u| u.properties.len()).sum(),
            relations: self.relations.len(),
            attributes: self.relations.iter().map(|r| r.attributes.len()).sum(),
            constraints: self.constraints.len(),
            capabilities: self.capabilities.len(),
            operations: self.operations.len(),
            views: self.views.len(),
            elements: self.views.iter().map(|v| v.elements.len()).sum(),
            symbols: self.symbols.len(),
        }
    }

    /// Canonical text dump. This is the observable proof of milestone 1: one document, in,
    /// and a stable identity for every concept out.
    ///
    /// Milestone 8 added the operation bodies, and the reason it had to is worth keeping in one sentence: this
    /// text is what a state's [`definition`](crate::memory::StoreHeader::definition) fingerprint is taken over, so
    /// whatever the dump leaves out is something a store can never be warned about. Migrations are in it for the
    /// same reason, and printed only when declared — a section that appears for every application would report
    /// every existing store as logic-changed because of a field its definition never mentioned.
    pub fn dump(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "{} application {} version {} (identity scheme {})",
            self.format,
            self.symbol_path(self.app.id),
            self.app.version,
            self.identity_scheme
        );
        for unit in &self.units {
            let _ = write!(out, "\nunit {}  {}\n", self.symbol_path(unit.id), unit.name);
            if let Some(title) = unit.title {
                let _ = writeln!(out, "  title -> {}", self.symbol_path(title));
            }
            for prop in &self.properties_dump_order(unit) {
                let mut flags = Vec::new();
                if prop.required {
                    flags.push("required");
                }
                if prop.unique {
                    flags.push("unique");
                }
                if prop.is_derived() {
                    flags.push("derived");
                }
                let _ = writeln!(
                    out,
                    "  prop {} {} [{}]",
                    self.symbol_path(prop.id),
                    prop.type_.label(),
                    flags.join(",")
                );
                if let Some(default) = &prop.default {
                    let _ = writeln!(out, "    default = {default}");
                }
                if let Some(derived) = &prop.derived {
                    let _ = writeln!(out, "    derived = {derived}");
                }
            }
        }
        for relation in &self.relations {
            let _ = writeln!(
                out,
                "\nrel {}  {} {} {} ({}, on_delete {}/{})",
                self.symbol_path(relation.id),
                relation.name,
                self.symbol_path(relation.from),
                self.symbol_path(relation.to),
                relation.cardinality.as_str(),
                relation.on_delete.as_str(),
                relation.on_delete_inverse.as_str()
            );
            for attr in &relation.attributes {
                let _ = writeln!(
                    out,
                    "  attr {} {}",
                    self.symbol_path(attr.id),
                    attr.type_.label()
                );
            }
        }
        for constraint in &self.constraints {
            let _ = writeln!(
                out,
                "\nconstraint {} {} on {} : {}  reads={}",
                self.symbol_path(constraint.id),
                constraint.name,
                constraint
                    .on
                    .map(|id| self.symbol_path(id).to_string())
                    .unwrap_or_else(|| "<app>".to_string()),
                constraint.expr,
                constraint
                    .reads
                    .iter()
                    .map(|r| &**r)
                    .collect::<Vec<_>>()
                    .join("|")
            );
        }
        for operation in &self.operations {
            let _ = writeln!(
                out,
                "\nop {} {} ({})",
                self.symbol_path(operation.id),
                operation.name,
                match operation.mode {
                    Mode::Query => "query",
                    Mode::Command => "command",
                }
            );
            for field in &operation.inputs {
                let _ = writeln!(
                    out,
                    "  in {} {}{}",
                    self.symbol_path(field.id),
                    field.type_.label(),
                    if field.required { " required" } else { "" }
                );
            }
            for field in &operation.outputs {
                let _ = writeln!(
                    out,
                    "  out {} {}",
                    self.symbol_path(field.id),
                    field.type_.label()
                );
            }
            let _ = writeln!(
                out,
                "  requires {}",
                operation
                    .requires
                    .map(|id| self.symbol_path(id).to_string())
                    .unwrap_or_else(|| "<none>".to_string())
            );
            if operation.idempotent {
                // Printed as a line rather than folded into the mode, because it is a promise about what a
                // repeated call does and not a fourth kind of operation.
                let _ = writeln!(out, "  idempotent");
            }
            let _ = writeln!(
                out,
                "  writes {}",
                operation
                    .writes
                    .iter()
                    .map(|e| self.effect_path(*e))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            // The body, statement per line, in the order written. Milestone 8 put behaviour in the IR, and a
            // dump that stopped at the signature would be blind to the half of the definition that decides what
            // a call does — which is exactly the half a state outlives when an author edits it.
            if operation.body.is_empty() {
                let _ = writeln!(out, "  body -");
            } else {
                let _ = writeln!(out, "  body");
                for line in operation.body.to_string().lines() {
                    let _ = writeln!(out, "    {line}");
                }
            }
        }
        for capability in &self.capabilities {
            let _ = writeln!(
                out,
                "\ncap {} {} grants [{}]",
                self.symbol_path(capability.id),
                capability.name,
                capability
                    .operations
                    .iter()
                    .map(|id| self.symbol_path(*id))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        for view in &self.views {
            let _ = writeln!(
                out,
                "\nview {} {} on {} ({})",
                self.symbol_path(view.id),
                view.name,
                self.symbol_path(view.unit),
                view.kind.as_str()
            );
            for element in &view.elements {
                let _ = writeln!(
                    out,
                    "  {} {} bind={}{}",
                    element.kind.as_str(),
                    self.symbol_path(element.id),
                    element
                        .bind
                        .as_ref()
                        .map(|e| e.to_string())
                        .unwrap_or_else(|| "-".into()),
                    element
                        .operation
                        .map(|id| format!(" invoke={}", self.symbol_path(id)))
                        .unwrap_or_default()
                );
            }
        }
        // Declared migrations last, because they are the only section that speaks about a version other than
        // this one. A store's report reads them as the list of steps that may be walked into it, and an author
        // diffing two dumps sees the rename pairs in the same canonical path form the rest of the dump uses.
        for step in &self.migrations {
            let _ = writeln!(out, "\nmigrate {} -> {}", step.from, step.to);
            for rename in &step.renames {
                let _ = writeln!(
                    out,
                    "  rename {} {} -> {}",
                    rename.kind.as_str(),
                    self.symbol_path(rename.from),
                    self.symbol_path(rename.to)
                );
            }
        }
        out
    }

    /// Declaration order is alphabetical by construction, but a dump groups the derived
    /// properties last so a reader sees stored state first.
    fn properties_dump_order<'a>(&self, unit: &'a UnitIr) -> Vec<&'a PropertyIr> {
        let mut stored: Vec<&PropertyIr> =
            unit.properties.iter().filter(|p| !p.is_derived()).collect();
        let mut derived: Vec<&PropertyIr> =
            unit.properties.iter().filter(|p| p.is_derived()).collect();
        stored.sort_by_key(|p| &*p.name);
        derived.sort_by_key(|p| &*p.name);
        stored.extend(derived);
        stored
    }

    pub fn effect_path(&self, effect: Effect) -> String {
        match effect {
            Effect::Unit(id) | Effect::Relation(id) => self.symbol_path(id).to_string(),
        }
    }

    /// Identity of a freshly created instance of `unit`, given a sequence from the memory
    /// engine. Lives here so that state creation and definition share one code path.
    pub fn instance_id(&self, unit: SymbolId, seq: u64) -> ObjId {
        ObjId::new(unit, seq)
    }

    /// Fingerprint of a canonical path without interning it. Used by tooling and tests.
    pub fn peek(&self, path: &str) -> SymbolId {
        fingerprint(path)
    }

    /// Build the canonical path for a concept owned by this application.
    pub fn canon(&self, kind: Kind, name: &str) -> String {
        canonical(&self.app.name, kind, name)
    }
}

/// Everything an [`ApplicationIr`] is assembled from.
#[derive(Clone, Debug, Default)]
pub struct IrBody {
    pub units: Vec<UnitIr>,
    pub relations: Vec<RelationIr>,
    pub constraints: Vec<ConstraintIr>,
    pub capabilities: Vec<CapabilityIr>,
    pub operations: Vec<OperationIr>,
    pub views: Vec<ViewIr>,
    pub migrations: Vec<Migration>,
}

/// Size report, also used by tests to assert the IR is populated as intended.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct IrCounts {
    pub units: usize,
    pub properties: usize,
    pub relations: usize,
    pub attributes: usize,
    pub constraints: usize,
    pub capabilities: usize,
    pub operations: usize,
    pub views: usize,
    pub elements: usize,
    pub symbols: usize,
}

impl fmt::Display for IrCounts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} units / {} properties / {} relations / {} attributes / {} constraints / {} operations / {} capabilities / {} views / {} elements / {} symbols",
            self.units,
            self.properties,
            self.relations,
            self.attributes,
            self.constraints,
            self.operations,
            self.capabilities,
            self.views,
            self.elements,
            self.symbols
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::definition::migration::Rename;
    use crate::identity::AppVersion;

    fn empty_app() -> ApplicationIr {
        let mut symbols = SymbolTable::new();
        let id = symbols.intern(&app_path("demo")).unwrap();
        ApplicationIr::new(
            AppDecl {
                id,
                name: "demo".to_string().into_boxed_str(),
                version: AppVersion {
                    major: 1,
                    minor: 0,
                    patch: 0,
                },
            },
            symbols,
            IrBody::default(),
        )
    }

    /// An IR for `demo` at `version`, carrying `body` alongside the identities it names.
    ///
    /// The table is passed in rather than built here because a declaration list and the symbols it references are
    /// one artifact: `dump` prints the path beside every identity, and an identity that was never interned has no
    /// path to print.
    fn app_at(version: AppVersion, mut symbols: SymbolTable, body: IrBody) -> ApplicationIr {
        let id = symbols.intern(&app_path("demo")).unwrap();
        ApplicationIr::new(
            AppDecl {
                id,
                name: "demo".to_string().into_boxed_str(),
                version,
            },
            symbols,
            body,
        )
    }

    #[test]
    fn canonical_paths_carry_kind_so_names_do_not_collide() {
        let ir = empty_app();
        assert_eq!(ir.canon(Kind::Unit, "count"), "demo.unit.count");
        assert_ne!(
            fingerprint(&ir.canon(Kind::Unit, "count")),
            fingerprint(&ir.canon(Kind::Relation, "count"))
        );
    }

    #[test]
    fn lookups_agree_with_iteration() {
        let mut symbols = SymbolTable::new();
        let app = symbols.intern(&app_path("demo")).unwrap();
        let unit_id = symbols.intern("demo.unit.product").unwrap();
        let prop_id = symbols.intern("demo.prop.product.sku").unwrap();
        let unit = UnitIr {
            id: unit_id,
            name: "product".to_string().into_boxed_str(),
            properties: vec![PropertyIr {
                id: prop_id,
                name: "sku".to_string().into_boxed_str(),
                type_: Type::Text { max: Some(16) },
                required: true,
                unique: true,
                default: None,
                derived: None,
                min: None,
                max: None,
                doc: None,
            }],
            title: None,
            doc: None,
        };
        let ir = ApplicationIr::new(
            AppDecl {
                id: app,
                name: "demo".to_string().into_boxed_str(),
                version: AppVersion {
                    major: 1,
                    minor: 0,
                    patch: 0,
                },
            },
            symbols,
            IrBody {
                units: vec![unit],
                ..IrBody::default()
            },
        );
        assert_eq!(ir.unit(unit_id).map(|u| &*u.name), Some("product"));
        assert_eq!(ir.unit_by_name("product").map(|u| u.id), Some(unit_id));
        assert_eq!(ir.field(prop_id).map(|f| &*f.name), Some("sku"));
        assert_eq!(ir.symbol_path(prop_id), "demo.prop.product.sku");
        assert_eq!(ir.counts().properties, 1);
        // An identity from a different application resolves to nothing rather than a guess.
        assert!(ir.unit(fingerprint("other.unit.product")).is_none());
    }

    #[test]
    fn dump_is_reproducible() {
        let a = empty_app().dump();
        let b = empty_app().dump();
        assert_eq!(a, b);
        assert!(a.contains("app.demo"));
        assert!(a.contains("identity scheme 1"));
    }

    #[test]
    fn a_declared_step_is_askable_and_dumped_an_absent_one_is_not() {
        let at = |minor: u32| AppVersion {
            major: 1,
            minor,
            patch: 0,
        };
        // Nothing declared: the dump keeps the shape it had before this field existed, which is what stops every
        // store written before 8E from being reported as logic-changed by a section it never mentioned.
        let quiet = empty_app();
        assert!(!quiet.dump().contains("migrate"), "{}", quiet.dump());
        assert!(quiet.migration(at(0), at(1)).is_none());

        let mut symbols = SymbolTable::new();
        // Interned exactly the way lowering interns a rename's two sides, so that the dump has a path to print
        // beside each identity rather than the placeholder an unknown symbol gets.
        let stock = symbols
            .intern(&canonical("demo", Kind::Property, "product.stock"))
            .unwrap();
        let carried = symbols
            .intern(&canonical("demo", Kind::Property, "product.stock_on_hand"))
            .unwrap();
        let mut body = IrBody::default();
        body.migrations.push(Migration {
            from: at(0),
            to: at(1),
            renames: vec![Rename {
                kind: Kind::Property,
                from: stock,
                to: carried,
            }],
        });
        let moved = app_at(at(1), symbols, body);
        let dump = moved.dump();
        assert!(dump.contains("migrate 1.0.0 -> 1.1.0"), "{dump}");
        assert!(
            dump.contains("rename prop demo.prop.product.stock -> demo.prop.product.stock_on_hand"),
            "{dump}"
        );
        // The lookup is by the exact pair: a step is one edge of a chain and never a shortcut across two.
        assert_eq!(moved.migration(at(0), at(1)).map(|s| s.to), Some(at(1)));
        assert!(moved.migration(at(0), at(2)).is_none());
        assert!(moved.migration(at(1), at(1)).is_none());
    }
}
