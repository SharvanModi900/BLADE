//! Milestone 7 integration: the Experience Engine, met from outside the crate.
//!
//! # What is proved here that `src/experience/`'s own tests cannot
//!
//! The in-file tests in [`uar::experience`] lay frames out from [`Repaint`]s the test wrote by hand, which is the
//! right way to test arithmetic about widths. This file does the opposite: it takes the *real* shop, compiles it,
//! seeds a real state, runs a real activation whose only work is `UI.RENDER`, and then asks what a person would
//! see. Six claims need that:
//!
//! * **the tree is the declaration** — a view's nodes come out in declared order with declared labels, and the
//!   elements that bind nothing answer a label rather than a value;
//! * **identity survives an edit** — the [`Site`] of `availability` is the same site in a definition with a node
//!   inserted above it, which is the promise `ElementWire` makes and a position cannot keep;
//! * **a repaint covers the rows a write reached** — one mug restocked moves one row of the availability column,
//!   and the other product's row is *absent* rather than present-and-stale;
//! * **presentation changed owner and not output** — the strings [`paint::shows`] produces are the strings the
//!   execution engine used to print itself, on the same call over the same state;
//! * **a frame holds nothing durable** — painting a committed store leaves its journal byte-identical and its
//!   version unmoved, because the `Experience` region is `Rebuilt` and a screen position written to the log would
//!   be derived data on disk;
//! * **a press leaves the frame the log holds** — since milestone 8G a button can change a state, and the frame
//!   painted in the same process afterwards is the frame a second, read-only handle paints from the journal: the
//!   sweep runs before the picture, so a pressed row cannot show the number the write replaced.
//!
//! Two further things are owned here rather than in `src/experience/`: the comparison `uar ui --diff` prints, since
//! a frame measured against an unchanged painting of itself must report nothing moved, and the band audit that both
//! reserved codes fire on a real frame of a real view and belong to no other engine.
//!
//! `uar ui` proves one frame through a process, and `tests/cli.rs` asserts that. What belongs here is the library
//! surface, because a caller that embeds the runtime never sees the command line: the text a frame prints and the
//! JSON it emits are both downstream of these types, and if `experience` were only usable from `cli` it should
//! have been a `cli` module rather than a subsystem.
//!
//! # Why the state is seeded directly
//!
//! The same reason as `tests/execution.rs`: the surface format declares an operation's signature and footprint but
//! has no body syntax, so no compiled plan emits `MEM.CREATE` or `MEM.STORE`. Seeding therefore goes through
//! [`Host`] — the boundary the engine itself reads and writes through — and the writes this file needs are
//! hand-built instruction sequences. Nothing about a frame depends on who put the rows there.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use uar::Artifact;
use uar::compiler::image::{Instr, Op};
use uar::definition::ir::{ApplicationIr, Effect, ElementKind, ViewKind};
use uar::dependency::Observer;
use uar::diagnostic::{Loc, code};
use uar::execution::{
    Caller, Cell, Engine, Focus, Host, Limits, LiveState, Outcome, Repaint, Request, Runtime, Trap,
};
use uar::experience::paint;
use uar::experience::{Ask, Column, DEFAULT_WIDTH, Frame, Kind, Line, Tree};
use uar::identity::ObjId;
use uar::lifecycle::{Opening, startup};
use uar::memory::{Store, StoreHeader};
use uar::value::Value;

/// shop, compiled. Not the subject of these tests, but the only honest source of a view's declaration.
fn artifact() -> Artifact {
    let source =
        std::fs::read_to_string(shop_path()).expect("the shop example ships with the crate");
    let (artifact, diagnostics) = uar::build_verbose(&source);
    assert!(
        !diagnostics.has_errors(),
        "shop must build: {:?}",
        diagnostics.items()
    );
    artifact.expect("an accepted definition produces an artifact")
}

fn shop_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/shop.uar")
}

fn loaded() -> Runtime {
    Runtime::new(artifact()).expect("shop's artifact loads")
}

/// A view by its declared name, as a frame takes it.
fn tree(ir: &ApplicationIr, name: &str) -> Tree {
    let view = ir
        .view_by_name(name)
        .unwrap_or_else(|| panic!("shop declares a view named {name}"));
    Tree::build(ir, view.id).expect("a declared view builds its own tree")
}

/// A shelf: two listed products, one of which has something on hand.
///
/// The numbers are the ones `tests/execution.rs` seeds, so one state means the same thing in both files — seven
/// available out of ten held and three reserved, and a cup that sold out.
struct Shelf {
    rt: Runtime,
    state: LiveState,
    mug: ObjId,
    cup: ObjId,
}

impl Shelf {
    fn open() -> Shelf {
        Shelf::on(Engine::Interpreter)
    }

