use super::*;
use crate::dependency::change::Delta;
use crate::dependency::fact::{Fact, Source};
use crate::dependency::graph::DependencyGraph;
use crate::diagnostic::{Diagnostics, Loc};

/// The scheduler's whole view of state: which instances exist, and which edges link them. A real `Reach`
/// answers from an index or a live graph; this proves the algorithm needs nothing beyond the four questions.
struct Fixture {
    units: Vec<(SymbolId, Vec<ObjId>)>,
    edges: Vec<(SymbolId, Vec<(ObjId, ObjId)>)>,
}

impl Fixture {
    fn new(
        units: Vec<(SymbolId, Vec<ObjId>)>,
        edges: Vec<(SymbolId, Vec<(ObjId, ObjId)>)>,
    ) -> Self {
        let mut edges = edges;
        for (_, ends) in &mut edges {
            ends.sort_unstable();
        }
        Fixture { units, edges }
    }

    fn of(&self, relation: SymbolId) -> &[(ObjId, ObjId)] {
        self.edges
            .iter()
            .find(|(id, _)| *id == relation)
            .map(|(_, ends)| ends.as_slice())
            .unwrap_or_default()
    }
}

impl Reach for Fixture {
    fn members(&self, unit: SymbolId) -> Vec<ObjId> {
        self.units
            .iter()
            .find(|(id, _)| *id == unit)
            .map(|(_, objs)| objs.clone())
            .unwrap_or_default()
    }

    fn targets(&self, relation: SymbolId, from: ObjId) -> Vec<ObjId> {
        self.of(relation)
            .iter()
            .filter(|(start, _)| *start == from)
            .map(|(_, to)| *to)
            .collect()
    }

    fn sources(&self, relation: SymbolId, to: ObjId) -> Vec<ObjId> {
        self.of(relation)
            .iter()
            .filter(|(_, end)| *end == to)
            .map(|(from, _)| *from)
            .collect()
    }

    fn edges(&self, relation: SymbolId) -> Vec<(ObjId, ObjId)> {
        self.of(relation).to_vec()
    }
}

/// A chain shaped like shop: a line's quantity feeds a purchase's total, which feeds a customer's spend,
/// each across a different relation, plus a derivation declared on the link itself.
struct Chain {
    ir: ApplicationIr,
    graph: DependencyGraph,
    quantity: SymbolId,
    total: SymbolId,
    spent: SymbolId,
    discount: SymbolId,
    line: SymbolId,
    purchase: SymbolId,
    customer: SymbolId,
    purchase_line: SymbolId,
    bought: SymbolId,
    lines: Vec<ObjId>,
    purchases: Vec<ObjId>,
    customers: Vec<ObjId>,
}

