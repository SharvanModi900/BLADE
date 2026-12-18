//! The dependency engine, measured against `examples/shop.uar` — a definition with aggregations across
//! relations, derived values that other derived values read, and rules over edge attributes. A graph that is
//! correct on a flat model and wrong on that shape is not correct.
//!
//! # Milestone 2: the static graph
//!
//! Three properties are asserted by name, because they are the three ways an invalidation engine
//! fails quietly in production:
//!
//! * **producers before consumers** — a recompute sequence that violates this reads a stale input and
//!   reports the result as current;
//! * **the closure, not the neighbourhood** — reachability must continue *through* a derivation, since
//!   a derived field is itself a source someone else reads;
//! * **a field write is not a membership change** — conflating them recomputes work no write caused and
//!   misses work an added instance did cause.
//!
//! # Milestone 6: the same graph, incrementally, at instance granularity
//!
//! The second half drives that graph against a real [`Store`] and a real [`Runtime`], and every scenario
//! counts something rather than reading a report back: how many answers a call recomputed, how many it was
//! served, how many entries a settle dropped. The claims it pins are the ones the milestone was for —
//!
//! * recomputation follows the **write** set and not the read set, so a call that reads a thousand rows and
//!   moves one rebuilds one;
//! * a set-shaped change is resolved to instances **through the index** rather than by walking every row, and
//!   a reach that could only be swept reports itself as one;
//! * a cached answer is served only while every fact behind it still reads the same, and is refused rather
//!   than healed when the two disagree;
//! * nothing derived survives an open, a refusal or a rollback, because none of them moved a fact;
//! * and since milestone 7 the walk carries a second projection of itself: a binding a write reaches arrives as a
//!   paint beside its entries, costs no budget, and a plan that emits no repaint for it is refused as unlisted
//!   rather than believed.
//!
//! The five `UAR06x` codes are produced by these scenarios and by nothing else here, which the last test
//! audits in both directions.
//!
//! [`Store`]: uar::memory::Store
//! [`Runtime`]: uar::execution::Runtime

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use uar::compiler::image::{Instr, Op};
use uar::definition::ir::{ApplicationIr, Effect};
use uar::dependency::{
    Answer, Basis, Change, Delta, Entry, Error, Footprint, Held, Kind, Observer, Part, Reach,
    Refusal, Schedule, Source, Subjects, Via,
};
use uar::diagnostic::{Loc, Severity, code};
use uar::execution::{
    Caller, Engine, Focus, Host, Kind as ExecKind, Limits, Outcome, Request, Runtime, Trace, Trap,
};
use uar::identity::{ObjId, SymbolId};
use uar::memory::{Durability, Region, Schema, Store, StoreHeader};
use uar::transaction::{Failure, Kind as TxKind, Transaction};
use uar::value::{Timestamp, Value};

/// shop, compiled. Panics with the diagnostics if the example stops compiling, which is the earliest
/// possible signal that a change broke the acceptance case.
fn shop() -> (ApplicationIr, uar::compiler::image::ExecutionImage) {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/examples/shop.uar");
    let source = std::fs::read_to_string(path).expect("the shop example ships with the crate");
    let outcome = uar::pipeline(&source);
    assert!(
        !outcome.diagnostics.has_errors(),
        "shop must compile: {:?}",
        outcome.diagnostics.items()
    );
    let artifact = outcome
        .artifact
        .expect("an accepted definition produces an artifact");
    (artifact.ir, artifact.image)
}

fn symbol(ir: &ApplicationIr, path: &str) -> SymbolId {
    ir.symbols
        .lookup(path)
        .unwrap_or_else(|| panic!("'{path}' is not a concept in shop.uar"))
}

/// One property's value. Written by hand, aggregated over a relation, or produced by a derivation —
/// all three are the same kind of source, which is what lets an aggregation depend on a derived total.
fn field(ir: &ApplicationIr, path: &str) -> Source {
    Source::Field(symbol(ir, path))
}

fn members(ir: &ApplicationIr, path: &str) -> Source {
    Source::Members(symbol(ir, path))
}

fn links(ir: &ApplicationIr, path: &str) -> Source {
    Source::Links(symbol(ir, path))
}

fn derived(ir: &ApplicationIr, path: &str) -> Observer {
    let id = symbol(ir, path);
    let property = ir.field(id).expect("a derived source is a declared field");
    assert!(property.is_derived(), "'{path}' is not derived");
    Observer::Derived(id)
}

fn constraint(ir: &ApplicationIr, name: &str) -> Observer {
    let path = format!("shop.constraint.{name}");
    Observer::Constraint(symbol(ir, &path))
}

fn binding(ir: &ApplicationIr, name: &str) -> Observer {
    let path = format!("shop.element.{name}");
    Observer::Element(symbol(ir, &path))
}

#[test]
fn every_declaration_that_recomputes_becomes_a_node() {
    let (ir, image) = shop();
    let graph = &image.graph;
    // Four derived fields, five constraints, five bindings — the count the surface format declares,
    // so a node silently missing from the graph is visible as a wrong number rather than as a gap
    // nobody notices until a value goes stale.
    assert_eq!(graph.len(), 14, "{:?}", graph.nodes());
    assert_eq!(graph.nodes().len(), graph.order().len());
    assert!(graph.cycles().is_empty(), "shop must be orderable");
    assert_eq!(ir.units.len(), 4);
}

#[test]
fn recompute_order_puts_every_producer_before_the_consumers_that_wait_for_it() {
    let (ir, image) = shop();
    let graph = &image.graph;
    let at = |observer: Observer| {
        graph
            .order()
            .iter()
            .position(|node| *node == observer)
            .unwrap_or_else(|| panic!("{} is not in the recompute order", observer.role()))
    };
    // `purchase.total` aggregates `line.total`, and `customer.spent` aggregates `purchase.total`: the
    // only chain in shop three levels deep from a hand-written number.
    assert!(
        at(derived(&ir, "shop.prop.line.total")) < at(derived(&ir, "shop.prop.purchase.total")),
        "an aggregation must run after the line it sums"
    );
    assert!(
        at(derived(&ir, "shop.prop.purchase.total")) < at(derived(&ir, "shop.prop.customer.spent")),
        "a customer's spend must be summed after each purchase total exists"
    );
    assert!(
        at(derived(&ir, "shop.prop.purchase.total")) < at(constraint(&ir, "purchase_is_paid")),
        "the payment rule compares against a total, so it cannot run before it"
    );
    assert!(
        at(derived(&ir, "shop.prop.product.available")) < at(binding(&ir, "counter.availability")),
        "a binding shows a derived value, so it is re-rendered after that value is rebuilt"
    );
    // And a node never waits for anything it does not read.
    assert_eq!(
        graph.waits_for(derived(&ir, "shop.prop.product.available")),
        [],
        "`stock - reserved` reads two stored fields, so it waits for nobody"
    );
    assert_eq!(
        graph.waits_for(derived(&ir, "shop.prop.purchase.total")),
        [derived(&ir, "shop.prop.line.total")]
    );
}

#[test]
fn depth_counts_derivation_levels_rather_than_expression_size() {
    let (ir, image) = shop();
    let graph = &image.graph;
    // Depth is how far a node sits from state an author wrote down, so it bounds the work a write
    // causes. `stock - reserved` is one subtraction of two stored fields: level zero.
    assert_eq!(
        graph.depth(derived(&ir, "shop.prop.product.available")),
        Some(0)
    );
    assert_eq!(graph.depth(derived(&ir, "shop.prop.line.total")), Some(0));
    assert_eq!(
        graph.depth(derived(&ir, "shop.prop.purchase.total")),
        Some(1),
        "it waits for one derivation"
    );
    assert_eq!(
        graph.depth(derived(&ir, "shop.prop.customer.spent")),
        Some(2),
        "and for nothing deeper than the purchase total"
    );
    assert_eq!(graph.depth(constraint(&ir, "purchase_is_paid")), Some(2));
    assert_eq!(graph.depth(binding(&ir, "counter.grid")), Some(0));
}

#[test]
fn the_reads_a_derivation_declares_are_the_reads_the_checker_proved() {
    let (ir, image) = shop();
    let graph = &image.graph;
    // This is the one-resolver rule made testable: the graph's edges are the checker's resolutions, so a
    // derivation reads exactly the paths its text names — no more, and none navigated to by guessing
    // which relation the author meant.
    assert_reads(
        &ir,
        graph,
        derived(&ir, "shop.prop.product.available"),
        &[
            field(&ir, "shop.prop.product.stock"),
            field(&ir, "shop.prop.product.reserved"),
        ],
        "`stock - reserved` reads two stored fields of the same product",
    );
    assert_reads(
        &ir,
        graph,
        derived(&ir, "shop.prop.customer.spent"),
        &[
            field(&ir, "shop.prop.purchase.total"),
            members(&ir, "shop.unit.purchase"),
            links(&ir, "shop.rel.bought"),
        ],
        // An aggregation over a relation reads the edges, the members and the field — three sources from
        // one written path, which is precisely what a name-based re-resolution would get wrong.
        "one written path, three kinds of change",
    );
    assert_reads(
        &ir,
        graph,
        constraint(&ir, "wish_rank_is_within_ten"),
        &[field(&ir, "shop.attr.wishlist.added_rank")],
        // A rule over an edge attribute reads the attribute, not either endpoint.
        "the rule is on the edge, so the edge is what it reads",
    );
}

/// Asserts what one node reads. Compared as a set first, because content is what the declaration means,
/// then checked for the graph's own sorted order, because that is what makes a dump reproducible. Pinning
/// the sequence itself in each case would have the test assert an implementation detail instead of shop.
fn assert_reads(
    ir: &ApplicationIr,
    graph: &uar::dependency::DependencyGraph,
    observer: Observer,
    expected: &[Source],
    because: &str,
) {
    let mut want = expected.to_vec();
    want.sort();
    let got = graph.reads(observer);
    assert_eq!(
        got,
        &want[..],
        "{} — {because}",
        ir.symbol_path(observer.symbol())
    );
    assert!(
        got.windows(2).all(|pair| pair[0] <= pair[1]),
        "sources are stored sorted, and never come out of a hash map"
    );
}

#[test]
fn a_field_write_and_a_membership_change_trigger_different_work() {
    let (ir, image) = shop();
    let graph = &image.graph;
    // Writing stock changes a value. Adding a product changes which values exist. A model that kept one
    // "depends on product" edge could not tell these apart, and would either recompute the table grid
    // on every keystroke or miss the new row entirely.
    assert_eq!(
        graph.triggered_by(field(&ir, "shop.prop.product.stock")),
        [
            constraint(&ir, "stock_covers_reservation"),
            derived(&ir, "shop.prop.product.available"),
        ]
    );
    assert_eq!(
        graph.triggered_by(members(&ir, "shop.unit.product")),
        [binding(&ir, "counter.grid")]
    );
    assert!(
        !graph
            .triggered_by(field(&ir, "shop.prop.product.stock"))
            .contains(&binding(&ir, "counter.grid")),
        "a number changing does not change the rows on screen"
    );
}

#[test]
fn the_closure_walks_through_a_derivation_rather_than_stopping_at_it() {
    let (ir, image) = shop();
    let impact = image.graph.impact(&[field(&ir, "shop.prop.line.quantity")]);
    // quantity -> line.total -> purchase.total -> {customer.spent, purchase_is_paid}, plus the rule on
    // quantity itself. Stopping at line.total would leave every receipt showing an old sum.
    assert_eq!(
        impact.recompute,
        [
            derived(&ir, "shop.prop.line.total"),
            derived(&ir, "shop.prop.purchase.total"),
            derived(&ir, "shop.prop.customer.spent"),
        ],
        "recomputed in order, producers first"
    );
    assert_eq!(
        impact.verify,
        [
            constraint(&ir, "line_totals_are_ordered"),
            constraint(&ir, "purchase_is_paid"),
        ]
    );
    assert!(
        impact.render.is_empty(),
        "no binding in shop shows a line quantity, so no screen repaints"
    );
    assert_eq!(impact.len(), 5);
    assert!(!impact.is_empty());
    // `needs` is the reachability promise the footprint is checked against: getting there meant
    // following two relations and reading one field nobody named in the write.
    assert!(impact.needs.contains(&links(&ir, "shop.rel.bought")));
    assert!(impact.needs.contains(&links(&ir, "shop.rel.purchase_line")));
    assert!(!impact.needs.contains(&members(&ir, "shop.unit.product")));
}