    fn on(engine: Engine) -> Shelf {
        let rt = loaded().configure(engine, Limits::DEFAULT);
        let product = rt.unit("product").expect("shop declares a product unit");
        let mut state = LiveState::new();
        let mug = state.create(product);
        let cup = state.create(product);
        for (row, sku, name, price, stock, reserved, listed) in [
            (mug, "MUG-1", "Mug", 1250, 10, 3, true),
            // Unlisted at zero, exactly as `tests/execution.rs` seeds it: the shop's own rule,
            // `not listed or price > 0.00`, holds because of its first half, and a call the paint follows
            // verifies that rule over every product.
            (cup, "CUP-2", "Cup", 0, 0, 0, false),
        ] {
            put(&rt, &mut state, row, "product.sku", Value::text(sku));
            put(&rt, &mut state, row, "product.name", Value::text(name));
            put(
                &rt,
                &mut state,
                row,
                "product.price",
                Value::decimal(price, 2),
            );
            put(&rt, &mut state, row, "product.stock", Value::Int(stock));
            put(
                &rt,
                &mut state,
                row,
                "product.reserved",
                Value::Int(reserved),
            );
            put(&rt, &mut state, row, "product.listed", Value::Bool(listed));
        }
        Shelf {
            rt,
            state,
            mug,
            cup,
        }
    }

    fn field(&self, path: &str) -> uar::identity::SymbolId {
        self.rt
            .field(path)
            .unwrap_or_else(|| panic!("'{path}' is not a field in shop.uar"))
    }

    fn symbol(&self, path: &str) -> uar::identity::SymbolId {
        self.rt
            .symbol(path)
            .unwrap_or_else(|| panic!("'{path}' is not a concept in shop.uar"))
    }

    /// Ask the machine what a view shows, with no write set at all: the activation `uar ui` runs.
    ///
    /// One instruction per declared node, in tree order, and no effects — the paint is the whole program, which is
    /// what makes it a read instead of a call wearing a hat. Returns the tree, the repaints and the unit's rows,
    /// which are the three things [`Frame::compose`] asks for.
    fn paints(&mut self, name: &str) -> (Tree, Vec<Repaint>, Vec<ObjId>) {
        let tree = tree(&self.rt.ir, name);
        let code: Vec<Instr> = tree
            .nodes()
            .iter()
            .map(|node| Instr {
                op: Op::Render(Observer::Element(node.element)),
                at: Loc::Whole,
            })
            .collect();
        let outcome = self
            .rt
            .invoke(
                &mut self.state,
                &Caller::none(),
                &Request {
                    operation: None,
                    code: &code,
                    program: None,
                    focus: Focus::Whole,
                    args: Vec::new(),
                    effects: &[],
                },
            )
            .expect("a paint needs no capability and writes nothing");
        let rows = self.state.members(tree.unit);
        (tree, outcome.rendered, rows)
    }

    /// One hand-built sequence: the writes it declares and the focus it runs at are the caller's, which is how a
    /// test reaches an instruction the surface syntax cannot yet emit.
    fn invoke(
        &mut self,
        code: &[Instr],
        focus: Focus,
        effects: &[Effect],
    ) -> Result<Outcome, Trap> {
        self.rt.invoke(
            &mut self.state,
            &Caller::none(),
            &Request {
                operation: None,
                code,
                program: None,
                focus,
                args: Vec::new(),
                effects,
            },
        )
    }
}

fn put(rt: &Runtime, state: &mut LiveState, obj: ObjId, path: &str, value: Value) {
    let field = rt
        .field(path)
        .unwrap_or_else(|| panic!("'{path}' is not a field in shop.uar"));
    state.write(obj, field, value);
}

/// The same view painted and laid out at the ask everything else defaults to.
fn frame(shelf: &mut Shelf, name: &str) -> Frame {
    let (tree, repaints, rows) = shelf.paints(name);
    Frame::compose(&shelf.rt.ir, &tree, &repaints, &rows, &Ask::default())
        .unwrap_or_else(|error| panic!("{name} refused its own default frame: {error}"))
}