fn chain() -> Chain {
    let source = r#"{"format":"uar/1","app":{"name":"shop","version":"0.1.0"},
        "units":[
            {"name":"customer","properties":[{"name":"spent","type":"int","derived":"1"}]},
            {"name":"purchase","properties":[{"name":"total","type":"int","derived":"1"}]},
            {"name":"line","properties":[
                {"name":"quantity","type":"int","required":true},
                {"name":"unit_price","type":"int","required":true}]}],
            "relations":[{"name":"purchase_line","from":"purchase","to":"line"},
                         {"name":"bought","from":"customer","to":"purchase","attributes":[
                             {"name":"discount","type":"int","derived":"1"}]}]}"#;
    let mut lowered = Diagnostics::new();
    let ir = crate::compiler::lower::build(source, &mut lowered).expect("fixture lowers");
    let quantity = ir
        .unit_by_name("line")
        .and_then(|unit| unit.property("quantity"))
        .expect("quantity")
        .id;
    let total = ir
        .unit_by_name("purchase")
        .and_then(|unit| unit.property("total"))
        .expect("total")
        .id;
    let spent = ir
        .unit_by_name("customer")
        .and_then(|unit| unit.property("spent"))
        .expect("spent")
        .id;
    let line = ir.unit_by_name("line").expect("line").id;
    let purchase = ir.unit_by_name("purchase").expect("purchase").id;
    let customer = ir.unit_by_name("customer").expect("customer").id;
    let purchase_line = ir.relation_by_name("purchase_line").expect("pl").id;
    let bought = ir.relation_by_name("bought").expect("bought").id;
    let discount = ir
        .relation_by_name("bought")
        .and_then(|relation| relation.attribute("discount"))
        .expect("discount")
        .id;
    let lines: Vec<ObjId> = (1..=6).map(|seq| ObjId::new(line, seq)).collect();
    let purchases: Vec<ObjId> = (1..=3).map(|seq| ObjId::new(purchase, seq)).collect();
    let customers: Vec<ObjId> = (1..=3).map(|seq| ObjId::new(customer, seq)).collect();
    // The facts are what the checker would have proved. `total` is given a read of the customers' membership
    // as well — a second, unrelated input — so the sweep path has a real declaration to fall back on.
    let reads = |field| {
        vec![
            Fact {
                observer: Observer::Derived(field),
                source: Source::Field(quantity),
                location: Loc::Whole,
            },
            Fact {
                observer: Observer::Derived(field),
                source: Source::Links(purchase_line),
                location: Loc::Whole,
            },
            Fact {
                observer: Observer::Derived(field),
                source: Source::Members(line),
                location: Loc::Whole,
            },
            Fact {
                observer: Observer::Derived(field),
                source: Source::Members(customer),
                location: Loc::Whole,
            },
        ]
    };
    let facts = reads(total)
        .into_iter()
        .chain([
            Fact {
                observer: Observer::Derived(spent),
                source: Source::Field(total),
                location: Loc::Whole,
            },
            Fact {
                observer: Observer::Derived(spent),
                source: Source::Links(bought),
                location: Loc::Whole,
            },
            Fact {
                observer: Observer::Derived(spent),
                source: Source::Members(purchase),
                location: Loc::Whole,
            },
            Fact {
                observer: Observer::Derived(discount),
                source: Source::Links(bought),
                location: Loc::Whole,
            },
            Fact {
                observer: Observer::Derived(discount),
                source: Source::Members(purchase),
                location: Loc::Whole,
            },
        ])
        .collect();
    let mut diagnostics = Diagnostics::new();
    let graph = DependencyGraph::analyze(&ir, facts, &mut diagnostics);
    assert!(
        !diagnostics
            .items()
            .iter()
            .any(|item| item.severity == crate::diagnostic::Severity::Error),
        "{:?}",
        diagnostics.items()
    );
    Chain {
        ir,
        graph,
        quantity,
        total,
        spent,
        discount,
        line,
        purchase,
        customer,
        purchase_line,
        bought,
        lines,
        purchases,
        customers,
    }
}

/// One purchase per customer, two lines per purchase, so every hop has exactly one answer.
fn linked(chain: &Chain) -> Fixture {
    let mut purchase_line: Vec<(ObjId, ObjId)> = Vec::new();
    let mut bought: Vec<(ObjId, ObjId)> = Vec::new();
    for (index, purchase) in chain.purchases.iter().enumerate() {
        purchase_line.push((*purchase, chain.lines[index * 2]));
        purchase_line.push((*purchase, chain.lines[index * 2 + 1]));
        bought.push((chain.customers[index], *purchase));
    }
    Fixture::new(
        vec![
            (chain.customer, chain.customers.clone()),
            (chain.purchase, chain.purchases.clone()),
            (chain.line, chain.lines.clone()),
        ],
        vec![(chain.purchase_line, purchase_line), (chain.bought, bought)],
    )
}