#[test]
fn a_write_reaches_only_what_depends_on_it() {
    let (ir, image) = shop();
    let graph = &image.graph;
    // Minimality, the other half of Design G. `sku` is written once and read by exactly one binding, so
    // a closure that also recomputed stock, totals or payment rules would be doing work the definition
    // never asked it to do — and the runtime could not tell that waste from necessity.
    let impact = graph.impact(&[field(&ir, "shop.prop.product.sku")]);
    assert!(impact.recompute.is_empty());
    assert!(impact.verify.is_empty());
    assert_eq!(impact.render, [binding(&ir, "price_tag.sku")]);
    // A concept nothing reads is a write with no consequence at all.
    let unused = graph.impact(&[field(&ir, "shop.prop.customer.since")]);
    assert!(unused.is_empty(), "{unused:?}");
}

#[test]
fn a_footprint_grants_a_concept_and_its_own_fields_but_not_what_it_reaches() {
    let (ir, image) = shop();
    let product = Footprint::new([uar::definition::ir::Effect::Unit(symbol(
        &ir,
        "shop.unit.product",
    ))]);
    assert_eq!(product.declared().len(), 1);
    assert!(product.allows(&ir, members(&ir, "shop.unit.product")));
    assert!(product.allows(&ir, field(&ir, "shop.prop.product.stock")));
    assert!(
        !product.allows(&ir, links(&ir, "shop.rel.line_product")),
        "naming a product does not authorise walking its lines"
    );
    assert!(
        !product.allows(&ir, field(&ir, "shop.prop.purchase.total")),
        "naming a product does not authorise reading another concept's field"
    );
    // A relation grants its edges and its attributes, and neither endpoint's membership.
    let wishlist = Footprint::new([uar::definition::ir::Effect::Relation(symbol(
        &ir,
        "shop.rel.wishlist",
    ))]);
    assert!(wishlist.allows(&ir, links(&ir, "shop.rel.wishlist")));
    assert!(wishlist.allows(&ir, field(&ir, "shop.attr.wishlist.added_rank")));
    assert!(!wishlist.allows(&ir, members(&ir, "shop.unit.customer")));
    // And shop's operations happen to declare exactly what keeping their writes correct requires,
    // which is the assertion that this is a real grant rather than an unused abstraction.
    for plan in &image.plans {
        let gaps = plan.footprint.gaps(&ir, &plan.impact.needs);
        assert!(
            gaps.is_empty(),
            "'{}' needs {gaps:?} beyond {:?}",
            ir.symbol_path(plan.operation),
            plan.footprint.declared()
        );
    }
}

#[test]
fn ordering_and_deduplication_are_canonical_rather_than_incidental() {
    let (ir, image) = shop();
    let graph = &image.graph;
    let mut sorted = graph.sources().to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(
        graph.sources(),
        &sorted[..],
        "sources are stored sorted and unique"
    );
    // Two compilations of one definition produce the same graph, because the order is decided by
    // canonical path and not by the sequence the declarations were met in.
    let (_, again) = shop();
    assert_eq!(
        graph.order(),
        again.graph.order(),
        "the recompute sequence of one definition must not depend on the run that built it"
    );
    assert_eq!(image.graph, again.graph);
    assert_eq!(image.entries.len(), again.entries.len());
    assert_eq!(
        ir.symbol_path(image.app),
        ir.symbol_path(again.app),
        "the image belongs to the application it was compiled from"
    );
}

// ---------------------------------------------------------------------------
// milestone 6: the same graph, driven per instance
// ---------------------------------------------------------------------------

/// A scratch directory that removes itself, because every scenario below commits a real journal.
struct Scratch {
    dir: PathBuf,
}