#[test]
fn a_view_builds_a_tree_of_its_declared_elements_in_order() {
    let rt = loaded();
    let ir = &rt.ir;

    // The counter: a heading, a table over the unit, one status, two buttons — exactly as `shop.uar` declares
    // them, in that order, because a frame is the declaration and not a re-reading of it.
    let counter = tree(ir, "counter");
    assert_eq!(counter.name, "counter");
    assert_eq!(counter.kind, ViewKind::List);
    assert_eq!(
        counter.unit,
        rt.unit("product").expect("product is declared")
    );
    let kinds: Vec<ElementKind> = counter.nodes().iter().map(|node| node.kind).collect();
    assert_eq!(
        kinds,
        vec![
            ElementKind::Heading,
            ElementKind::Table,
            ElementKind::Status,
            ElementKind::Button,
            ElementKind::Button,
        ]
    );
    let labels: Vec<&str> = counter
        .nodes()
        .iter()
        .map(|node| node.label.as_str())
        .collect();
    assert_eq!(
        labels,
        vec![
            "Stock on hand",
            "grid",
            "availability",
            "Add stock",
            "Record purchase",
        ],
        "a declared label is used as written, and an unlabelled element is named by its identity's tail"
    );

    // Which nodes a frame may draw values out of, and which it may only draw as named.
    let presents: Vec<&str> = counter
        .nodes()
        .iter()
        .filter(|node| node.presents())
        .map(|node| node.label.as_str())
        .collect();
    assert_eq!(
        presents,
        vec!["grid", "availability"],
        "a heading answers its label and a button invokes an operation, so neither is a column"
    );
    assert_eq!(
        counter
            .nodes()
            .iter()
            .filter(|node| node.unit.is_none())
            .count(),
        3,
        "the same rule `UI.RENDER` asks: no unit, no rows to paint"
    );
    assert!(
        counter.editable().is_empty(),
        "the counter displays; the price tag is the view that edits"
    );

    // The price tag: three fields and a button, one field writable.
    let tag = tree(ir, "price_tag");
    assert_eq!(tag.kind, ViewKind::Form);
    let fields: Vec<(&str, bool)> = tag
        .nodes()
        .iter()
        .map(|node| (node.label.as_str(), node.writable))
        .collect();
    assert_eq!(
        fields,
        vec![
            ("sku", false),
            ("price", true),
            ("available", false),
            ("Set price", false),
        ]
    );
    assert_eq!(
        tag.editable()
            .iter()
            .map(|node| node.label.as_str())
            .collect::<Vec<_>>(),
        vec!["price"],
        "a frame marks the field the caller may change, so it has to know which one that is"
    );
    assert_eq!(tag.bound().len(), 3, "and the button binds nothing");
}

#[test]
fn focus_survives_a_node_inserted_above_it() {
    // Two documents, one declaration apart. This is the `ElementWire` promise paid: an element needs a name so
    // that inserting a node above it does not move the state that belonged to it.
    let source =
        std::fs::read_to_string(shop_path()).expect("the shop example ships with the crate");
    let anchor = r#"{ "kind": "status", "name": "availability", "bind": "available" },"#;
    assert!(
        source.contains(anchor),
        "this test edits the shipped shop, so the line it edits has to be there"
    );
    let notice = r#"{ "kind": "heading", "name": "notice", "label": "New this week" }, "#;
    let grown = source.replace(anchor, &format!("{notice}{anchor}"));

    let before = uar::compile(&source).expect("shop compiles");
    let after = uar::compile(&grown).expect("one more heading still compiles");
    let plain = tree(&before, "counter");
    let edited = tree(&after, "counter");

    let element = plain
        .nodes()
        .iter()
        .find(|node| node.label == "availability")
        .expect("the counter binds availability")
        .element;
    assert_eq!(plain.position(element), Some(2));
    assert_eq!(
        edited.position(element),
        Some(3),
        "its slot moved, which is the whole hazard a position would have to carry"
    );

    let row = ObjId::new(plain.unit, 4);
    assert_eq!(
        plain.site(element, Some(row)),
        edited.site(element, Some(row)),
        "the site the caller was standing on survives the edit"
    );
    assert_eq!(
        plain.site(element, None),
        edited.site(element, None),
        "including before any row was chosen"
    );
    // The other half of the promise: pointing at a node the older view never declared is refused rather than
    // quietly aimed at whatever shares its slot.
    let inserted = edited.nodes()[2].element;
    assert_eq!(
        plain.site(inserted, None),
        None,
        "the new heading has no site in the tree that never declared it"
    );
}

#[test]
fn a_list_view_lays_one_column_per_binding() {
    let mut shelf = Shelf::open();
    // A `list` is a table: one header line and one line per row, with the row's identity beside it so a reader can
    // tell two lookalike rows apart.
    let counter = frame(&mut shelf, "counter");
    assert_eq!(
        counter.drawn(),
        vec![
            "view counter (list) of shop.unit.product".to_string(),
            "  Stock on hand".to_string(),
            "  grid  2 row(s)".to_string(),
            "   row                  availability".to_string(),
            format!("   {}             7", shelf.mug),
            format!("   {}             0", shelf.cup),
            "  [Add stock]".to_string(),
            "  [Record purchase]".to_string(),
            "  2 row(s)".to_string(),
        ],
        "seven of ten held less three reserved, derived and never stored"
    );
    assert_eq!((counter.shown, counter.total), (2, 2));
    assert_eq!(
        counter.columns(),
        &[Column {
            label: "availability".to_string(),
            width: 12,
        }],
        "the view owns one column, as wide as its widest answer"
    );
    assert!(
        matches!(counter.lines()[2], Line::Table { .. }),
        "the rows arrive as a table and not as text a caller has to re-parse: {:?}",
        counter.lines()
    );
}