#[test]
fn a_change_two_relations_away_is_reached_and_not_swept() {
    // The headline claim of the whole milestone: writing one line's quantity must reach the one customer
    // whose spend aggregates the one purchase that line belongs to, and it must do it by walking the two
    // links the definitions already read — never by sweeping a unit.
    let chain = chain();
    let reach = linked(&chain);
    let mut delta = Delta::new();
    delta.push(Change::Cell {
        field: chain.quantity,
        obj: chain.lines[0],
    });
    let plan = chain.graph.order().to_vec();
    let schedule = chain
        .graph
        .schedule(&chain.ir, &delta, &plan, 100, &reach)
        .expect("the closure fits");
    let total = schedule
        .find(Observer::Derived(chain.total))
        .expect("total");
    assert_eq!(
        total.subjects,
        Subjects::Instances(vec![chain.purchases[0]]),
        "{:?}",
        total.because
    );
    assert_eq!(total.because.via, Via::Over(chain.purchase_line));
    assert!(
        total.because.through.is_empty(),
        "one hop from the write, so nothing carried it"
    );
    let spent = schedule
        .find(Observer::Derived(chain.spent))
        .expect("spent");
    assert_eq!(
        spent.subjects,
        Subjects::Instances(vec![chain.customers[0]]),
        "{:?}",
        spent.because
    );
    assert_eq!(spent.because.via, Via::Over(chain.bought));
    assert_eq!(spent.because.through, vec![Observer::Derived(chain.total)]);
    assert_eq!(
        schedule.len(),
        2,
        "no derivation of a line's own is declared"
    );
    assert_eq!(schedule.reached(), 2);
    assert_eq!(schedule.changes(), 1);
    assert!(schedule.swept().is_empty());
    assert_eq!(
        schedule.describe(&chain.ir).len(),
        2,
        "every entry has a reason a report can print"
    );
    assert_eq!(
        spent.because.change,
        Change::Cell {
            field: chain.quantity,
            obj: chain.lines[0]
        },
        "the blame stays on the write and not on the hop that carried it"
    );
    let reason = spent.because.describe(&chain.ir);
    assert!(reason.contains("line #1"), "{reason}");
    assert!(reason.contains("shop.prop.line.quantity"), "{reason}");
    assert!(reason.contains("carried through"), "{reason}");
    assert!(reason.contains("bought"), "{reason}");
    assert!(!reason.contains("swept"), "{reason}");
    assert!(
        schedule.find(Observer::Derived(chain.discount)).is_none(),
        "a link attribute reads no quantity, so it is no work"
    );
}

#[test]
fn entries_come_out_in_the_graphs_order_producers_first() {
    let chain = chain();
    let reach = linked(&chain);
    // Every line moves, so every purchase's total and every customer's spend is reached: an ordering claim
    // only means something once both entries are actually in the schedule.
    let mut delta = Delta::new();
    for line in &chain.lines {
        delta.push(Change::Cell {
            field: chain.quantity,
            obj: *line,
        });
    }
    let order = chain.graph.order().to_vec();
    let schedule = chain
        .graph
        .schedule(&chain.ir, &delta, &order, 100, &reach)
        .expect("the closure fits");
    let sequence: Vec<Observer> = schedule
        .entries()
        .iter()
        .map(|entry| entry.observer)
        .collect();
    assert_eq!(
        sequence,
        vec![
            Observer::Derived(chain.total),
            Observer::Derived(chain.spent)
        ],
        "a consumer is never scheduled before the derivation it waits for"
    );
}