impl Scratch {
    fn new(tag: &str) -> Scratch {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let nth = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("uar-depint-{}-{tag}-{nth}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("a scratch directory can be made");
        Scratch { dir }
    }

    fn path(&self) -> &Path {
        &self.dir
    }

    /// The log exactly as the file holds it. Every claim below about what the Reactive region did *not*
    /// write is measured against this rather than argued, because "no `encode` method exists" is a claim
    /// about an absence and an absence is only evidence if the file did not grow.
    fn bytes(&self) -> Vec<u8> {
        fs::read(Store::journal_path(&self.dir)).expect("the store wrote its journal")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// shop, compiled, as the artifact a runtime loads — which is also the thing a scenario can edit, since
/// `image` and every field of a `Plan` are public.
fn compiled() -> uar::Artifact {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/examples/shop.uar");
    let source = fs::read_to_string(path).expect("the shop example ships with the crate");
    let (artifact, diagnostics) = uar::build_verbose(&source);
    assert!(
        !diagnostics.has_errors(),
        "shop must build: {:?}",
        diagnostics.items()
    );
    artifact.expect("an accepted definition produces an artifact")
}

/// The instances the seeded shop holds: three products, three customers, one purchase each, and four
/// lines — enough that a whole-unit sweep always reports a bigger number than a resolved reach does.
struct Rows {
    mug: ObjId,
    cup: ObjId,
    pan: ObjId,
    ann: ObjId,
    bo: ObjId,
    cy: ObjId,
    ann_order: ObjId,
    bo_order: ObjId,
    cy_order: ObjId,
    mug_line: ObjId,
    cup_line: ObjId,
    bo_line: ObjId,
    cy_line: ObjId,
}

/// Seed through the [`Host`] boundary, so the fixture cannot depend on storage the engine never sees.
///
/// The arithmetic is deliberate. `line.total` is `quantity * unit_price`, `purchase.total` sums its lines
/// and `customer.spent` sums the totals of the purchases the customer bought, so one written number moves
/// an answer three declarations away, across two relations — which is the shape a flat model cannot test.
fn seed(rt: &Runtime, host: &mut impl Host) -> Rows {
    let product = rt.unit("product").expect("shop declares a product");
    let customer = rt.unit("customer").expect("shop declares a customer");
    let purchase = rt.unit("purchase").expect("shop declares a purchase");
    let line = rt.unit("line").expect("shop declares a line");
    let bought = rt.symbol("shop.rel.bought").expect("bought is declared");
    let purchase_line = rt
        .symbol("shop.rel.purchase_line")
        .expect("purchase_line is declared");
    let line_product = rt
        .symbol("shop.rel.line_product")
        .expect("line_product is declared");
    let wishlist = rt
        .symbol("shop.rel.wishlist")
        .expect("wishlist is declared");
    let rank = rt
        .symbol("shop.attr.wishlist.added_rank")
        .expect("added_rank is declared");

    let mug = host.create(product);
    let cup = host.create(product);
    let pan = host.create(product);
    let ann = host.create(customer);
    let bo = host.create(customer);
    let cy = host.create(customer);
    let ann_order = host.create(purchase);
    let bo_order = host.create(purchase);
    let cy_order = host.create(purchase);
    let mug_line = host.create(line);
    let cup_line = host.create(line);
    let bo_line = host.create(line);
    let cy_line = host.create(line);

    for (obj, sku, name, price, stock, reserved) in [
        (mug, "MUG-1", "Mug", 1250, 10, 3),
        (cup, "CUP-2", "Cup", 500, 4, 1),
        (pan, "PAN-3", "Pan", 6000, 6, 6),
    ] {
        put(rt, host, obj, "product.sku", Value::text(sku));
        put(rt, host, obj, "product.name", Value::text(name));
        put(rt, host, obj, "product.price", Value::decimal(price, 2));
        put(rt, host, obj, "product.stock", Value::Int(stock));
        put(rt, host, obj, "product.reserved", Value::Int(reserved));
        put(rt, host, obj, "product.listed", Value::Bool(true));
    }

    for (obj, display) in [(ann, "Ann"), (bo, "Bo"), (cy, "Cy")] {
        put(rt, host, obj, "customer.display", Value::text(display));
    }

    for (order, reference, paid) in [
        (ann_order, "A-1", 3000),
        (bo_order, "B-1", 2250),
        (cy_order, "C-1", 4000),
    ] {
        put(
            rt,
            host,
            order,
            "purchase.reference",
            Value::text(reference),
        );
        put(
            rt,
            host,
            order,
            "purchase.placed_at",
            Value::Timestamp(Timestamp::from_micros(1_700_000_000_000_000)),
        );
        put(rt, host, order, "purchase.paid", Value::decimal(paid, 2));
    }

    for (row, position, quantity, unit_price) in [
        (mug_line, 1, 2, 1250),
        (cup_line, 2, 1, 500),
        (bo_line, 1, 3, 750),
        (cy_line, 1, 1, 4000),
    ] {
        put(rt, host, row, "line.position", Value::Int(position));
        put(rt, host, row, "line.quantity", Value::Int(quantity));
        put(
            rt,
            host,
            row,
            "line.unit_price",
            Value::decimal(unit_price, 2),
        );
    }

    host.connect(bought, ann, ann_order);
    host.connect(bought, bo, bo_order);
    host.connect(bought, cy, cy_order);
    host.connect(purchase_line, ann_order, mug_line);
    host.connect(purchase_line, ann_order, cup_line);
    host.connect(purchase_line, bo_order, bo_line);
    host.connect(purchase_line, cy_order, cy_line);
    host.connect(line_product, mug_line, mug);
    host.connect(line_product, cup_line, cup);
    host.connect(line_product, bo_line, cup);
    host.connect(line_product, cy_line, pan);

    // A relation attribute, so an edge's answer can be told apart from either end's.
    host.connect(wishlist, ann, mug);
    host.write_edge(wishlist, ann, mug, rank, Value::Int(4));
    host.connect(wishlist, bo, cup);
    host.write_edge(wishlist, bo, cup, rank, Value::Int(11));

    Rows {
        mug,
        cup,
        pan,
        ann,
        bo,
        cy,
        ann_order,
        bo_order,
        cy_order,
        mug_line,
        cup_line,
        bo_line,
        cy_line,
    }
}

fn put(rt: &Runtime, host: &mut impl Host, obj: ObjId, path: &str, value: Value) {
    let field = rt
        .field(path)
        .unwrap_or_else(|| panic!("'{path}' is not a field of shop.uar"));
    host.write(obj, field, value);
}

/// One instruction at a whole-source location, which is all a hand-built sequence needs.
fn work(op: Op) -> Instr {
    Instr { op, at: Loc::Whole }
}

/// One shop, one directory, one durable store, and the verbs the scenarios need.
///
/// The store and the runtime are held together on purpose: the whole point of milestone 6 is that the graph
/// a plan was ordered by is the same graph the state is invalidated from, and a fixture that kept them apart
/// could not say so.
struct Live {
    scratch: Scratch,
    rt: Runtime,
    rows: Rows,
}

impl Live {
    fn open(tag: &str) -> (Live, Store) {
        Self::built(tag, compiled(), Limits::DEFAULT)
    }

    /// The same shop under a budget the scenarios can outrun.
    fn bounded(tag: &str, limits: Limits) -> (Live, Store) {
        Self::built(tag, compiled(), limits)
    }

    /// The shop on an artifact the caller has already edited.
    ///
    /// This is how a scenario produces a plan and a graph that were built apart: the programs are compiled
    /// *here*, from the edited code, so the plan still runs and only its `impact` list lies about the
    /// definition. Nothing else in the pipeline could have told them apart — every symbol resolves, both
    /// halves are internally consistent, and only their order disagrees.
    fn built(tag: &str, artifact: uar::Artifact, limits: Limits) -> (Live, Store) {
        let rt = Runtime::new(artifact)
            .expect("shop's artifact loads")
            .configure(Engine::Interpreter, limits);
        let scratch = Scratch::new(tag);
        let mut store = Store::create(
            scratch.path(),
            &StoreHeader::of(rt.ir.app.id, rt.ir.app.version),
        )
        .expect("a store can be initialized in an empty directory");
        let rows = seed(&rt, &mut store);
        store.commit().expect("the seed is one transaction");
        (Live { scratch, rt, rows }, store)
    }

    fn ir(&self) -> &ApplicationIr {
        &self.rt.ir
    }

    fn symbol(&self, path: &str) -> SymbolId {
        self.rt
            .symbol(path)
            .unwrap_or_else(|| panic!("'{path}' is not a concept in shop.uar"))
    }

    fn field(&self, path: &str) -> SymbolId {
        self.rt
            .field(path)
            .unwrap_or_else(|| panic!("'{path}' is not a field of shop.uar"))
    }

    /// A derived property as the observer the graph knows it by.
    fn derived(&self, path: &str) -> Observer {
        let id = self.field(path);
        let property = self
            .rt
            .ir
            .field(id)
            .unwrap_or_else(|| panic!("'{path}' declares no property"));
        assert!(property.is_derived(), "'{path}' is not derived");
        Observer::Derived(id)
    }

    /// How the definition spells one identity, so an assertion can name a concept and be read back.
    fn name(&self, id: SymbolId) -> &str {
        self.rt
            .ir
            .symbols
            .path(id)
            .unwrap_or("<an identity the definition never declared>")
    }

    fn header(&self) -> StoreHeader {
        StoreHeader::of(self.rt.ir.app.id, self.rt.ir.app.version)
    }

    fn schema(&self) -> Schema {
        Schema::of(&self.rt.ir)
    }

    /// The same directory, a new process: everything in the Reactive region starts again from nothing.
    fn reopen(&self) -> Store {
        Store::open(self.scratch.path(), &self.header())
            .expect("the directory holds a store this build can read")
    }

    /// The instances of one unit, as the state answers it — the width a sweep would have rebuilt.
    fn members(&self, store: &Store, unit: &str) -> Vec<ObjId> {
        Host::members(store, self.symbol(&format!("shop.unit.{unit}")))
    }

    /// Run an instruction sequence the compiler cannot yet emit, against the durable host.
    fn run(
        &self,
        store: &mut Store,
        code: &[Instr],
        focus: Focus,
        effects: &[Effect],
    ) -> Result<Outcome, Trap> {
        let request = Request {
            operation: None,
            code,
            program: None,
            focus,
            args: Vec::new(),
            effects,
        };
        self.rt.invoke(store, &Caller::none(), &request)
    }

    /// Run a *named* plan, which is the only way the compiled `impact` list is consulted at all: a request
    /// with no operation has no plan to disagree with.
    ///
    /// The effects are the operation's declared writes and the arguments are bound by name, so a plan runs
    /// under exactly the permission its definition granted it — an edited artifact is refused for the order it
    /// asks for, not for a write its body was never given.
    fn run_plan(
        &self,
        store: &mut Store,
        operation: SymbolId,
        caller: &Caller,
        focus: Focus,
        args: &[(&str, Value)],
    ) -> Result<Outcome, Trap> {
        let declared = self
            .rt
            .ir
            .operation(operation)
            .expect("the plan belongs to a declared operation");
        let mut bound = Vec::with_capacity(args.len());
        for (name, value) in args {
            let input = declared
                .inputs
                .iter()
                .find(|input| &*input.name == *name)
                .unwrap_or_else(|| panic!("'{}' takes no argument '{name}'", self.name(operation)));
            bound.push((input.id, value.clone()));
        }
        let request = Request {
            operation: Some(operation),
            code: &[],
            program: None,
            focus,
            args: bound,
            effects: &declared.writes,
        };
        self.rt.invoke(store, caller, &request)
    }

    /// Ask one derived value at one instance, as its own activation.
    ///
    /// This is the only honest way an answer *enters* the cache. `TX.RECOMPUTE` refuses to hold an answer
    /// once the activation has written — it is standing on a state the log has not acknowledged — so a
    /// writing call can invalidate answers and cannot create them. A query can.
    fn ask(&self, store: &mut Store, path: &str, obj: ObjId) -> Outcome {
        let code = vec![work(Op::Load(self.field(path)))];
        self.run(store, &code, Focus::Instance(obj), &[])
            .unwrap_or_else(|trap| panic!("asking '{path}' of {obj}: {trap}"))
    }

    /// The closure of one write set, ordered, at the budget this runtime runs under.
    fn schedule(&self, store: &Store, delta: &Delta) -> Schedule {
        let plan = self.rt.image.graph.order();
        self.attempted(store, delta, self.rt.limits.max_impact, plan)
            .unwrap_or_else(|refusal| {
                panic!(
                    "the graph refused a schedule it owes: {}",
                    refusal.describe(&self.rt.ir)
                )
            })
    }

    /// The same question with the budget and the plan supplied, for the scenarios that are about a refusal.
    fn attempted(
        &self,
        store: &Store,
        delta: &Delta,
        budget: u32,
        plan: &[Observer],
    ) -> Result<Schedule, Refusal> {
        self.rt
            .image
            .graph
            .schedule(&self.rt.ir, delta, plan, budget, store)
    }

    /// What the store answers for one cell, as the engine would record it. A read set is built from answers
    /// and never from the value a scenario hoped for, or a conflict gets reported against a fact nobody was
    /// told about.
    fn saw(&self, store: &Store, path: &str, obj: ObjId) -> Trace {
        let field = self.field(path);
        let focus = Focus::Instance(obj);
        Trace::field(focus, field, store.field(focus, field))
    }

    /// The bracket a command's own plan retires, which is what makes a window judgable at all.
    fn bracket(&self) -> Vec<Trace> {
        vec![Trace::Began, Trace::Decided]
    }

    /// A caller holding one named capability, because shop's commands are gated and a plan runs its gate.
    fn caller(&self, capability: &str) -> Caller {
        Caller::holding(vec![self.rt.capability(capability).unwrap_or_else(|| {
            panic!("'{capability}' is not a capability shop declares")
        })])
    }

    /// Stage one product's new stock on this handle, and claim the write set for this window.
    fn restock(&self, store: &mut Store, tx: &mut Transaction, obj: ObjId, count: i64) {
        store.write(obj, self.field("product.stock"), Value::Int(count));
        tx.absorb(&self.bracket());
    }
}

/// The arguments `record_purchase` declares, so a scenario can run that plan as its definition intended.
///
/// Names rather than identities, because that is the boundary [`Runtime::run`] binds at: an argument that cannot
/// be named is refused there rather than reaching an instruction.
fn purchase() -> Vec<(&'static str, Value)> {
    vec![
        ("reference", Value::text("E-1")),
        ("sku", Value::text("CUP-2")),
        ("quantity", Value::Int(3)),
        (
            "placed_at",
            Value::Timestamp(Timestamp::from_micros(1_700_000_000_000_000)),
        ),
    ]
}

/// shop, with one command's recompute sequence reversed and its instructions following the reversal.
///
/// Every symbol still resolves, both halves are internally consistent and the plan still runs; only its order
/// knows it was built apart from the graph. That is exactly the artifact a stale image looks like — a definition
/// recompiled on one machine and loaded on another — and it is the only way to reach
/// [`UAR061`](code::DEP_ORDER_DISAGREES), because a request that names no operation has no plan to disagree
/// with.
///
/// Returns the edited artifact and the operation whose plan was edited.
fn an_edited_plan() -> (uar::Artifact, SymbolId) {
    let mut artifact = compiled();
    let quantity = symbol(&artifact.ir, "shop.prop.line.quantity");
    let line_total = derived(&artifact.ir, "shop.prop.line.total");
    let spent = derived(&artifact.ir, "shop.prop.customer.spent");
    let nth = artifact
        .image
        .plans
        .iter()
        .position(|plan| plan.impact.recompute.len() >= 2)
        .expect("a shop command rebuilds more than one derivation");
    let honest = artifact.image.plans[nth].impact.recompute.clone();
    let reversed: Vec<Observer> = honest.iter().rev().copied().collect();
    assert!(
        reversed.iter().position(|o| *o == line_total) > reversed.iter().position(|o| *o == spent),
        "the edit has to be a real inversion for a refusal on it to mean anything: {reversed:?}"
    );
    artifact.image.plans[nth].impact.recompute = reversed.clone();
    let mut code: Vec<Instr> = vec![work(Op::Constant(Value::Int(9))), work(Op::Store(quantity))];
    code.extend(
        reversed
            .iter()
            .map(|observer| work(Op::Recompute(*observer))),
    );
    artifact.image.plans[nth].code = code;
    let operation = artifact.image.plans[nth].operation;
    (artifact, operation)
}

#[test]
fn a_write_recomputes_what_it_reached_and_not_what_the_call_read() {
    // The defect this milestone removes: `TX.RECOMPUTE` used to walk the instances the activation had *read*,
    // which answered "what did the call look at?" where the question is "what did the call move?". This call
    // reads three products and moves one cell of one of them, so it reaches one answer and no more.
    let (live, mut store) = Live::open("write-set");
    let product = live.symbol("shop.unit.product");
    let stock = live.field("product.stock");
    let available = live.field("product.available");
    let seen = live.derived("product.available");
    let (mug, cup, pan) = (live.rows.mug, live.rows.cup, live.rows.pan);

    // Three questions first, so all three answers are on file when the call reads them.
    for obj in [mug, cup, pan] {
        live.ask(&mut store, "product.available", obj);
    }
    assert_eq!(
        store.answers().len(),
        3,
        "one entry per product asked about"
    );
    assert_eq!(live.members(&store, "product"), vec![mug, cup, pan]);

    // A call that reads every product's availability and then moves one product's stock.
    let code = vec![
        work(Op::Scan(product)),
        work(Op::Column(available)),
        work(Op::Constant(Value::Int(15))),
        work(Op::Store(stock)),
        work(Op::Recompute(seen)),
    ];
    let outcome = live
        .run(
            &mut store,
            &code,
            Focus::Instance(mug),
            &[Effect::Unit(product)],
        )
        .expect("a declared write and the recompute it owes");
    assert_eq!(
        outcome.answered, 3,
        "the call read three answers and was served all three"
    );
    assert_eq!(outcome.recomputed, 1, "and reached one observer");

    // Counted rather than trusted: the write set is one cell, and that cell reaches one answer.
    let delta = Store::delta(store.staged());
    assert_eq!(
        delta.changes().to_vec(),
        vec![Change::Cell {
            field: stock,
            obj: mug
        }],
        "the write set is what moved, not what was looked at"
    );
    let schedule = live.schedule(&store, &delta);
    assert_eq!(schedule.reached(), 1, "{:?}", schedule.entries());
    assert_eq!(
        schedule
            .find(seen)
            .expect("the write reaches the derivation it moved")
            .subjects,
        Subjects::Instances(vec![mug]),
        "the two products the call *read* are not in it"
    );
    assert_eq!(schedule.entries()[0].because.via, Via::Named);

    // Invalidate exactly that, and the two answers nobody moved survive to be served.
    assert_eq!(store.settle(&schedule.answers()), 1);
    assert_eq!(store.answers().len(), 2);
    store.commit().expect("the stock change is durable");

    let moved = live.ask(&mut store, "product.available", mug);
    assert_eq!(moved.value, Some(Value::Int(12)), "15 on hand minus 3");
    assert_eq!(moved.answered, 0, "mug's answer was the one that died");
    let untouched = live.ask(&mut store, "product.available", cup);
    assert_eq!(untouched.value, Some(Value::Int(3)));
    assert_eq!(
        untouched.answered, 1,
        "and the row nobody moved was served rather than re-derived"
    );
}

#[test]
fn a_link_change_dirties_the_two_ends_and_no_other_instance() {
    // An edge is a fact of its own: `Change::Edge` projects to `Links(relation)` and not to either end's cells.
    // Unlinking Bo's purchase therefore kills Bo's `spent` and nothing else — not Ann's, not Cy's, and not the
    // line's own total, which no link change moved.
    let (live, mut store) = Live::open("link-change");
    let bought = live.symbol("shop.rel.bought");
    let spent = live.derived("customer.spent");
    let total = live.derived("purchase.total");
    let line_total = live.derived("line.total");
    let (ann, bo, cy) = (live.rows.ann, live.rows.bo, live.rows.cy);
    let bo_order = live.rows.bo_order;

    for obj in [ann, bo, cy] {
        live.ask(&mut store, "customer.spent", obj);
    }
    // `spent` reads `purchase.total`, which reads `line.total`: one cold question fills the whole chain under it,
    // because a nested answer is cached by the same rule as the answer that needed it.
    assert_eq!(
        store.answers().len(),
        10,
        "{:?}",
        store.answers().describe(live.ir())
    );

    let code = vec![
        work(Op::Constant(Value::Ref(bo))),
        work(Op::Constant(Value::Ref(bo_order))),
        work(Op::Unlink(bought)),
        work(Op::Recompute(spent)),
    ];
    let outcome = live
        .run(&mut store, &code, Focus::Whole, &[Effect::Relation(bought)])
        .expect("a declared unlink");
    assert_eq!(outcome.recomputed, 1);
    let delta = Store::delta(store.staged());
    assert_eq!(
        delta.changes().to_vec(),
        vec![Change::Edge {
            relation: bought,
            from: bo,
            to: bo_order,
        }],
        "one record became one change, naming the pair and not either end"
    );

    let schedule = live.schedule(&store, &delta);
    assert_eq!(schedule.reached(), 1, "{:?}", schedule.describe(live.ir()));
    assert_eq!(
        schedule
            .find(spent)
            .expect("the customer's aggregation reads this link")
            .subjects,
        Subjects::Instances(vec![bo])
    );
    assert_eq!(
        schedule.entries()[0].because.via,
        Via::Named,
        "the edge named this row itself, so no index hop was needed"
    );
    assert!(
        schedule.find(total).is_none(),
        "a purchase's total does not read `bought`"
    );
    assert!(
        schedule.find(line_total).is_none(),
        "and a line's total does not either"
    );

    assert_eq!(store.settle(&schedule.answers()), 1);
    store.commit().expect("the unlink is durable");

    // The survivors are proven by a hit, which is the only evidence that cannot be faked by a count.
    let ann_again = live.ask(&mut store, "customer.spent", ann);
    assert_eq!(ann_again.value, Some(Value::decimal(3000, 2)));
    assert_eq!(ann_again.answered, 1, "Ann's answer was never in question");
    let cy_again = live.ask(&mut store, "customer.spent", cy);
    assert_eq!(cy_again.answered, 1, "nor was Cy's");
    let bo_again = live.ask(&mut store, "customer.spent", bo);
    assert_eq!(bo_again.answered, 0, "Bo's was the one that died");
    assert_eq!(
        bo_again.value,
        Some(Value::decimal(0, 2)),
        "and an empty sum is the honest answer about a customer who bought nothing"
    );
}

#[test]
fn a_membership_change_is_not_a_field_change() {
    // Adding a row writes no cell, and a schedule that only looked for cells would find nothing to do — which
    // is how an aggregate quietly keeps a value that is no longer its own. The reach has to come from
    // `Members(line)`, and the new row's `line.total` has to be nobody's business until a cell of it moves.
    let (live, mut store) = Live::open("membership");
    let line = live.symbol("shop.unit.line");
    let bought = live.symbol("shop.rel.bought");
    let purchase_line = live.symbol("shop.rel.purchase_line");
    let position = live.field("line.position");
    let quantity = live.field("line.quantity");
    let unit_price = live.field("line.unit_price");
    let spent = live.derived("customer.spent");
    let total = live.derived("purchase.total");
    let line_total = live.derived("line.total");
    let (ann, bo, cy) = (live.rows.ann, live.rows.bo, live.rows.cy);
    let cy_order = live.rows.cy_order;

    for obj in [ann, bo, cy] {
        live.ask(&mut store, "customer.spent", obj);
    }
    let before = live.members(&store, "line");
    assert_eq!(before.len(), 4);

    // Create a line and put it on Cy's purchase. Two records, neither of them a write to a cell.
    let code = vec![
        work(Op::Constant(Value::Ref(cy_order))),
        work(Op::Create(line)),
        work(Op::Link(purchase_line)),
    ];
    live.run(
        &mut store,
        &code,
        Focus::Whole,
        &[Effect::Unit(line), Effect::Relation(purchase_line)],
    )
    .expect("a declared create and link");
    let delta = Store::delta(store.staged());
    let fresh = live
        .members(&store, "line")
        .into_iter()
        .find(|obj| !before.contains(obj))
        .expect("the create minted exactly one instance");
    assert_eq!(
        delta.changes().to_vec(),
        vec![
            Change::Member { obj: fresh },
            Change::Edge {
                relation: purchase_line,
                from: cy_order,
                to: fresh,
            },
        ],
        "the write set names a row and an edge, and no cell at all"
    );
    assert!(
        !delta
            .sources()
            .iter()
            .any(|source| matches!(source, Source::Field(_))),
        "{:?}",
        delta.sources()
    );
    store
        .commit()
        .expect("a line is a fact once the log holds it");

    // Now ask what the membership change alone obliged.
    let mut membership = Delta::new();
    membership.push(Change::Member { obj: fresh });
    let schedule = live.schedule(&store, &membership);
    assert_eq!(schedule.reached(), 2, "{:?}", schedule.describe(live.ir()));
    assert_eq!(
        schedule
            .find(total)
            .expect("an aggregation reads its unit's membership")
            .subjects,
        Subjects::Instances(vec![cy_order])
    );
    assert_eq!(
        schedule
            .find(total)
            .expect("scheduled just above")
            .because
            .via,
        Via::Over(purchase_line),
        "the new row reached its purchase through the declared link, not through a sweep"
    );
    let because = schedule
        .find(spent)
        .expect("and the customer's total reaches through the purchase's")
        .because
        .clone();
    assert_eq!(because.through, vec![total], "{:?}", because);
    assert_eq!(because.change, Change::Member { obj: fresh });
    assert_eq!(because.via, Via::Over(bought));
    assert!(
        schedule.find(line_total).is_none(),
        "no existing line's total moved because a different line appeared"
    );

    assert_eq!(store.settle(&schedule.answers()), 2);
    for row in &before {
        assert!(
            store.answers().holds(line_total, Held::instance(*row)),
            "no existing line's answer died because a row was added to a purchase: {row}"
        );
    }

    // Give the new line its facts, so the rebuilt total is a business number rather than a gap.
    let code = vec![
        work(Op::Constant(Value::Int(2))),
        work(Op::Store(position)),
        work(Op::Constant(Value::Int(1))),
        work(Op::Store(quantity)),
        work(Op::Constant(Value::decimal(1000, 2))),
        work(Op::Store(unit_price)),
    ];
    live.run(
        &mut store,
        &code,
        Focus::Instance(fresh),
        &[Effect::Unit(line)],
    )
    .expect("a line is fillable once it exists");
    store.commit().expect("the cells are durable");

    let rebuilt = live.ask(&mut store, "customer.spent", cy);
    assert_eq!(rebuilt.value, Some(Value::decimal(5000, 2)));
    assert!(
        !store.answers().holds(spent, Held::instance(cy)),
        "and it is not held: an answer built on a nested answer this run was *served* is not defensible from \
         the state, which is the second refusal in `Frame::entry`"
    );
    // Two different claims about Ann, and the test has to keep them apart: `settle` above dropped *two* answers,
    // the ones the schedule reached, and never touched Ann's. Yet asking her again serves nothing, because an
    // entry's basis records every fact its whole chain read — including `Members(line)`, which adding a row to a
    // different purchase did move. Narrowing decides which answers are *obliged* to be rebuilt; the basis decides
    // which are allowed to be *kept*, and the second is deliberately coarser than the first.
    let expired = store.answers().dropped();
    let kept = live.ask(&mut store, "customer.spent", ann);
    assert_eq!(
        kept.value,
        Some(Value::decimal(3000, 2)),
        "an answer that expires early is never an answer that is wrong"
    );
    assert_eq!(
        kept.answered, 2,
        "the two line totals under Ann were served: a row appearing moved no cell, so their bases still hold"
    );
    assert_eq!(
        store.answers().dropped() - expired,
        2,
        "and the aggregate answers above them were dropped as stale on the way, one per level"
    );
}

#[test]
fn a_set_shaped_change_is_resolved_through_the_index_not_a_scan() {
    // Which rows an aggregation covers is *state*, and finding them by walking every row is the thing this
    // milestone exists to stop. A cell written on one line reaches `line.total` at the row itself,
    // `purchase.total` over one `purchase_line` hop and `customer.spent` over one `bought` hop, so each entry's
    // subject set is the index's answer for that instance — and the width of the units around it is what proves
    // no sweep was needed to get there.
    let (live, mut store) = Live::open("index-resolved");
    let line = live.symbol("shop.unit.line");
    let quantity = live.field("line.quantity");
    let bought = live.symbol("shop.rel.bought");
    let purchase_line = live.symbol("shop.rel.purchase_line");
    let total = live.derived("purchase.total");
    let spent = live.derived("customer.spent");
    let line_total = live.derived("line.total");
    let (bo, bo_order, bo_line) = (live.rows.bo, live.rows.bo_order, live.rows.bo_line);

    let code = vec![
        work(Op::Constant(Value::Int(9))),
        work(Op::Store(quantity)),
        work(Op::Recompute(total)),
        work(Op::Recompute(spent)),
    ];
    let outcome = live
        .run(
            &mut store,
            &code,
            Focus::Instance(bo_line),
            &[Effect::Unit(line)],
        )
        .expect("a write and the two aggregates above it");
    assert_eq!(outcome.recomputed, 2, "two observers were handled");
    assert_eq!(
        outcome.answered, 0,
        "and a writing call is served nothing: it stands on a state the log has not acknowledged"
    );

    let delta = Store::delta(store.staged());
    assert_eq!(
        delta.changes().to_vec(),
        vec![Change::Cell {
            field: quantity,
            obj: bo_line
        }],
        "one cell moved, which is the whole question the schedule has to answer"
    );
    let schedule = live.schedule(&store, &delta);

    // The three numbers a scan would have produced, and the three answers the index actually reached: one row
    // per level rather than every row of every unit the chain passes through.
    assert_eq!(live.members(&store, "purchase").len(), 3);
    assert_eq!(live.members(&store, "customer").len(), 3);
    assert_eq!(live.members(&store, "line").len(), 4);
    assert_eq!(schedule.reached(), 3, "{:?}", schedule.describe(live.ir()));
    assert_eq!(
        schedule.len(),
        3,
        "one entry per derivation the write reached"
    );
    assert!(
        schedule.swept().is_empty(),
        "a swept entry would be the scan under another name: {:?}",
        schedule.entries()
    );
    assert_eq!(
        schedule
            .find(line_total)
            .expect("the line the cell belongs to")
            .subjects,
        Subjects::Instances(vec![bo_line]),
        "the changed row itself, reached without an index hop"
    );
    assert_eq!(
        schedule.entries()[0].because.via,
        Via::Named,
        "{}",
        schedule.entries()[0].because.describe(live.ir())
    );
    assert_eq!(
        schedule
            .find(total)
            .expect("the purchase above the changed line")
            .subjects,
        Subjects::Instances(vec![bo_order]),
        "the purchase that owns the line, and not the two that do not"
    );
    assert_eq!(
        schedule
            .find(spent)
            .expect("and the customer above that purchase")
            .subjects,
        Subjects::Instances(vec![bo])
    );

    // Checked against the index itself rather than against a literal, because the claim is about the route:
    // the schedule narrowed through exactly these lookups.
    assert_eq!(
        Reach::sources(&store, purchase_line, bo_line),
        vec![bo_order]
    );
    assert_eq!(Reach::sources(&store, bought, bo_order), vec![bo]);
    // The other half of the same index, which this write set did not need: naming both directions is how the
    // test says the narrowing came from a lookup rather than from a filter it wrote itself.
    assert_eq!(Reach::targets(&store, bought, bo), vec![bo_order]);
    // And the rows this write never touched resolve through the same two lookups, which is the difference between
    // an index and a lucky filter: Ann's purchase really does cover two lines, and only Bo's is rebuilt.
    let (ann, ann_order, mug_line, cup_line, cy_line) = (
        live.rows.ann,
        live.rows.ann_order,
        live.rows.mug_line,
        live.rows.cup_line,
        live.rows.cy_line,
    );
    assert_eq!(
        Reach::targets(&store, purchase_line, ann_order),
        vec![mug_line, cup_line],
        "a whole unit's width is available to the index and was not used"
    );
    assert_eq!(
        Reach::sources(&store, purchase_line, cup_line),
        vec![ann_order]
    );
    assert_eq!(
        Reach::sources(&store, purchase_line, cy_line),
        vec![live.rows.cy_order]
    );
    assert_eq!(Reach::targets(&store, bought, ann), vec![ann_order]);
    assert_eq!(
        schedule.find(total).expect("scheduled above").because.via,
        Via::Over(purchase_line),
        "named by the link the derivation declares, not by every row of the unit"
    );
    assert_eq!(
        schedule
            .find(total)
            .expect("scheduled above")
            .because
            .through,
        vec![line_total],
        "the closure walked *through* a derivation rather than stopping at it, at instance level"
    );
    let because = schedule
        .find(spent)
        .expect("scheduled above")
        .because
        .clone();
    assert_eq!(because.via, Via::Over(bought));
    assert_eq!(
        because.through,
        vec![line_total, total],
        "both hops are named"
    );
    assert_eq!(
        because.change,
        delta.changes()[0],
        "and the reason still starts at the fact that moved, not at the derivation that carried it"
    );

    // Producers before consumers, in the schedule and not merely in the plan.
    let observers: Vec<Observer> = schedule
        .entries()
        .iter()
        .map(|entry| entry.observer)
        .collect();
    assert_eq!(observers, vec![line_total, total, spent]);

    let mut reached = vec![bo, bo_order, bo_line];
    reached.sort();
    assert_eq!(
        schedule.objects(),
        reached,
        "and no other instance's answer is in question"
    );
}

#[test]
fn the_closure_is_ordered_and_the_reason_is_named() {
    // A schedule that is correct and unreadable still fails its purpose. A count of recomputations says work
    // happened; these lines have to say *which fact* obliged it and *which declarations* carried it, the way
    // milestone 5 made a refused commit explain itself through
    // [`Movement`](uar::transaction::Movement). This scenario takes the write set of
    // `a_set_shaped_change_is_resolved_through_the_index_not_a_scan` and reads the schedule's own words, then
    // checks the order as a rule about every entry rather than as one expected vector.
    let (live, mut store) = Live::open("named-closure");
    let line = live.symbol("shop.unit.line");
    let quantity = live.field("line.quantity");
    let bought = live.symbol("shop.rel.bought");
    let purchase_line = live.symbol("shop.rel.purchase_line");
    let line_total = live.derived("line.total");
    let total = live.derived("purchase.total");
    let spent = live.derived("customer.spent");
    let bo_line = live.rows.bo_line;

    let code = vec![
        work(Op::Constant(Value::Int(9))),
        work(Op::Store(quantity)),
        work(Op::Recompute(total)),
        work(Op::Recompute(spent)),
    ];
    live.run(
        &mut store,
        &code,
        Focus::Instance(bo_line),
        &[Effect::Unit(line)],
    )
    .expect("a write and the two aggregates above it");
    let delta = Store::delta(store.staged());
    let schedule = live.schedule(&store, &delta);

    // Ordered, stated generally: whatever the graph reaches, it reaches after the derivations it was carried
    // through. Three entries would be too easy an assertion to have been true by accident.
    let mut before: Vec<Observer> = Vec::new();
    for entry in schedule.entries() {
        for carried in &entry.because.through {
            assert!(
                before.contains(carried),
                "'{}' is scheduled before '{}', which its own reason says carried the change",
                live.ir().symbol_path(carried.symbol()),
                live.ir().symbol_path(entry.observer.symbol())
            );
        }
        before.push(entry.observer);
    }
    // And it is the *graph's* order restricted to what was reached, not an order this scenario invented.
    let restricted: Vec<Observer> = live
        .rt
        .image
        .graph
        .order()
        .iter()
        .copied()
        .filter(|observer| before.contains(observer))
        .collect();
    assert_eq!(restricted, before);

    // Every entry blames the one fact that moved, however far up the chain it sits.
    let moved = Change::Cell {
        field: quantity,
        obj: bo_line,
    };
    for entry in schedule.entries() {
        assert_eq!(entry.because.change, moved, "{:?}", entry.because);
    }
    assert_eq!(
        schedule
            .entries()
            .iter()
            .map(|entry| entry.work())
            .sum::<usize>(),
        schedule.reached(),
        "the budget bounds answers, and an entry's work is how many of them it holds"
    );

    // The report a caller reads. Asserted exactly, because prose that a scenario cannot pin down is prose that
    // will drift, and these sentences are the interface.
    let lines = schedule.describe(live.ir());
    assert_eq!(
        lines,
        vec![
            format!(
                "derived '{}' for line #3 because the field '{}' of line #3",
                live.name(line_total.symbol()),
                live.name(quantity)
            ),
            format!(
                "derived '{}' for purchase #2 because the field '{}' of line #3, carried through '{}', reached \
                 over '{}'",
                live.name(total.symbol()),
                live.name(quantity),
                live.name(line_total.symbol()),
                live.name(purchase_line)
            ),
            format!(
                "derived '{}' for customer #2 because the field '{}' of line #3, carried through '{}', '{}', \
                 reached over '{}'",
                live.name(spent.symbol()),
                live.name(quantity),
                live.name(line_total.symbol()),
                live.name(total.symbol()),
                live.name(bought)
            ),
        ],
        "{:?}",
        lines
    );

    // No identity is printed as a hash, which is the lesson milestone 5 learned about
    // [`Schema::concept`](uar::memory::Schema::concept): a report saying `#7f3a…` where the definition says
    // `bought` is unreadable for exactly the thing it must be readable for. A row number is a short digit run;
    // a `SymbolId`'s decimal is nineteen, so length tells the two apart without naming either.
    for entry in schedule.entries() {
        let said = entry.because.describe(live.ir());
        assert!(
            !said.contains("SymbolId") && !said.contains("ObjId"),
            "{said}"
        );
        assert!(
            said.split(|c: char| !c.is_ascii_digit())
                .all(|run| run.len() < 6),
            "{said} prints an identity rather than a name"
        );
        assert!(said.starts_with("because the field "), "{said}");
    }
    let schema = live.schema();
    assert_eq!(schema.concept(purchase_line), Some("purchase_line"));
    assert_eq!(schema.concept(bought), Some("bought"));
    assert_eq!(
        schema.concept(live.symbol("shop.unit.line")),
        Some("line"),
        "and the row each clause names is spelled the way the definition spells its unit"
    );
}

#[test]
fn a_binding_the_write_reaches_is_part_of_the_plan_too() {
    // Milestone 7 gives the same walk a second projection, and the question a plan is judged against grows to match
    // it: a binding a write reaches and the program never repaints leaves a screen showing an answer the state no
    // longer holds, which is the same failure as an unrebuilt total and is refused the same way.
    let (live, mut store) = Live::open("unlisted-binding");
    let product = live.symbol("shop.unit.product");
    let stock = live.field("product.stock");
    let seen = live.derived("product.available");
    let mug = live.rows.mug;

    let code = vec![work(Op::Constant(Value::Int(15))), work(Op::Store(stock))];
    live.run(
        &mut store,
        &code,
        Focus::Instance(mug),
        &[Effect::Unit(product)],
    )
    .expect("a write the operation's footprint allows");
    let delta = Store::delta(store.staged());

    // Asked of the whole graph, which is what a compiled plan emits since the projection existed: the derivation is
    // rebuilt, both bindings that show it are painted, and each paint names the one row the write moved.
    let schedule = live.schedule(&store, &delta);
    assert_eq!(
        schedule.reached(),
        1,
        "a repaint is not an answer, so it adds nothing to what `--max-impact` bounds: {:?}",
        schedule.entries()
    );
    assert_eq!(schedule.entries()[0].observer, seen);
    let painted: Vec<Observer> = schedule
        .paints()
        .iter()
        .map(|paint| paint.observer)
        .collect();
    assert_eq!(
        painted,
        vec![
            binding(live.ir(), "counter.availability"),
            binding(live.ir(), "price_tag.available"),
        ],
        "every binding that shows the moved value, in graph order, and no constraint among them"
    );
    for paint in schedule.paints() {
        assert_eq!(
            paint.subjects,
            Subjects::Instances(vec![mug]),
            "the row whose cell moved, and not the other products the shelf holds"
        );
    }
    assert_eq!(schedule.shown(), 2, "two bindings, one row each");
    assert_eq!(
        schedule.objects(),
        vec![mug],
        "and the rows whose *answers* die are still the derivation's: a binding caches nothing, so its paint \
         rows add nothing for a cache to drop"
    );

    // The plan shape every plan had before this projection existed: the recomputes, and nothing else. Following it
    // would rebuild the answer and repaint nothing, so the schedule refuses the plan rather than quietly agreeing
    // with a screen nobody updates.
    let impact = live.rt.image.graph.impact(&[Source::Field(stock)]);
    assert_eq!(
        impact.recompute,
        [seen],
        "and the recompute half is what the old plan listed"
    );
    assert!(
        impact
            .render
            .iter()
            .all(|observer| !impact.recompute.contains(observer)),
        "a binding is a different observer from the derivation it shows: {:?}",
        impact.render
    );
    assert_eq!(
        impact.scheduled(),
        impact
            .recompute
            .iter()
            .chain(impact.render.iter())
            .copied()
            .collect::<Vec<_>>(),
        "the sequence a refusal is about is the sequence the plan emits"
    );
    let refusal = live
        .attempted(&store, &delta, live.rt.limits.max_impact, &impact.recompute)
        .expect_err("a plan that repaints nothing");
    assert_eq!(
        refusal,
        Refusal::Unlisted {
            observer: painted[0]
        }
    );
    // Stated in the words a caller reads: a binding is painted, and telling an author to go rebuild one sends them
    // to the wrong half of the plan.
    let said = refusal.describe(live.ir());
    assert!(said.contains("repaint"), "{said}");
    assert!(!said.contains("rebuild"), "{said}");
}

#[test]
fn an_answer_is_served_only_while_its_basis_holds() {
    // The cache's entire claim is one sentence: an answer may be served while every fact behind it still reads
    // the same, and not one moment longer. Two ways that fails are reachable by asking a question, and the third
    // is reachable by nothing but re-evaluation — which is why a verification pass exists as well as a lookup.
    // All three are produced here against a real store, and the entry is refused rather than healed every time.
    let (live, mut store) = Live::open("basis-holds");
    let product = live.symbol("shop.unit.product");
    let customer = live.symbol("shop.unit.customer");
    let display = live.field("customer.display");
    let stock = live.field("product.stock");
    let reserved = live.field("product.reserved");
    let available = live.derived("product.available");
    let (mug, ann) = (live.rows.mug, live.rows.ann);
    let held = Held::instance(mug);

    // Cold: nothing on file, so the program runs and the answer arrives.
    let cold = live.ask(&mut store, "product.available", mug);
    assert_eq!(
        cold.value,
        Some(Value::Int(7)),
        "ten on hand minus three reserved"
    );
    assert_eq!(cold.answered, 0);
    assert_eq!(store.answers().len(), 1);
    assert_eq!(
        store.answers().misses(),
        1,
        "a question with nothing on file is a miss"
    );

    // What the answer was computed from, named. The expiry condition is a list of *facts* and not a version
    // stamp, which is what lets it survive a commit that moved nothing behind it.
    let entry = store
        .answers()
        .get(available, held)
        .expect("an answer on file");
    assert_eq!(
        entry.at,
        store.version(),
        "held at the acknowledged version"
    );
    assert_eq!(
        entry.basis.len(),
        2,
        "{:?}",
        entry.basis.describe(live.ir())
    );
    let said = entry.basis.describe(live.ir());
    assert!(
        said[0].starts_with(&format!(
            "the field '{}' of product #1 was ",
            live.name(stock)
        )),
        "{said:?}"
    );
    assert!(
        said[1].starts_with(&format!(
            "the field '{}' of product #1 was ",
            live.name(reserved)
        )),
        "{said:?}"
    );

    // Warm, at the same version: the hit is counted and the program does not run.
    let hits = store.answers().hits();
    let warm = live.ask(&mut store, "product.available", mug);
    assert_eq!(warm.value, Some(Value::Int(7)));
    assert_eq!(warm.answered, 1, "served from the Reactive region");
    assert_eq!(store.answers().hits() - hits, 1);

    // A commit that moved nothing behind the answer leaves it standing.
    let rename = vec![
        work(Op::Constant(Value::text("Annabel"))),
        work(Op::Store(display)),
    ];
    live.run(
        &mut store,
        &rename,
        Focus::Instance(ann),
        &[Effect::Unit(customer)],
    )
    .expect("a display name is writable");
    store.commit().expect("the rename is durable");
    assert_eq!(
        store.version(),
        2,
        "a new version, and no reason to rebuild"
    );
    let across = live.ask(&mut store, "product.available", mug);
    assert_eq!(
        across.answered, 1,
        "an answer is valid at the version it was computed at only in the sense that its basis is re-asked of \
         that version; a commit that moved no part of it moves no answer"
    );

    // Now the basis moves, and the answer is reported stale rather than served or quietly corrected.
    let restock = vec![
        work(Op::Constant(Value::Int(4))),
        work(Op::Store(stock)),
        work(Op::Recompute(available)),
    ];
    live.run(
        &mut store,
        &restock,
        Focus::Instance(mug),
        &[Effect::Unit(product)],
    )
    .expect("a restock");
    store.commit().expect("the restock is durable");
    let spoiled = match store.answer_at(available, mug) {
        Answer::Stale(moved) => *moved,
        other => panic!("the cell that moved was the answer's whole basis: {other:?}"),
    };
    assert_eq!((spoiled.observer, spoiled.held), (available, held));
    assert_eq!(
        spoiled.was,
        Part::cell(stock, mug, Some(Value::Int(10))),
        "{:?}",
        spoiled
    );
    assert_eq!(spoiled.now, Part::cell(stock, mug, Some(Value::Int(4))));
    assert_eq!(
        spoiled.describe(live.ir()),
        "derived 'shop.prop.product.available' of product #1 was computed from the field \
         'shop.prop.product.stock' of product #1 was 10, which now reads the field \
         'shop.prop.product.stock' of product #1 was 4",
        "the report names the one part that spoiled it, with both readings"
    );
    assert!(
        store.answers().is_empty(),
        "a stale answer is dropped as it is reported, so `len` never describes an answer that cannot be served"
    );
    assert_eq!(store.answers().dropped(), 1);
    let again = live.ask(&mut store, "product.available", mug);
    assert_eq!(again.value, Some(Value::Int(1)), "four minus three");
    assert_eq!(
        again.answered, 0,
        "and the recompute is the correct one, not a cached almost"
    );
    assert!(store.answers().holds(available, held));

    // `UAR062` a second way, because a question is not the only thing that asks. Committing records a change
    // and does not sweep the cache — invalidation is lazy — so an entry can sit in the store past the fact that
    // spoiled it until someone verifies rather than asks.
    let further = vec![
        work(Op::Constant(Value::Int(6))),
        work(Op::Store(stock)),
        work(Op::Recompute(available)),
    ];
    live.run(
        &mut store,
        &further,
        Focus::Instance(mug),
        &[Effect::Unit(product)],
    )
    .expect("a second restock");
    store.commit().expect("the second restock is durable");
    assert!(
        store.answers().holds(available, held),
        "nothing settled it, and nothing needed to: the basis check is what makes laziness safe"
    );
    let stale = store
        .verify_answers(&mut |_, _| None)
        .expect_err("a pass over the cache finds what a pass over the state already proved");
    assert_eq!(stale.kind, Kind::AnswerStale);
    assert_eq!(stale.kind.code(), code::DEP_ANSWER_STALE);
    assert_eq!(stale.site, "store");
    assert!(
        !stale.kind.is_caller_fault(),
        "the state moved under an answer; nobody ordered anything wrongly"
    );
    assert!(
        !store.answers().holds(available, held),
        "and the pass drops what it finds, rather than reporting it on every question afterwards"
    );

    // The third case is the one no question can catch, and the reason this scenario is not finished by the
    // two above: the basis still reads exactly as it did, and the stored value is a lie. Only asking the
    // definition to compute the answer again can notice, so `verify_answers` does that and refuses.
    let line = live.derived("line.total");
    let mug_line = live.rows.mug_line;
    let row = Held::instance(mug_line);
    let honest = live.ask(&mut store, "line.total", mug_line);
    assert_eq!(
        honest.value,
        Some(Value::decimal(2500, 2)),
        "two mugs at 12.50"
    );
    let basis = store
        .answers()
        .get(line, row)
        .expect("the fresh answer")
        .basis
        .clone();
    let lie = Entry::new(Value::decimal(9999, 2), basis, store.version());
    store
        .note_answer(line, row, lie)
        .expect("an answer at an acknowledged version is welcome");
    match store.answer_at(line, mug_line) {
        Answer::Serve(served) => assert_eq!(
            served.value,
            Value::decimal(9999, 2),
            "a lookup cannot see it: an answer is checked against its basis, and this basis is true"
        ),
        other => panic!("the damage left the basis untouched: {other:?}"),
    }
    let table: HashMap<(Observer, Held), Value> = [((line, row), Value::decimal(2500, 2))]
        .into_iter()
        .collect();
    let diverged = store
        .verify_answers(&mut |observer, held| table.get(&(observer, held)).cloned())
        .expect_err("re-evaluation contradicts the answer on file");
    assert_eq!(diverged.kind, Kind::AnswerDiverged);
    assert_eq!(diverged.kind.code(), code::DEP_ANSWER_DIVERGED);
    assert!(
        !diverged.kind.is_caller_fault(),
        "a divergence is a defect in this build, and the build is the one at fault"
    );
    assert!(
        store.answers().holds(line, row),
        "reported and left in place: silently healing it would hide the bug that produced it"
    );
    assert_eq!(
        store.settle(&[(line, row)]),
        1,
        "what to do about it is the caller's decision"
    );
    let corrected = live.ask(&mut store, "line.total", mug_line);
    assert_eq!(corrected.value, Some(Value::decimal(2500, 2)));
    assert_eq!(corrected.answered, 0);
}

#[test]
fn nothing_derived_survives_an_open() {
    // The Reactive region holds two derived structures and neither is written down: the indexes because they are
    // a function of the graph alone, the answers because a derived value is a fact about a computation rather
    // than about the state. "No `encode` method exists" is a claim about an absence, and an absence is only
    // evidence if the file did not grow — so the journal is measured in bytes, not argued about.
    let (live, mut store) = Live::open("reopen");
    let available = live.derived("product.available");
    let line = live.derived("line.total");
    let (mug, mug_line) = (live.rows.mug, live.rows.mug_line);
    let held = Held::instance(mug);

    // Two answers at two levels, so the reopen proves more than that one lookup was missed.
    let first = live.ask(&mut store, "product.available", mug);
    assert_eq!(first.value, Some(Value::Int(7)));
    let second = live.ask(&mut store, "line.total", mug_line);
    assert_eq!(second.value, Some(Value::decimal(2500, 2)));
    assert_eq!(
        store.answers().len(),
        2,
        "{:?}",
        store.answers().describe(live.ir())
    );
    assert!(store.answers().holds(line, Held::instance(mug_line)));

    let log = live.scratch.bytes();
    let version = store.version();
    let basis = store
        .answers()
        .get(available, held)
        .expect("an answer on file")
        .basis
        .clone();
    store
        .note_answer(available, held, Entry::new(Value::Int(7), basis, version))
        .expect("the same answer, re-offered at the acknowledged version");
    assert_eq!(
        live.scratch.bytes(),
        log,
        "an answer entering the cache wrote no byte"
    );
    assert_eq!(
        store.journal_bytes(),
        log.len() as u64,
        "and the store agrees with the file about its own size"
    );
    assert_eq!(store.version(), version, "answering is not committing");

    // The region table is the reason, stated the way the memory engine states it.
    assert!(
        !Region::journaled().contains(&Region::Reactive),
        "{:?}",
        Region::journaled()
    );
    assert_eq!(Region::Reactive.durability(), Durability::Rebuilt);
    assert!(
        !Region::Reactive.is_authoritative(),
        "an answer is not a fact the state can be checked against"
    );

    // A new process, the same directory: the facts come back and the answers do not.
    drop(store);
    let mut reopened = live.reopen();
    assert_eq!(reopened.version(), version, "the log is what it was");
    assert!(
        reopened.answers().is_empty(),
        "nothing derived survived the open"
    );
    let again = live.ask(&mut reopened, "product.available", mug);
    assert_eq!(
        again.value,
        Some(Value::Int(7)),
        "and the answer is still right, because it was rebuilt rather than remembered"
    );
    assert_eq!(again.answered, 0, "from nothing on file");
    assert_eq!(
        reopened.answers().len(),
        1,
        "and the cache fills as it is asked again"
    );
    assert_eq!(live.scratch.bytes(), log, "even refilling wrote nothing");
    reopened
        .verify()
        .expect("both derived structures prove themselves against the authoritative ones");
}

#[test]
fn a_refused_commit_invalidates_nothing() {
    // Milestone 5's claim was that a refusal appended no byte. Milestone 6's counterpart is that a refusal also
    // drops no answer: an answer is true of a state, and a state that never existed invalidated nothing. The
    // same holds for a rollback, which is the same nothing from the writer's side.
    let (live, mut mine) = Live::open("refusal");
    let schema = live.schema();
    let stock = live.field("product.stock");
    let available = live.derived("product.available");
    let mug = live.rows.mug;

    // Two handles on one directory, both believing the version the seed left.
    let mut theirs = live.reopen();
    assert_eq!(mine.version(), theirs.version());
    let cold = live.ask(&mut mine, "product.available", mug);
    assert_eq!(cold.value, Some(Value::Int(7)));
    assert_eq!(mine.answers().len(), 1, "one answer, on the losing handle");

    let mut window = Transaction::open(&mine);
    window.absorb(&[live.saw(&mine, "product.stock", mug)]);
    let mut rival = Transaction::open(&theirs);
    live.restock(&mut theirs, &mut rival, mug, 30);
    let receipt = rival
        .commit(&mut theirs, Some(&schema))
        .expect("the first to append wins by being first");
    assert_eq!(receipt.version, 2);
    assert_eq!(receipt.believed, 1);

    // What the winner made durable, in the vocabulary the graph answers in: the receipt carries the change set
    // rather than leaving a caller to re-derive it from the log.
    let changes = rival
        .changes()
        .expect("a commit knows what it made durable");
    assert_eq!(
        changes.changes().to_vec(),
        vec![Change::Cell {
            field: stock,
            obj: mug
        }]
    );
    assert_eq!(changes.sources().to_vec(), vec![Source::Field(stock)]);
    let product = live.symbol("shop.unit.product");
    let customer = live.symbol("shop.unit.customer");
    assert_eq!(
        changes.subjects(product),
        vec![mug],
        "the change names the instance it moved"
    );
    assert!(
        changes.subjects(customer).is_empty(),
        "and no instance of any other unit, whatever the graph later decides depends on it"
    );

    // The loser is refused before a byte is appended, and keeps everything it had derived.
    let log = live.scratch.bytes();
    live.restock(&mut mine, &mut window, mug, 11);
    let failure = window
        .commit(&mut mine, Some(&schema))
        .expect_err("and this one would overwrite a change it never saw");
    let error = match failure {
        Failure::Refused(error) => error,
        other => {
            panic!("a superseded version is a refusal, not a store or cache failure: {other:?}")
        }
    };
    assert_eq!(error.kind, TxKind::VersionConflict);
    assert_eq!(error.kind.code(), code::TX_VERSION_CONFLICT);
    assert_eq!(live.scratch.bytes(), log, "the refusal appended nothing");
    assert_eq!(
        mine.version(),
        1,
        "and did not move this handle's belief either"
    );
    assert!(
        window.changes().is_none(),
        "a window that never committed has no change set to name"
    );
    assert!(
        mine.answers().holds(available, Held::instance(mug)),
        "and the entry that survived is identified by its key, not merely counted: the answer the losing \
         handle derived is still on file"
    );

    let hits = mine.answers().hits();
    let dropped = mine.answers().dropped();
    let again = live.ask(&mut mine, "product.available", mug);
    assert_eq!(
        again.answered, 1,
        "the answer outlived a transaction that never happened"
    );
    assert_eq!(
        again.value,
        Some(Value::Int(7)),
        "and it is still true of the state this handle is on"
    );
    assert_eq!(mine.answers().hits() - hits, 1);
    assert_eq!(
        mine.answers().dropped(),
        dropped,
        "a refusal invalidated nothing, so nothing was dropped to be re-asked"
    );

    // A rollback is the same nothing, asked for rather than refused. The refused window left its write set
    // staged — a refusal is a position to retry or abandon, not an undo — so that is cleared first, and cleared
    // without the cache being told about any of it.
    assert_eq!(
        mine.staged().len(),
        1,
        "the loser's record is still on this handle"
    );
    assert_eq!(
        mine.abort(),
        1,
        "and abandoning the window discards it from the working half"
    );
    assert_eq!(mine.answers().len(), 1, "with no answer dropped to do it");
    let mut undone = Transaction::open(&mine);
    live.restock(&mut mine, &mut undone, mug, 44);
    assert_eq!(
        mine.staged().len(),
        1,
        "a fresh write set, on a fresh window"
    );
    let discarded = undone
        .rollback(&mut mine)
        .expect("a window may withdraw its own write set");
    assert_eq!(discarded, 1);
    assert!(mine.staged().is_empty(), "and it did");
    assert_eq!(mine.version(), 1, "the log was never asked");
    assert_eq!(
        mine.answers().len(),
        1,
        "and the cache was never told, because it had nothing to forget"
    );
    assert_eq!(mine.answers().dropped(), dropped);

    // Where a commit *did* happen, the answer dies — by its basis, at the next question, with no settle in
    // between. That is the other half of why invalidation is allowed to stay lazy.
    assert!(
        theirs.answers().is_empty(),
        "the winner never answered anything"
    );
    let other = live.ask(&mut theirs, "product.available", mug);
    assert_eq!(other.value, Some(Value::Int(27)), "thirty minus three");
    assert_eq!(other.answered, 0);
    assert_eq!(
        live.ask(&mut mine, "product.available", mug).value,
        Some(Value::Int(7)),
        "and this handle is not stale by accident: it is on version 1, which is what its own answers are true of"
    );
}

#[test]
fn an_answer_from_an_unacknowledged_version_is_refused() {
    // A cached answer is a claim about a state, so the version on it is part of the claim. Offering an answer
    // tagged with a version the log has not proved is offering a conclusion about a transaction a rival may
    // still prevent from existing, which would make a refused write look committed — the confusion milestone 5's
    // staging state exists to prevent. This is the only dependency failure that is the caller's own fault.
    let (live, mut store) = Live::open("unacknowledged");
    let schema = live.schema();
    let available = live.derived("product.available");
    let mug = live.rows.mug;
    let held = Held::instance(mug);

    let warm = live.ask(&mut store, "product.available", mug);
    assert_eq!(warm.value, Some(Value::Int(7)));
    let basis = store
        .answers()
        .get(available, held)
        .expect("an answer on file")
        .basis
        .clone();
    let hoped = store.version() + 1;
    assert_eq!(
        store.version(),
        1,
        "and the log is one version short of the state this answer is about"
    );

    let mut window = Transaction::open(&store);
    window.absorb(&[live.saw(&store, "product.stock", mug)]);
    live.restock(&mut store, &mut window, mug, 20);

    let early = Entry::new(Value::Int(17), basis.clone(), hoped);
    let failure = window
        .note_answer(&mut store, available, held, early)
        .expect_err("the version this answer describes does not exist yet");
    let error = match failure {
        Failure::Reactive(error) => error,
        other => panic!("a cache refusal is neither a store failure nor a decision: {other:?}"),
    };
    assert_eq!(error.kind, Kind::AnswerUncommitted);
    assert_eq!(error.kind.code(), code::DEP_ANSWER_UNCOMMITTED);
    assert!(
        error.kind.is_caller_fault(),
        "nothing moved in the state; a coordinator asked the cache to hold an answer too early"
    );
    assert_eq!(error.site, "store");
    assert_eq!(
        store
            .answers()
            .get(available, held)
            .expect("untouched")
            .value,
        Value::Int(7),
        "a refusal replaces nothing"
    );
    assert_eq!(store.answers().len(), 1);

    // The commit is the event that turns a hoped-for state into the state, and the same entry is then welcome.
    let receipt = window
        .commit(&mut store, Some(&schema))
        .expect("the window read its own version");
    assert_eq!(receipt.version, 2);
    let late = Entry::new(Value::Int(17), basis, store.version());
    window
        .note_answer(&mut store, available, held, late)
        .expect("the answer is now about a state the log acknowledged");
    assert_eq!(
        store
            .answers()
            .get(available, held)
            .expect("replaced")
            .value,
        Value::Int(17),
        "twenty minus three, which is the number the transaction made true"
    );

    // The runtime cannot reach this code, and the reason matters: a writing activation is refused caching
    // outright, and a `Store` tags an answer with the version it *is* on rather than one it hopes for. So the
    // only way to meet `UAR064` is to be a coordinator holding a transaction, which is who the hint is for.
    let code = vec![
        work(Op::Constant(Value::Int(25))),
        work(Op::Store(live.field("product.stock"))),
    ];
    let product = live.symbol("shop.unit.product");
    live.run(
        &mut store,
        &code,
        Focus::Instance(mug),
        &[Effect::Unit(product)],
    )
    .expect("a restock at the acknowledged version");
    assert!(
        store
            .answers()
            .get(available, held)
            .expect("still on file")
            .at
            <= store.version(),
        "a staged write moved no answer onto a version the log has not proved"
    );
    store
        .commit()
        .expect("and the write is durable on its own terms");
}

#[test]
fn a_plan_and_a_graph_from_different_definitions_are_not_run_together() {
    // An image carries its graph beside its plans, and the only thing that binds them is that they were built
    // from one definition. Edit one half and every symbol still resolves, both halves still run, and only the
    // order knows they came apart. Following the plan anyway would answer a consumer from an input one step
    // stale, so the schedule refuses (`UAR061`) — and the sibling failure, a closure too wide for the budget,
    // is *reported* rather than trimmed (`UAR060`), because a call that quietly skipped half its invalidation
    // would report success over answers it knows are stale.
    let reference = compiled();
    let line = symbol(&reference.ir, "shop.unit.line");
    let quantity = symbol(&reference.ir, "shop.prop.line.quantity");
    let line_total = derived(&reference.ir, "shop.prop.line.total");
    let spent = derived(&reference.ir, "shop.prop.customer.spent");

    // A stale artifact, edited rather than compiled: the plan that rebuilds a chain now lists it backwards, and
    // emits its instructions in that order too. Nothing else about it is wrong.
    let (artifact, operation) = an_edited_plan();

    let (stale, mut store) = Live::built("stale-plan", artifact, Limits::DEFAULT);
    let bo_line = stale.rows.bo_line;
    // The plan is a shop command, and a command runs its own gate before it reaches its writes, so the
    // caller has to hold what the definition asks for. The refusal this test is about is one instruction
    // past that gate.
    let clerk = stale.caller("clerk");
    let trap = stale
        .run_plan(
            &mut store,
            operation,
            &clerk,
            Focus::Instance(bo_line),
            &purchase(),
        )
        .expect_err("the plan asks for the sum before the lines it sums");
    assert_eq!(trap.kind, ExecKind::OrderDisagrees);
    assert_eq!(trap.kind.code(), code::DEP_ORDER_DISAGREES);
    assert_eq!(
        trap.op, "TX.RECOMPUTE",
        "the instruction that met the disagreement"
    );
    assert!(
        !trap.kind.is_caller_fault(),
        "the caller asked for what its own plan promised; the artifact is what is wrong"
    );
    assert!(trap.detail.contains("before"), "{}", trap.detail);
    assert!(
        trap.detail.contains("shop.prop"),
        "and it names the two derivations by path, not by identity: {}",
        trap.detail
    );
    assert!(
        {
            let order = stale.rt.image.graph.order();
            let at = |observer: Observer| {
                order
                    .iter()
                    .position(|node| *node == observer)
                    .expect("shop's graph orders every derivation it declares")
            };
            at(line_total) < at(spent)
        },
        "the graph still knows the right order, which is the only reason this was catchable"
    );
    assert!(
        store.staged().is_empty() && store.version() == 1,
        "a refused schedule is a failed call, so it changed no fact and invalidated no answer"
    );

    // The control, which is what makes the refusal a statement about the order rather than about the write: the
    // same operation, from an artifact that was compiled rather than edited, runs.
    let (sound, mut store) = Live::open("sound-plan");
    let clerk = sound.caller("clerk");
    let outcome = sound
        .run_plan(
            &mut store,
            operation,
            &clerk,
            Focus::Instance(bo_line),
            &purchase(),
        )
        .expect("the honest plan and the honest graph agree");
    assert!(outcome.recomputed >= 1, "{}", outcome.steps);
    store.commit().expect("and its write set is durable");

    // The budget's half. The widest write set shop can name is one line's quantity, which reaches a row at each
    // of three levels, so `--max-impact 1` is met by the closure rather than the call being allowed to shrink it.
    let (tight, mut store) = Live::bounded(
        "impact-budget",
        Limits {
            max_impact: 1,
            ..Limits::DEFAULT
        },
    );
    let code = vec![
        work(Op::Constant(Value::Int(9))),
        work(Op::Store(quantity)),
        work(Op::Recompute(line_total)),
    ];
    let trap = tight
        .run(
            &mut store,
            &code,
            Focus::Instance(bo_line),
            &[Effect::Unit(line)],
        )
        .expect_err("one answer is all this call may rebuild, and it owes three");
    assert_eq!(trap.kind, ExecKind::Impact);
    assert_eq!(trap.kind.code(), code::DEP_IMPACT_LIMIT);
    assert_eq!(
        trap.detail, "rebuilding what this write reached means 2 answer(s), past the 1 allowed",
        "the report says how far past, because a reader deciding whether to raise the budget needs the overrun"
    );
    assert!(
        tight
            .rt
            .image
            .graph
            .schedule(&tight.rt.ir, &Delta::new(), &[], 1, &store)
            .is_ok(),
        "an empty write set reaches nothing, so the budget is a ceiling on work and not a refusal to work"
    );
    assert!(
        store.staged().is_empty() && store.version() == 1,
        "reported rather than truncated: the call that could not do all of its rebuilding did none of it"
    );
    assert_eq!(
        store.answers().len(),
        0,
        "and no answer was left standing on a partial closure"
    );

    // The same call under the default budget, which is the other half of the remedy the hint offers.
    let (wide, mut store) = Live::open("wide-budget");
    let outcome = wide
        .run(
            &mut store,
            &code,
            Focus::Instance(bo_line),
            &[Effect::Unit(line)],
        )
        .expect("the default budget is clear of shop's widest write set");
    assert_eq!(outcome.recomputed, 1);
    let delta = Store::delta(store.staged());
    assert_eq!(wide.schedule(&store, &delta).reached(), 3);
    let hint = trap.diagnostic().hint.unwrap_or_default();
    assert!(
        hint.contains("--max-impact"),
        "a limit and a stale artifact have opposite remedies: {hint}"
    );
}

/// One dependency decision, whichever carrier brought it, reduced to what the band can be audited on.
///
/// The carriers are deliberately not one type, because the decisions are not one kind of thing. A schedule
/// problem is an instruction meeting a closure it cannot run, so it arrives as a [`Trap`] naming the opcode that
/// met it; a cache problem is a judgement about an answer this process is holding, so it arrives as an
/// [`Error`] naming the side that refused. An audit that could read only one of them would be an audit of two
/// fifths of the band.
struct Report {
    code: &'static str,
    /// `TX.RECOMPUTE` for a trap, `store` for a refusal: a report says what kind of thing went wrong before it
    /// says what went wrong.
    from: &'static str,
    detail: String,
    hint: String,
    severity: Severity,
    caller_fault: bool,
}

impl Report {
    fn met(trap: &Trap) -> Report {
        let diagnostic = trap.diagnostic();
        Report {
            code: trap.kind.code(),
            from: trap.op,
            detail: trap.detail.clone(),
            hint: diagnostic.hint.unwrap_or_default(),
            severity: diagnostic.severity,
            caller_fault: trap.kind.is_caller_fault(),
        }
    }

    fn refused(error: &Error) -> Report {
        let diagnostic = error.diagnostic();
        Report {
            code: error.kind.code(),
            from: error.site,
            detail: error.detail.clone(),
            hint: diagnostic.hint.unwrap_or_default(),
            severity: diagnostic.severity,
            caller_fault: error.kind.is_caller_fault(),
        }
    }
}

#[test]
fn the_dependency_band_reports_only_dependency_truth() {
    // The band's audit, from both ends: every reserved code is produced by a scenario that needs it, and nothing
    // outside the band is produced by a dependency decision. Each code is fired again here rather than collected
    // from the other scenarios in this file, because a test binary cannot read another test's findings — and
    // because having to re-derive a failure is the only proof that it is reachable at all.
    let mut fired: Vec<(&'static str, Report)> = Vec::new();

    // UAR060 — a closure wider than the budget, reported rather than trimmed.
    let (tight, mut store) = Live::bounded(
        "band-impact",
        Limits {
            max_impact: 1,
            ..Limits::DEFAULT
        },
    );
    let line = tight.symbol("shop.unit.line");
    let quantity = tight.field("line.quantity");
    let line_total = tight.derived("line.total");
    let code = vec![
        work(Op::Constant(Value::Int(9))),
        work(Op::Store(quantity)),
        work(Op::Recompute(line_total)),
    ];
    let trap = tight
        .run(
            &mut store,
            &code,
            Focus::Instance(tight.rows.bo_line),
            &[Effect::Unit(line)],
        )
        .expect_err("one line's quantity reaches a row at each of three levels, and one answer is all this call may rebuild");
    fired.push((code::DEP_IMPACT_LIMIT, Report::met(&trap)));

    // UAR061 — a plan whose order was built apart from the graph it ships beside.
    let (artifact, operation) = an_edited_plan();
    let (stale, mut store) = Live::built("band-order", artifact, Limits::DEFAULT);
    let clerk = stale.caller("clerk");
    let bo_line = stale.rows.bo_line;
    let trap = stale
        .run_plan(
            &mut store,
            operation,
            &clerk,
            Focus::Instance(bo_line),
            &purchase(),
        )
        .expect_err("the edited plan asks for the sum before the lines it sums");
    fired.push((code::DEP_ORDER_DISAGREES, Report::met(&trap)));

    // UAR062 — an answer handed to the cache by a caller rather than asked by an activation, then outlived by
    // the fact it was read from. The route it arrived by does not protect it: the basis is the expiry condition.
    let (live, mut store) = Live::open("band-stale");
    let product = live.symbol("shop.unit.product");
    let stock = live.field("product.stock");
    let reserved = live.field("product.reserved");
    let available = live.derived("product.available");
    let mug = live.rows.mug;
    let held = Held::instance(mug);
    let mut basis = Basis::new();
    basis.push(Part::cell(stock, mug, Some(Value::Int(10))));
    basis.push(Part::cell(reserved, mug, Some(Value::Int(3))));
    store
        .note_answer(
            available,
            held,
            Entry::new(Value::Int(7), basis, store.version()),
        )
        .expect("an answer at the acknowledged version is welcome");
    let restock = vec![
        work(Op::Constant(Value::Int(4))),
        work(Op::Store(stock)),
        work(Op::Recompute(available)),
    ];
    live.run(
        &mut store,
        &restock,
        Focus::Instance(mug),
        &[Effect::Unit(product)],
    )
    .expect("a restock");
    store.commit().expect("which the log then acknowledges");
    fired.push((
        code::DEP_ANSWER_STALE,
        Report::refused(
            &store
                .verify_answers(&mut |_, _| None)
                .expect_err("the cells this answer was read from no longer read the same"),
        ),
    ));

    // UAR063 — the basis holds, the answer is a lie, and no question can find it out.
    let (live, mut store) = Live::open("band-diverged");
    let quantity = live.field("line.quantity");
    let price = live.field("line.unit_price");
    let line_total = live.derived("line.total");
    let mug_line = live.rows.mug_line;
    let row = Held::instance(mug_line);
    let mut basis = Basis::new();
    basis.push(Part::cell(quantity, mug_line, Some(Value::Int(2))));
    basis.push(Part::cell(price, mug_line, Some(Value::decimal(1250, 2))));
    store
        .note_answer(
            line_total,
            row,
            Entry::new(Value::decimal(9999, 2), basis, store.version()),
        )
        .expect("nothing in the state contradicts this answer yet, so nothing refuses it");
    let truth: HashMap<(Observer, Held), Value> = [((line_total, row), Value::decimal(2500, 2))]
        .into_iter()
        .collect();
    fired.push((
        code::DEP_ANSWER_DIVERGED,
        Report::refused(
            &store
                .verify_answers(&mut |observer, held| truth.get(&(observer, held)).cloned())
                .expect_err("one declaration, one state, two answers"),
        ),
    ));

    // UAR064 — an answer about a version the log has not proved.
    let (live, mut store) = Live::open("band-version");
    let stock = live.field("product.stock");
    let reserved = live.field("product.reserved");
    let available = live.derived("product.available");
    let mug = live.rows.mug;
    let held = Held::instance(mug);
    let mut basis = Basis::new();
    basis.push(Part::cell(stock, mug, Some(Value::Int(10))));
    basis.push(Part::cell(reserved, mug, Some(Value::Int(3))));
    let hoped = store.version() + 1;
    fired.push((
        code::DEP_ANSWER_UNCOMMITTED,
        Report::refused(
            &store
                .note_answer(available, held, Entry::new(Value::Int(7), basis, hoped))
                .expect_err("the state this answer describes may never exist"),
        ),
    ));
    assert!(
        store.answers().is_empty(),
        "a refusal neither replaces an answer nor keeps the one it rejected"
    );

    // ---- the audit ----
    let band = code::DEPENDENCY;
    for (reserved, report) in &fired {
        assert!(
            band.contains(reserved),
            "{reserved} is not a reserved dependency code"
        );
        assert_eq!(
            report.code, *reserved,
            "the scenario written for {reserved} reported {} at {}",
            report.code, report.from
        );
        assert!(
            !code::MEMORY.contains(&report.code),
            "{reserved} was reported as a memory code"
        );
        assert!(
            !code::TRANSACTION.contains(&report.code),
            "{reserved} was reported as a transaction code"
        );
        assert!(
            !code::EXECUTION.contains(&report.code),
            "{reserved} was reported as an execution code"
        );
        assert!(
            code::ALL.contains(&report.code),
            "{reserved} is reported but not listed in `ALL`"
        );
        assert!(
            code::is_runtime(report.code),
            "{reserved} arrived as a compile-time finding, which no author's definition can cause"
        );
        assert_eq!(
            report.severity,
            Severity::Error,
            "{reserved}: a dependency refusal is never a warning"
        );
        assert!(!report.detail.is_empty(), "{reserved}: say what happened");
        assert!(
            !report.hint.is_empty(),
            "{reserved}: a refusal must say what to do about it"
        );
        assert!(
            !report.from.is_empty(),
            "{reserved}: say which instruction met it or which side refused it"
        );
    }
    let untriggered: Vec<&'static str> = band
        .iter()
        .copied()
        .filter(|code| !fired.iter().any(|(fired, _)| fired == code))
        .collect();
    assert!(
        untriggered.is_empty(),
        "reserved dependency codes no decision ever reports: {untriggered:?}"
    );
    assert_eq!(
        fired.len(),
        band.len(),
        "one scenario per reserved code, and a scenario that fires two codes is two scenarios"
    );

    // The band is exactly what the two carriers can report, which is the stronger half of the claim: a sixth
    // code could not be produced by anything in this build, so a report of one is a contradiction rather than a
    // finding. And nothing in the `UAR06x` range sits in another band's list, so a code cannot be parked here to
    // escape the engine that owns it.
    let mut carried: Vec<&'static str> =
        vec![ExecKind::Impact.code(), ExecKind::OrderDisagrees.code()];
    carried.extend([
        Kind::AnswerStale.code(),
        Kind::AnswerDiverged.code(),
        Kind::AnswerUncommitted.code(),
    ]);
    carried.sort_unstable();
    let mut reserved: Vec<&'static str> = band.to_vec();
    reserved.sort_unstable();
    assert_eq!(
        carried, reserved,
        "the dependency band is neither wider nor narrower than what can report it"
    );
    let sixx: Vec<&'static str> = code::ALL
        .iter()
        .copied()
        .filter(|code| code.starts_with("UAR06"))
        .collect();
    assert_eq!(
        sixx,
        band.to_vec(),
        "the UAR06x range holds no code the dependency band does not claim"
    );
    let mut numbers: Vec<u32> = band
        .iter()
        .map(|code| {
            code.trim_start_matches("UAR")
                .parse()
                .expect("digits after UAR")
        })
        .collect();
    numbers.sort_unstable();
    assert_eq!(
        numbers,
        (60..=64).collect::<Vec<u32>>(),
        "the dependency band is UAR060 to UAR064 with no gaps"
    );
    assert!(
        band.windows(2).all(|pair| pair[0] < pair[1]),
        "the band is listed in code order"
    );

    // Which carrier brought it is part of the band's design rather than an accident of these scenarios: two
    // schedule problems an instruction met, three judgements about an answer no instruction owns.
    let carriers: Vec<&str> = fired.iter().map(|(_, report)| report.from).collect();
    assert_eq!(
        carriers,
        vec!["TX.RECOMPUTE", "TX.RECOMPUTE", "store", "store", "store"],
        "{carriers:?}"
    );
    let blame: Vec<&'static str> = fired
        .iter()
        .filter(|(_, report)| report.caller_fault)
        .map(|(code, _)| *code)
        .collect();
    assert_eq!(
        blame,
        vec![code::DEP_ANSWER_UNCOMMITTED],
        "only a coordinator that ordered its own calls wrongly can fix what it was refused"
    );

    // And the band is silent about a healthy cache, which is what makes one of these codes a finding rather
    // than a tax: the same pass that caught the stale answer and the lie above finds nothing to report.
    let (well, mut store) = Live::open("band-clear");
    let mug = well.rows.mug;
    well.ask(&mut store, "product.available", mug);
    store
        .verify()
        .expect("both derived structures, and the state against its own write set");
    store
        .verify_answers(&mut |_, _| None)
        .expect("and no answer on file is stale, diverged or unacknowledged");
    assert_eq!(store.answers().len(), 1);
    assert_eq!(
        store.answers().dropped(),
        0,
        "an answer that is served rather than refused is dropped by nothing"
    );
}