#[test]
fn a_form_view_lays_one_row_per_field() {
    let mut shelf = Shelf::open();
    // The same unit, the same state, the same bindings, a different declared kind: a `form` is a card, one field
    // per line for one row, with the writable one marked and a note saying what the marker means. Before this
    // milestone both views printed the same comma-separated sentence, because `ViewKind` was declared and never
    // read by anything.
    let tag = frame(&mut shelf, "price_tag");
    assert_eq!(
        tag.drawn(),
        vec![
            "view price_tag (form) of shop.unit.product".to_string(),
            format!("  row {}", shelf.mug),
            "  sku        MUG-1".to_string(),
            "  price*     12.50".to_string(),
            "  available  7".to_string(),
            "  [Set price]".to_string(),
            "  * the caller may edit this field".to_string(),
            "  2 row(s)".to_string(),
        ]
    );
    assert!(
        tag.columns().is_empty(),
        "a card has fields, not columns: {:?}",
        tag.columns()
    );

    // A card shows the first row it was shown unless the caller names one, and naming a later row changes which
    // row it draws without changing the shape.
    let (tree, repaints, rows) = shelf.paints("price_tag");
    let ask = Ask {
        select: Some(1),
        width: DEFAULT_WIDTH,
    };
    let other =
        Frame::compose(&shelf.rt.ir, &tree, &repaints, &rows, &ask).expect("row 1 is shown");
    assert_eq!(
        other.drawn()[1],
        format!("  row {}", shelf.cup),
        "the selection picks the row"
    );
    assert_eq!(
        other.drawn()[2..6],
        [
            "  sku        CUP-2".to_string(),
            "  price*     0.00".to_string(),
            "  available  0".to_string(),
            "  [Set price]".to_string(),
        ],
        "and the card's fields follow it, one row of the state rather than one row of the definition"
    );
}

#[test]
fn a_cell_wider_than_its_column_is_cut_and_marked() {
    let mut shelf = Shelf::open();
    let (tree, repaints, rows) = shelf.paints("counter");
    let ir = &shelf.rt.ir;

    // Narrow but legal: the widest view column pays for the terminal, and a header that no longer fits says so
    // with `~` rather than pretending to be short. An ASCII marker is deliberate — a box-drawing character would
    // make a frame depend on where it was printed.
    let narrow = Frame::compose(ir, &tree, &repaints, &rows, &Ask::fitting(30))
        .expect("thirty characters is enough for one column");
    let drawn = narrow.drawn();
    assert!(
        drawn[3].ends_with("avail~"),
        "the header was cut and marked, met {:?}",
        drawn[3]
    );
    assert_eq!(
        narrow.columns(),
        &[Column {
            label: "availability".to_string(),
            width: 6,
        }],
        "the width the frame settled on is reported, so a caller never counts characters to find out"
    );
    // The ask bounds the columns, which are the part of a table that can be squeezed. The title is not a column:
    // it names the view and the unit, and cutting either would leave a reader holding a frame that no longer says
    // what it is showing.
    assert!(
        drawn[3..6].iter().all(|line| line.chars().count() <= 30),
        "the table kept the promise it was given: {drawn:?}"
    );
    assert_eq!(
        drawn[0], "view counter (list) of shop.unit.product",
        "a title is never cut, however narrow the ask"
    );
    assert!(
        drawn[4].ends_with('7') && drawn[5].ends_with('0'),
        "a cut column still carries each row's value: {drawn:?}"
    );
}

#[test]
fn a_frame_that_cannot_fit_is_refused() {
    let mut shelf = Shelf::open();
    let (tree, repaints, rows) = shelf.paints("counter");

    // Past the floor there is nothing left to give up, and the frame is refused instead of printed unreadable. The
    // number in the message is the whole line, because the marker and row-identity columns belong to the frame and
    // are never squeezed: reporting only the view's own widths would name a width that had already been honoured,
    // which reads as the renderer disagreeing with itself.
    let refused = Frame::compose(&shelf.rt.ir, &tree, &repaints, &rows, &Ask::fitting(14))
        .expect_err("fourteen characters cannot hold a nineteen-character identity and a marker");
    assert_eq!(refused.kind, Kind::TooWide);
    assert_eq!(refused.diagnostic().code, code::UI_FRAME_TOO_WIDE);
    assert!(
        refused.is_caller_fault(),
        "the width asked for is the caller's to change"
    );
    assert!(
        refused.detail.contains("28 characters") && refused.detail.contains("only 14"),
        "{refused}"
    );
}