#[test]
fn an_unnarrowable_reach_sweeps_and_says_so() {
    // `total` also reads the customers' membership, which none of the links it declares carries to a
    // purchase. A change naming a customer therefore has no route but sweeping the purchase unit, and the
    // schedule has to admit that rather than pretend the answer stayed narrow.
    let chain = chain();
    let reach = linked(&chain);
    let mut delta = Delta::new();
    delta.push(Change::Member {
        obj: chain.customers[0],
    });
    let order = chain.graph.order().to_vec();
    let schedule = chain
        .graph
        .schedule(&chain.ir, &delta, &order, 100, &reach)
        .expect("a sweep still fits the budget");
    let total = schedule
        .find(Observer::Derived(chain.total))
        .expect("a customer's membership is one total reads");
    assert!(total.is_swept());
    assert_eq!(total.because.via, Via::Swept(chain.purchase));
    assert_eq!(
        total.subjects,
        Subjects::Instances(chain.purchases.clone()),
        "a sweep is every row of the unit, and says so by counting them"
    );
    assert_eq!(schedule.swept(), vec![Observer::Derived(chain.total)]);
    assert!(
        total.because.describe(&chain.ir).contains("swept"),
        "{:?}",
        total.because
    );
    // The sweep carries forward honestly: every purchase moved, so every customer's spend moved with it.
    let spent = schedule
        .find(Observer::Derived(chain.spent))
        .expect("spent");
    assert_eq!(spent.because.via, Via::Over(chain.bought));
    assert_eq!(spent.subjects, Subjects::Instances(chain.customers.clone()));
    assert_eq!(
        schedule.reached(),
        6,
        "three swept, then three reached over the link"
    );
}

#[test]
fn a_closure_past_the_budget_is_refused_with_its_count() {
    let chain = chain();
    let reach = linked(&chain);
    let mut delta = Delta::new();
    for line in &chain.lines {
        delta.push(Change::Cell {
            field: chain.quantity,
            obj: *line,
        });
    }
    let order = chain.graph.order().to_vec();
    let refused = chain
        .graph
        .schedule(&chain.ir, &delta, &order, 3, &reach)
        .expect_err("six lines reach more answers than three");
    match refused {
        Refusal::Impact { reached, budget } => {
            assert_eq!(budget, 3);
            assert_eq!(
                reached, 6,
                "the count is where the budget ran out, not a guess at how far past it goes"
            );
        }
        other => panic!("expected an impact refusal, got {other:?}"),
    }
}

#[test]
fn a_plan_that_orders_the_closure_wrongly_is_not_run() {
    let chain = chain();
    let reach = linked(&chain);
    let mut delta = Delta::new();
    delta.push(Change::Cell {
        field: chain.quantity,
        obj: chain.lines[0],
    });
    // The reordered sequence a mismatched artifact produces: spend before the total it sums.
    let backwards = vec![
        Observer::Derived(chain.spent),
        Observer::Derived(chain.total),
        Observer::Derived(chain.discount),
    ];
    let refused = chain
        .graph
        .schedule(&chain.ir, &delta, &backwards, 100, &reach)
        .expect_err("this plan cannot produce the answer it orders");
    assert_eq!(
        refused,
        Refusal::Sequence {
            observer: Observer::Derived(chain.spent),
            waits_for: Observer::Derived(chain.total),
        }
    );
    // And a plan that never lists the derivation the closure reached.
    let missing = vec![Observer::Derived(chain.total)];
    assert_eq!(
        chain
            .graph
            .schedule(&chain.ir, &delta, &missing, 100, &reach)
            .expect_err("spend was reached and no instruction emits it"),
        Refusal::Unlisted {
            observer: Observer::Derived(chain.spent),
        }
    );
}

#[test]
fn an_edge_change_reaches_both_ends_and_the_attribute_on_the_edge() {
    let chain = chain();
    let reach = linked(&chain);
    let mut delta = Delta::new();
    delta.push(Change::Edge {
        relation: chain.bought,
        from: chain.customers[1],
        to: chain.purchases[1],
    });
    let order = chain.graph.order().to_vec();
    let schedule = chain
        .graph
        .schedule(&chain.ir, &delta, &order, 100, &reach)
        .expect("the closure fits");
    let spent = schedule
        .find(Observer::Derived(chain.spent))
        .expect("spent");
    assert_eq!(
        spent.because.via,
        Via::Named,
        "the edge names the customer itself"
    );
    assert_eq!(
        spent.subjects,
        Subjects::Instances(vec![chain.customers[1]]),
        "and no other customer's spend died with it"
    );
    let discount = schedule
        .find(Observer::Derived(chain.discount))
        .expect("the attribute belongs to the edge that moved");
    assert_eq!(discount.because.via, Via::Named);
    assert_eq!(
        discount.subjects,
        Subjects::Edges {
            relation: chain.bought,
            ends: vec![(chain.customers[1], chain.purchases[1])],
        },
        "a relation attribute's answer is an edge and not a row of either end"
    );
    let mut died = vec![chain.customers[1], chain.purchases[1]];
    died.sort_unstable();
    assert_eq!(schedule.objects(), died, "the two ends and nothing else");
    assert_eq!(schedule.reached(), 2, "one aggregation, one edge answer");
    // What dies in a cache is keyed by the answer and not by the instance, which is the only way the edge
    // attribute's entry can be dropped without dropping a row of either end.
    let mut want = vec![
        (
            Observer::Derived(chain.spent),
            Held::Instance(chain.customers[1]),
        ),
        (
            Observer::Derived(chain.discount),
            Held::edge(chain.bought, chain.customers[1], chain.purchases[1]),
        ),
    ];
    want.sort_unstable();
    assert_eq!(schedule.answers(), want);
}

#[test]
fn a_membership_change_reaches_the_aggregations_over_a_link() {
    // No cell moved: a row arrived. The aggregation spanning the relation must still be rebuilt, which is
    // the promise `fact` makes about `Members` and `Fields` being different sources rather than one.
    let chain = chain();
    let reach = linked(&chain);
    let order = chain.graph.order().to_vec();
    let mut delta = Delta::new();
    delta.push(Change::Member {
        obj: chain.lines[0],
    });
    let schedule = chain
        .graph
        .schedule(&chain.ir, &delta, &order, 100, &reach)
        .expect("the closure fits");
    let total = schedule
        .find(Observer::Derived(chain.total))
        .expect("the line arrived inside a purchase");
    assert_eq!(
        total.because.change,
        Change::Member {
            obj: chain.lines[0]
        }
    );
    assert_eq!(total.because.via, Via::Over(chain.purchase_line));
    assert_eq!(
        total.subjects,
        Subjects::Instances(vec![chain.purchases[0]]),
        "{:?}",
        total.because
    );
    assert_eq!(
        schedule.reached(),
        2,
        "and the one customer who sums that purchase"
    );

    // The other direction: a purchase arriving dirties the link's own attribute and the spend over it,
    // and changes nothing about a line, whose unit no derivation of the purchase's is declared against.
    let mut delta = Delta::new();
    delta.push(Change::Member {
        obj: chain.purchases[1],
    });
    let schedule = chain
        .graph
        .schedule(&chain.ir, &delta, &order, 100, &reach)
        .expect("the closure fits");
    let discount = schedule
        .find(Observer::Derived(chain.discount))
        .expect("an edge of the relation exists now");
    assert_eq!(
        discount.because.via,
        Via::Over(chain.bought),
        "the attribute is reached over the link, not swept"
    );
    assert_eq!(
        discount.subjects,
        Subjects::Edges {
            relation: chain.bought,
            ends: vec![(chain.customers[1], chain.purchases[1])],
        }
    );
    assert_eq!(schedule.len(), 2);
    assert!(
        schedule.find(Observer::Derived(chain.total)).is_none(),
        "a purchase arriving writes no line's cells"
    );
}

#[test]
fn no_change_means_no_work() {
    let chain = chain();
    let reach = linked(&chain);
    let order = chain.graph.order().to_vec();
    let schedule = chain
        .graph
        .schedule(&chain.ir, &Delta::new(), &order, 0, &reach)
        .expect("an empty write set cannot exceed a budget of zero");
    assert!(schedule.is_empty() && schedule.reached() == 0);
}