#[test]
fn selecting_a_row_the_frame_does_not_show_is_refused() {
    let mut shelf = Shelf::open();
    let (counter, repaints, rows) = shelf.paints("counter");
    let ir = &shelf.rt.ir;

    // Both shown rows are nameable, and the ask is validated against the frame rather than against the unit.
    for at in [0, 1] {
        let ask = Ask {
            select: Some(at),
            width: DEFAULT_WIDTH,
        };
        Frame::compose(ir, &counter, &repaints, &rows, &ask)
            .unwrap_or_else(|error| panic!("row {at} is shown, and was refused: {error}"));
    }
    let stale = Frame::compose(
        ir,
        &counter,
        &repaints,
        &rows,
        &Ask {
            select: Some(5),
            width: DEFAULT_WIDTH,
        },
    )
    .expect_err("the frame shows two rows, so a sixth is a mistake about this frame");
    assert_eq!(stale.kind, Kind::SelectStale);
    assert_eq!(stale.diagnostic().code, code::UI_SELECT_STALE);
    assert!(stale.is_caller_fault(), "the ask is the caller's to change");
    assert!(
        stale.detail.contains("this frame shows 2 row(s)"),
        "the refusal says what the frame showed: {stale}"
    );

    // An empty state is not a refusal. There is nothing to select, and the honest frame says so: the declarations
    // survive and the values do not, because no row exists to answer for.
    let empty = LiveState::new();
    let bare = tree(ir, "counter");
    let frame = Frame::compose(ir, &bare, &[], &empty.members(bare.unit), &Ask::default())
        .expect("a view of an empty unit is still a view");
    assert_eq!(
        frame.drawn().last().expect("a closing note"),
        "  no row to show"
    );
    assert_eq!((frame.shown, frame.total), (0, 0));
}

#[test]
fn the_repaint_reports_only_the_rows_a_write_reached() {
    // The milestone's whole argument in one frame. A hand-built `MEM.STORE` — the sequence an operation body will
    // emit once the surface format has bodies — writes one mug's stock, and the paint that follows it in the same
    // activation answers that row and no other. Both machines, because a repaint may not depend on which of them
    // retired the instruction.
    for engine in [Engine::Interpreter, Engine::Bytecode] {
        let mut shelf = Shelf::on(engine);
        let product = shelf.symbol("shop.unit.product");
        let code = vec![
            Instr {
                op: Op::Pin(shelf.symbol("shop.op.add_stock")),
                at: Loc::Whole,
            },
            Instr {
                op: Op::Constant(Value::Int(15)),
                at: Loc::Whole,
            },
            Instr {
                op: Op::Store(shelf.field("product.stock")),
                at: Loc::Whole,
            },
            Instr {
                op: Op::Render(Observer::Element(shelf.symbol("shop.element.counter.grid"))),
                at: Loc::Whole,
            },
            Instr {
                op: Op::Render(Observer::Element(
                    shelf.symbol("shop.element.counter.availability"),
                )),
                at: Loc::Whole,
            },
        ];
        let effects = [Effect::Unit(product)];
        let outcome = shelf
            .invoke(&code, Focus::Instance(shelf.mug), &effects)
            .unwrap_or_else(|trap| {
                panic!("{engine:?} refused a declared write and a repaint: {trap}")
            });

        let tree = tree(&shelf.rt.ir, "counter");
        let rows = shelf.state.members(tree.unit);
        let frame = Frame::compose(
            &shelf.rt.ir,
            &tree,
            &outcome.rendered,
            &rows,
            &Ask::default(),
        )
        .expect("one row is a frame");
        let drawn = frame.drawn();

        assert_eq!((frame.shown, frame.total), (1, 2), "{drawn:?}");
        assert_eq!(
            drawn.last().expect("the closing note"),
            "  1 of 2 row(s)",
            "narrowing is visible without any structured report"
        );
        assert!(
            drawn
                .iter()
                .all(|line| !line.contains(&shelf.cup.to_string())),
            "the row the write never reached is absent, not present-and-stale: {drawn:?}"
        );
        assert!(
            drawn
                .iter()
                .any(|line| line.contains(&shelf.mug.to_string()) && line.ends_with("12")),
            "fifteen held less three reserved is twelve, derived in the activation that wrote it: {drawn:?}"
        );
        assert_eq!(
            drawn[2], "  grid  2 row(s)",
            "a whole-table answer is not narrowed, because it was never about one row"
        );
    }
}

#[test]
fn a_report_line_says_what_it_said_before_the_renderer_existed() {
    // `Frame::render` used to hand back a `Vec<(SymbolId, String)>`, formatting each answer itself behind a
    // comment apologising for the missing engine. These are the strings that carried, from the same call over the
    // same state, which `tests/execution.rs` used to assert in exactly this shape: milestone 7 moved the rule into
    // `experience` and was allowed to change nothing else.
    let mut shelf = Shelf::open();
    let caller = Caller::holding(vec![
        shelf.rt.capability("clerk").expect("shop declares a clerk"),
    ]);
    let outcome = shelf
        .rt
        .run(
            "add_stock",
            &[("sku", Value::text("MUG-1")), ("quantity", Value::Int(5))],
            &mut shelf.state,
            &caller,
        )
        .expect("a clerk restocks a mug");
    let lines: Vec<String> = outcome
        .rendered
        .iter()
        .map(|repaint| {
            format!(
                "{} = {}",
                shelf
                    .rt
                    .ir
                    .symbols
                    .path(repaint.element)
                    .expect("a repaint names a declared element"),
                paint::shows(repaint)
            )
        })
        .collect();
    assert_eq!(
        lines,
        vec![
            "shop.element.counter.grid = 2 row(s)",
            "shop.element.price_tag.price = ",
            "shop.element.price_tag.sku = ",
            "shop.element.counter.availability = 12",
            "shop.element.price_tag.available = 12",
        ],
        "five repaints, in plan order, each reading as the execution engine once read it"
    );
    // What a frame does with the same answers is a different claim, owned by `layout`: a table bound to a unit is
    // one line about the table, and a per-row binding is one column of it.
    let per_row: Vec<&[(ObjId, Cell)]> = outcome.rendered.iter().filter_map(paint::rows).collect();
    assert_eq!(per_row.len(), 4, "four bindings answer per row: {lines:?}");
    // The shop's operations state bodies as of milestone 8A, so this call has a write set — one cell of one
    // product — and a binding whose value that cell cannot move answers no row at all. Two empty columns and
    // two single-value ones is the milestone-7 narrowing promise carrying a real body, not a whole table handed
    // over as the safe guess, which is what it looked like while every plan was bodiless.
    assert_eq!(
        per_row
            .iter()
            .map(|cells| cells.len())
            .collect::<Vec<usize>>(),
        vec![0, 0, 1, 1],
        "the two bindings this call's write moved answer one row each, the two it left alone answer none: {lines:?}"
    );
}