/// A screen over one unit, so the paint half of the walk has declarations to narrow. `distant` reads a field
/// of *another* unit, which is the case no declared link can justify and the sweep path therefore has to own.
struct Screen {
    ir: ApplicationIr,
    graph: DependencyGraph,
    count: SymbolId,
    other: SymbolId,
    deep: SymbolId,
    shown: SymbolId,
    widget: SymbolId,
    gadget: SymbolId,
    far: SymbolId,
    widgets: Vec<ObjId>,
    gadgets: Vec<ObjId>,
    fars: Vec<ObjId>,
    title: SymbolId,
    shown_binding: SymbolId,
    grid_binding: SymbolId,
    push: SymbolId,
    across_binding: SymbolId,
}

fn element(ir: &ApplicationIr, view: &str, name: &str) -> SymbolId {
    ir.views
        .iter()
        .find(|item| &*item.name == view)
        .and_then(|item| {
            // An element keeps no name of its own once lowered: its identity path ends with the
            // declaration's name, which is also what a dump and a repaint line print.
            item.elements
                .iter()
                .find(|node| ir.symbol_path(node.id).rsplit('.').next() == Some(name))
        })
        .map(|node| node.id)
        .unwrap_or_else(|| panic!("{view}.{name} is a declared element"))
}

fn screen() -> Screen {
    let source = r#"{"format":"uar/1","app":{"name":"shop","version":"0.1.0"},
        "units":[
            {"name":"widget","properties":[
                {"name":"count","type":"int","required":true},
                {"name":"shown","type":"int","derived":"1"}]},
            {"name":"gadget","properties":[{"name":"other","type":"int","required":true}]},
            {"name":"far","properties":[{"name":"deep","type":"int","required":true}]}],
            "views":[
                {"name":"board","unit":"widget","kind":"list","elements":[
                    {"kind":"heading","name":"title","label":"Widgets"},
                    {"kind":"status","name":"shown","bind":"shown"},
                    {"kind":"table","name":"grid","bind":"widget"},
                    {"kind":"button","name":"push","label":"Push"}]},
                {"name":"distant","unit":"gadget","kind":"list","elements":[
                    {"kind":"status","name":"across","bind":"other"}]}]}"#;
    let mut lowered = Diagnostics::new();
    let ir = crate::compiler::lower::build(source, &mut lowered).expect("fixture lowers");
    let field = |unit, name| {
        ir.unit_by_name(unit)
            .and_then(|owner| owner.property(name))
            .unwrap_or_else(|| panic!("{unit}.{name} is a declared property"))
            .id
    };
    let (count, shown, other, deep) = (
        field("widget", "count"),
        field("widget", "shown"),
        field("gadget", "other"),
        field("far", "deep"),
    );
    let widget = ir.unit_by_name("widget").expect("widget").id;
    let gadget = ir.unit_by_name("gadget").expect("gadget").id;
    let far = ir.unit_by_name("far").expect("far").id;
    // The facts are what the checker would have proved of each binding's own expression.
    let facts = vec![
        Fact {
            observer: Observer::Derived(shown),
            source: Source::Field(count),
            location: Loc::Whole,
        },
        Fact {
            observer: Observer::Derived(shown),
            source: Source::Members(widget),
            location: Loc::Whole,
        },
        Fact {
            observer: Observer::Element(element(&ir, "board", "shown")),
            source: Source::Field(shown),
            location: Loc::Whole,
        },
        Fact {
            observer: Observer::Element(element(&ir, "board", "grid")),
            source: Source::Members(widget),
            location: Loc::Whole,
        },
        Fact {
            observer: Observer::Element(element(&ir, "distant", "across")),
            source: Source::Field(deep),
            location: Loc::Whole,
        },
    ];
    let mut diagnostics = Diagnostics::new();
    let graph = DependencyGraph::analyze(&ir, facts, &mut diagnostics);
    assert!(
        !diagnostics
            .items()
            .iter()
            .any(|item| item.severity == crate::diagnostic::Severity::Error),
        "{:?}",
        diagnostics.items()
    );
    let widgets: Vec<ObjId> = (1..=3).map(|seq| ObjId::new(widget, seq)).collect();
    let gadgets: Vec<ObjId> = (1..=2).map(|seq| ObjId::new(gadget, seq)).collect();
    let fars: Vec<ObjId> = (1..=2).map(|seq| ObjId::new(far, seq)).collect();
    Screen {
        title: element(&ir, "board", "title"),
        shown_binding: element(&ir, "board", "shown"),
        grid_binding: element(&ir, "board", "grid"),
        push: element(&ir, "board", "push"),
        across_binding: element(&ir, "distant", "across"),
        ir,
        graph,
        count,
        other,
        deep,
        shown,
        widget,
        gadget,
        far,
        widgets,
        gadgets,
        fars,
    }
}