#[test]
fn a_frame_holds_nothing_durable() {
    // `memory::Region::Experience` is `Derived` and `Rebuilt`, which is a promise about the file: painting a frame
    // cannot change a state, and a frame asked for twice is one frame. Checked against the journal's own bytes,
    // because an unchanged version would also be reported by a store that had been rewritten and truncated back.
    let rt = loaded();
    let dir = Scratch::new();
    let header = StoreHeader::of(rt.ir.app.id, rt.ir.app.version);
    let mut store =
        Store::create(dir.path(), &header).expect("a store initializes in an empty directory");
    let product = rt.unit("product").expect("shop declares a product unit");
    for (sku, stock, reserved) in [("MUG-1", 10, 3), ("CUP-2", 0, 0)] {
        let row = store.create(product);
        for (path, value) in [
            ("product.sku", Value::text(sku)),
            ("product.name", Value::text(sku)),
            ("product.price", Value::decimal(1250, 2)),
            ("product.stock", Value::Int(stock)),
            ("product.reserved", Value::Int(reserved)),
            ("product.listed", Value::Bool(true)),
        ] {
            put_store(&rt, &mut store, row, path, value);
        }
    }
    store.commit().expect("the shelf is one transaction");
    let journal = journal_bytes(dir.path());
    let version = store.version();

    let counter = tree(&rt.ir, "counter");
    let code: Vec<Instr> = counter
        .nodes()
        .iter()
        .map(|node| Instr {
            op: Op::Render(Observer::Element(node.element)),
            at: Loc::Whole,
        })
        .collect();
    let ask = Ask::default();
    let first = paint(&rt, &mut store, &counter, &code, &ask);
    let second = paint(&rt, &mut store, &counter, &code, &ask);

    assert_eq!(first, second, "one frame, asked for twice, is one frame");
    assert_eq!(
        store.version(),
        version,
        "a paint has no write set, so the store it read is the store it left"
    );
    assert_eq!(
        journal_bytes(dir.path()),
        journal,
        "not one byte was appended"
    );
    assert!(store.staged().is_empty(), "and nothing was staged");
    assert_eq!(
        store.commits(),
        1,
        "the paint committed nothing of its own: a screen position on the log would be derived data on disk"
    );
    assert_eq!(
        first.drawn().last().expect("a closing note"),
        "  2 row(s)",
        "the frame came from the committed state the log proves"
    );
}