fn standing(screen: &Screen) -> Fixture {
    Fixture::new(
        vec![
            (screen.widget, screen.widgets.clone()),
            (screen.gadget, screen.gadgets.clone()),
            (screen.far, screen.fars.clone()),
        ],
        Vec::new(),
    )
}

#[test]
fn a_binding_paints_the_rows_its_derivation_reached() {
    // The milestone's claim in one line: writing one widget's count repaints that widget's row and no other,
    // by the same narrowing that rebuilt its answer, and blamed on the same change.
    let screen = screen();
    let reach = standing(&screen);
    let moved = screen.widgets[1];
    let mut delta = Delta::new();
    delta.push(Change::Cell {
        field: screen.count,
        obj: moved,
    });
    let order = screen.graph.order().to_vec();
    let schedule = screen
        .graph
        .schedule(&screen.ir, &delta, &order, 100, &reach)
        .expect("one row of one derivation");
    let paint = schedule
        .paint(Observer::Element(screen.shown_binding))
        .expect("the binding shows the answer this write moved");
    assert_eq!(paint.subjects, Subjects::Instances(vec![moved]));
    assert_eq!(paint.because.via, Via::Named);
    assert_eq!(
        paint.because.change,
        Change::Cell {
            field: screen.count,
            obj: moved,
        }
    );
    assert_eq!(schedule.reached(), 1, "the recomputation of `shown`");
    assert_eq!(schedule.shown(), 1, "and one row to paint");
    assert_eq!(schedule.paints().len(), 1);
    assert!(
        schedule
            .paint(Observer::Element(screen.grid_binding))
            .is_none(),
        "a table shows membership, which a write to one cell of one row did not move"
    );
}

#[test]
fn a_repaint_charges_no_impact_budget() {
    // `--max-impact` bounds derived answers, and a binding produces none. Were a row to paint charged, the
    // size of a view would decide whether a write set may commit.
    let screen = screen();
    let reach = standing(&screen);
    let mut delta = Delta::new();
    delta.push(Change::Cell {
        field: screen.count,
        obj: screen.widgets[0],
    });
    let order = screen.graph.order().to_vec();
    let fits = screen
        .graph
        .schedule(&screen.ir, &delta, &order, 1, &reach)
        .expect("one recomputation, and the paint beside it costs nothing");
    assert_eq!((fits.reached(), fits.shown()), (1, 1));
    let refused = screen
        .graph
        .schedule(&screen.ir, &delta, &order, 0, &reach)
        .expect_err("the derivation alone does not fit");
    match refused {
        Refusal::Impact { reached, budget } => {
            assert_eq!(reached, 1, "counted from the recomputation only");
            assert_eq!(budget, 0);
        }
        other => panic!("a budget question answered with {other:?}"),
    }
}