#[test]
fn a_press_paints_the_frame_the_commit_deserves() {
    // 8G's press walked through the library instead of a process: startup, one activation, the operation the
    // button declares, the commit, the sweep, the frame. The claim is the one a frame makes about a write it has
    // just done — the picture painted beside the commit is the picture the log shows the next reader. A press that
    // painted from what the activation still held would be a renderer decorating a write, and it would drift from
    // a second handle on the same journal, which is what the last assertion forbids.
    let rt = loaded();
    let dir = Scratch::new();
    let mut opened = startup(&rt.ir, dir.path(), Opening::ACT)
        .expect("a press brings a directory up as a store");
    let product = rt.unit("product").expect("shop declares a product unit");
    {
        let store = opened.store_mut();
        for (sku, stock, reserved) in [("MUG-1", 10, 3), ("CUP-2", 0, 0)] {
            let row = store.create(product);
            for (path, value) in [
                ("product.sku", Value::text(sku)),
                ("product.name", Value::text(sku)),
                ("product.price", Value::decimal(1250, 2)),
                ("product.stock", Value::Int(stock)),
                ("product.reserved", Value::Int(reserved)),
                ("product.listed", Value::Bool(true)),
            ] {
                put_store(&rt, store, row, path, value);
            }
        }
        store.commit().expect("the shelf is one transaction");
    }

    let counter = tree(&rt.ir, "counter");
    let code: Vec<Instr> = counter
        .nodes()
        .iter()
        .map(|node| Instr {
            op: Op::Render(Observer::Element(node.element)),
            at: Loc::Whole,
        })
        .collect();
    let ask = Ask::default();
    let held = paint(&rt, opened.store_mut(), &counter, &code, &ask);
    assert!(
        held.drawn().iter().any(|line| line.ends_with(" 7")),
        "ten held less three reserved is seven before the button is pressed: {:?}",
        held.drawn()
    );

    let caller = Caller::holding([rt.capability("clerk").expect("shop declares a clerk")]);
    let receipt = {
        let mut window = opened.activate();
        let outcome = rt
            .run(
                "add_stock",
                &[("sku", Value::text("MUG-1")), ("quantity", Value::Int(5))],
                window.store_mut(),
                &caller,
            )
            .expect("a clerk restocking a row that exists is not refused");
        window.absorb(&outcome.trace);
        assert_eq!(window.staged(), 1, "the button writes one cell");
        let receipt = window.commit().expect("the press commits");
        // Swept before any frame is painted, from the schedule the durable changes oblige — the same order and
        // the same impact budget `uar run` spends, so the two commands cannot owe the graph different work.
        let graph = &rt.image.graph;
        let schedule = graph
            .schedule(
                &rt.ir,
                &receipt.changes,
                graph.order(),
                rt.limits.max_impact,
                window.store(),
            )
            .expect("restocking one row reaches the answer that row binds");
        let dropped = window.store_mut().settle(&schedule.answers());
        assert!(
            schedule.reached() >= 1 && dropped <= schedule.reached(),
            "{schedule:?} reached {}/{} answer(s)",
            dropped,
            schedule.reached()
        );
        receipt
    };
    assert_eq!(receipt.records, 1, "{receipt:?}");
    assert_eq!(receipt.version, 2, "one commit, one version: {receipt:?}");

    let pressed = paint(&rt, opened.store_mut(), &counter, &code, &ask);
    assert!(
        pressed.drawn().iter().any(|line| line.ends_with("12")),
        "ten plus five less three reserved: {:?}",
        pressed.drawn()
    );
    assert_eq!(
        (pressed.shown, pressed.total),
        (2, 2),
        "the frame is the whole view, from the version the press reached"
    );
    assert_ne!(
        pressed, held,
        "a press that changed the state has to change the picture of it"
    );

    // The same view, painted by a handle that only ever read the journal.
    let mut reader =
        startup(&rt.ir, dir.path(), Opening::READ).expect("the log comes up for a reader");
    assert_eq!(
        paint(&rt, reader.store_mut(), &counter, &code, &ask),
        pressed,
        "the frame beside a commit is not another frame from the one the log holds"
    );
    assert_eq!(
        reader.version(),
        2,
        "and the reader agrees about the version the press left"
    );
}

/// A temporary directory, removed whatever the test asserts.
struct Scratch {
    dir: PathBuf,
}

impl Scratch {
    fn new() -> Scratch {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "uar-experience-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        Scratch { dir }
    }

    fn path(&self) -> &Path {
        &self.dir
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Paint one directory and lay the answer out: the same three steps `uar ui` takes, without a process between.
fn paint(rt: &Runtime, store: &mut Store, tree: &Tree, code: &[Instr], ask: &Ask) -> Frame {
    let outcome = rt
        .invoke(
            store,
            &Caller::none(),
            &Request {
                operation: None,
                code,
                program: None,
                focus: Focus::Whole,
                args: Vec::new(),
                effects: &[],
            },
        )
        .expect("painting a store needs no capability");
    let rows = store.state().members(tree.unit);
    Frame::compose(&rt.ir, tree, &outcome.rendered, &rows, ask).expect("the store's frame fits")
}

fn put_store(rt: &Runtime, store: &mut Store, obj: ObjId, path: &str, value: Value) {
    let field = rt
        .field(path)
        .unwrap_or_else(|| panic!("'{path}' is not a field in shop.uar"));
    store.write(obj, field, value);
}

fn journal_bytes(dir: &Path) -> Vec<u8> {
    std::fs::read(Store::journal_path(dir)).expect("the store wrote its journal")
}

#[test]
fn a_diff_names_the_lines_that_moved_and_nothing_else() {
    // `uar ui --diff` stands on this, and the two claims worth pinning in the library are that painting one state
    // twice moves nothing, and that a write moves the rows it reached and nothing else. A diff that reported a
    // rewrite of every line would make the command's exit code meaningless.
    let mut shelf = Shelf::open();
    let here = frame(&mut shelf, "counter");
    let there = frame(&mut shelf, "counter");
    let same = here.diff(&there);
    assert!(same.is_empty(), "two paints of one state: {same:?}");
    assert_eq!(same.same, here.drawn().len());

    // Then the write, in the words an operation body will use once the surface format has one: restock the mug,
    // and repaint the table it belongs to.
    let product = shelf.symbol("shop.unit.product");
    let code = vec![
        Instr {
            op: Op::Pin(shelf.symbol("shop.op.add_stock")),
            at: Loc::Whole,
        },
        Instr {
            op: Op::Constant(Value::Int(15)),
            at: Loc::Whole,
        },
        Instr {
            op: Op::Store(shelf.field("product.stock")),
            at: Loc::Whole,
        },
        Instr {
            op: Op::Render(Observer::Element(shelf.symbol("shop.element.counter.grid"))),
            at: Loc::Whole,
        },
        Instr {
            op: Op::Render(Observer::Element(
                shelf.symbol("shop.element.counter.availability"),
            )),
            at: Loc::Whole,
        },
    ];
    let effects = [Effect::Unit(product)];
    let outcome = shelf
        .invoke(&code, Focus::Instance(shelf.mug), &effects)
        .expect("a declared write and a repaint");

    // Repainted whole, the frame differs by the one cell the write moved. Fifteen held less three reserved.
    let after = frame(&mut shelf, "counter");
    let moved = here.diff(&after);
    assert!(
        moved.added.is_empty() && moved.removed.is_empty(),
        "the unit held two rows before and holds two now: {moved:?}"
    );
    assert_eq!(moved.changed.len(), 1, "one row moved: {:?}", moved.changed);
    assert!(
        moved.changed[0].0.ends_with('7') && moved.changed[0].1.ends_with("12"),
        "{} -> {}",
        moved.changed[0].0,
        moved.changed[0].1
    );
    assert_eq!(moved.same, here.drawn().len() - 1);

    // Narrowed to the row the write reached, a row leaves the table instead. A positional diff reports the shift
    // rather than inventing an alignment for it, which is the trade `Frame::diff` documents.
    let tree = tree(&shelf.rt.ir, "counter");
    let narrowed = Frame::compose(
        &shelf.rt.ir,
        &tree,
        &outcome.rendered,
        &shelf.state.members(tree.unit),
        &Ask::default(),
    )
    .expect("one row is a frame");

    let diff = here.diff(&narrowed);
    assert!(
        diff.changed
            .iter()
            .any(|(before, later)| before.ends_with('7') && later.ends_with("12")),
        "the cell the write moved is in the diff: {:?}",
        diff.changed
    );
    assert!(
        diff.added.is_empty() && !diff.removed.is_empty(),
        "a row left the table: {diff:?}"
    );
    assert_eq!(
        narrowed.drawn().len() + diff.removed.len(),
        here.drawn().len(),
        "the two frames differ by exactly the lines one of them has: {:?} vs {:?}",
        here.drawn(),
        narrowed.drawn()
    );
}

#[test]
fn every_reserved_experience_code_fires_and_no_other_engine_reports_it() {
    // The band audit, in both directions. Two codes exist because a frame can refuse exactly two asks, and both
    // were met above by real frames of a real view: `UAR070` by a fourteen-character width, `UAR071` by a
    // selection past the rows shown. A code reserved and never reported is a promise about a failure nobody has
    // met, and this file is where meeting it is checked.
    let fired = [code::UI_FRAME_TOO_WIDE, code::UI_SELECT_STALE];
    assert_eq!(
        code::EXPERIENCE,
        &fired[..],
        "the band lists what this engine can refuse, and nothing else"
    );
    for reported in fired {
        assert!(code::ALL.contains(&reported), "{reported} is unreserved");
        assert!(
            code::is_runtime(reported),
            "{reported} reaches a caller as a runtime verdict"
        );
        for other in [
            code::EXECUTION,
            code::MEMORY,
            code::TRANSACTION,
            code::DEPENDENCY,
            code::LIFECYCLE,
        ] {
            assert!(
                !other.contains(&reported),
                "{reported} is carried by another subsystem as well"
            );
        }
    }
    // One code per kind, in band order: a kind added without a reserved code, or a code with no kind to report
    // it, fails here rather than in a report that quotes a code no engine can emit.
    let kinds = [Kind::TooWide, Kind::SelectStale];
    assert_eq!(
        kinds.iter().map(|kind| kind.code()).collect::<Vec<_>>(),
        code::EXPERIENCE.to_vec(),
        "one code per refusal this engine can make"
    );

    // And both really fire, from the asks this file makes rather than from the constants above.
    let mut shelf = Shelf::open();
    let (tree, repaints, rows) = shelf.paints("counter");
    let ir = &shelf.rt.ir;
    let too_wide = Frame::compose(ir, &tree, &repaints, &rows, &Ask::fitting(10))
        .expect_err("ten characters cannot hold the frame's own columns");
    let stale = Frame::compose(
        ir,
        &tree,
        &repaints,
        &rows,
        &Ask {
            select: Some(9),
            width: DEFAULT_WIDTH,
        },
    )
    .expect_err("two rows are shown, so a tenth is nothing this frame can select");
    assert_eq!(
        vec![too_wide.diagnostic().code, stale.diagnostic().code],
        code::EXPERIENCE.to_vec()
    );
}