#[test]
fn a_plan_that_omits_a_reached_repaint_is_refused() {
    // The same disagreement `UAR061` reports for a derivation, reported for a screen: the write reaches the
    // binding and the program has no instruction for it, so the user sees an answer the runtime never gave.
    let screen = screen();
    let reach = standing(&screen);
    let mut delta = Delta::new();
    delta.push(Change::Cell {
        field: screen.count,
        obj: screen.widgets[0],
    });
    let blind = vec![Observer::Derived(screen.shown)];
    let refused = screen
        .graph
        .schedule(&screen.ir, &delta, &blind, 100, &reach)
        .expect_err("a plan that paints nothing");
    assert_eq!(
        refused,
        Refusal::Unlisted {
            observer: Observer::Element(screen.shown_binding),
        }
    );
    let said = refused.describe(&screen.ir);
    assert!(said.contains("repaint"), "{said}");
    assert!(!said.contains("rebuild"), "{said}");
}

#[test]
fn a_binding_reached_without_a_link_sweeps_and_says_so() {
    // `distant.across` reads another unit's field and declares no link joining them, so nothing narrows which
    // of its rows moved. Sweeping is the honest answer, and it is recorded as one instead of being called
    // incremental: this is the case Design G refuses to hide.
    let screen = screen();
    let reach = standing(&screen);
    let mut delta = Delta::new();
    delta.push(Change::Cell {
        field: screen.deep,
        obj: screen.fars[0],
    });
    let order = screen.graph.order().to_vec();
    let schedule = screen
        .graph
        .schedule(&screen.ir, &delta, &order, 100, &reach)
        .expect("a sweep is still work that fits");
    let paint = schedule
        .paint(Observer::Element(screen.across_binding))
        .expect("the field it reads moved");
    assert!(paint.is_swept());
    assert_eq!(paint.because.via, Via::Swept(screen.gadget));
    assert_eq!(paint.subjects, Subjects::Instances(screen.gadgets.clone()));
    assert_eq!(
        schedule.reached(),
        0,
        "nothing was recomputed to paint this"
    );
    assert!(
        schedule.swept().is_empty(),
        "the sweep belongs to a paint and not to a recomputation"
    );
}

#[test]
fn a_change_the_view_never_reads_paints_nothing() {
    let screen = screen();
    let reach = standing(&screen);
    let mut delta = Delta::new();
    delta.push(Change::Cell {
        field: screen.other,
        obj: screen.gadgets[0],
    });
    let order = screen.graph.order().to_vec();
    let schedule = screen
        .graph
        .schedule(&screen.ir, &delta, &order, 100, &reach)
        .expect("a change nobody reads is no work at all");
    assert!(schedule.entries().is_empty() && schedule.paints().is_empty());
    assert_eq!((schedule.reached(), schedule.shown()), (0, 0));
}

#[test]
fn a_heading_and_a_button_present_no_rows() {
    // The rule `Runtime::element` used to keep to itself, now stated once on the IR: an element with no
    // binding answers a label, and a button answers an operation. Neither stands on rows a write could reach.
    let screen = screen();
    let reach = standing(&screen);
    assert_eq!(screen.ir.element_unit(screen.title), None);
    assert_eq!(screen.ir.element_unit(screen.push), None);
    assert_eq!(
        screen.ir.element_unit(screen.shown_binding),
        Some(screen.widget)
    );
    let mut delta = Delta::new();
    delta.push(Change::Member {
        obj: screen.widgets[0],
    });
    let order = screen.graph.order().to_vec();
    let schedule = screen
        .graph
        .schedule(&screen.ir, &delta, &order, 100, &reach)
        .expect("a new row is a membership change");
    let painted: Vec<SymbolId> = schedule
        .paints()
        .iter()
        .map(|paint| paint.observer.symbol())
        .collect();
    assert_eq!(
        painted,
        vec![screen.grid_binding, screen.shown_binding],
        "the label and the button are absent; the table is reached by the membership change itself, while \
         the status waits for the derivation it shows"
    );
    assert_eq!(
        schedule
            .paint(Observer::Element(screen.grid_binding))
            .map(|paint| paint.because.via),
        Some(Via::Named),
        "the row the change named outright"
    );
}
