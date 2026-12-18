//! The graph itself: which recomputation another one waits for, and what a write reaches.
//!
//! # Why a compiler pass and a runtime structure share one type
//!
//! Design G forbids recomputing anything a change cannot have reached. Deciding that is the same
//! question at compile time ("in what order must the image recompute derived fields?") and at run time
//! ("which values are stale after this write?"). Building the graph twice would give the two halves
//! different answers, and the difference would surface as a stale derived value in a running
//! application. So [`DependencyGraph`] is produced by the compiler, embedded in the execution image,
//! and reused later by the memory engine for invalidation.
//!
//! # Nodes come from the IR, edges from the checker
//!
//! Every derivation the author declared is a node, even one that reads nothing: a constant derived
//! property is still something the runtime must produce in a known order. Which sources it reads is
//! not guessed here — it is what the type checker proved while typing the expression, delivered as
//! [`Fact`]s. Nodes silently missing from the graph would be an invisible bug, so seeding from the IR
//! is deliberate.
//!
//! # Order is a promise, not an accident
//!
//! `order` produces a topological order with ties broken by canonical path, so two
//! runs over the same bytes agree and a recompute plan can be diffed across runtime versions. Every
//! accessor here hands back either that order or a sorted vector; nothing iterates a hash map.

use std::collections::{HashMap, HashSet};

use crate::definition::ir::ApplicationIr;
use crate::dependency::fact::{Fact, Observer, Source};
use crate::dependency::order;
use crate::diagnostic::{Diagnostics, Loc, code};

/// How many derivations may stack up before one is reached from stored state.
///
/// A cycle is rejected outright, so any chain this deep is acyclic and merely enormous: 32 levels
/// means a value that nobody can read off the definition, and it turns a recompute into work with no
/// bound anyone signed up for. The limit exists so that an accidental tower is reported rather than
/// paid for on every write.
pub const MAX_DERIVATION_DEPTH: usize = 32;

/// One recomputable declaration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    pub observer: Observer,
    /// Derivation steps between this node and stored state. A node's depth is one more than the
    /// deepest derivation it waits for, so a node reading only stored state is 0.
    pub depth: usize,
    /// Where the declaration lives, which is what a cycle or an overlong chain has to point at.
    pub location: Loc,
}

/// The static dependency structure of one application.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct DependencyGraph {
    /// Nodes in canonical-path order, so the graph prints identically however it was built.
    pub(super) nodes: Vec<Node>,
    pub(super) reads: HashMap<Observer, Vec<Source>>,
    /// Observer -> the derivations it must wait for, sorted by canonical path.
    pub(super) waits: HashMap<Observer, Vec<Observer>>,
    /// Every node in recompute order. The only order downstream passes may iterate.
    pub(super) order: Vec<Observer>,
    /// Distinct sources any node reads, sorted.
    pub(super) sources: Vec<Source>,
    /// Source -> the nodes that read it, in recompute order.
    pub(super) triggered: HashMap<Source, Vec<Observer>>,
    /// Cyclic derivation chains, each closed by repeating its first node. Empty for an activatable
    /// application — which is what lets the image assume an acyclic graph.
    pub(super) cycles: Vec<Vec<Observer>>,
}

impl DependencyGraph {
    /// Ground the recorded facts, order the recomputations, and reject what cannot be ordered.
    pub fn analyze(
        ir: &ApplicationIr,
        facts: Vec<Fact>,
        diagnostics: &mut Diagnostics,
    ) -> DependencyGraph {
        let mut graph = DependencyGraph::default();
        graph.seed(ir);
        graph.ingest(ir, &facts, diagnostics);
        order::sequence(ir, &mut graph, diagnostics);
        graph.link();
        graph
    }

    // ------------------------------------------------------------- construction

    /// One node per declaration that recomputes, in canonical-path order, so the baseline is stable
    /// before a single edge is known.
    fn seed(&mut self, ir: &ApplicationIr) {
        let mut declared: Vec<(Observer, Loc)> = Vec::new();
        for unit in &ir.units {
            let owner = Loc::field(["units", &*unit.name]);
            for property in &unit.properties {
                if property.is_derived() {
                    declared.push((
                        Observer::Derived(property.id),
                        property_location(&owner, "properties", &property.name),
                    ));
                }
            }
        }
        for relation in &ir.relations {
            let owner = Loc::field(["relations", &*relation.name]);
            for attribute in &relation.attributes {
                if attribute.is_derived() {
                    declared.push((
                        Observer::Derived(attribute.id),
                        property_location(&owner, "attributes", &attribute.name),
                    ));
                }
            }
        }
        for constraint in &ir.constraints {
            declared.push((
                Observer::Constraint(constraint.id),
                Loc::field(["constraints", &*constraint.name]),
            ));
        }
        for view in &ir.views {
            let owner = Loc::field(["views", &*view.name]);
            for (index, element) in view.elements.iter().enumerate() {
                if element.bind.is_some() {
                    declared.push((
                        Observer::Element(element.id),
                        owner
                            .push(crate::diagnostic::Key::name("elements"))
                            .push(crate::diagnostic::Key::Index(index)),
                    ));
                }
            }
        }
        declared.sort_by_key(|(observer, _)| ir.symbol_path(observer.symbol()).to_string());
        for (observer, location) in declared {
            self.nodes.push(Node {
                observer,
                depth: 0,
                location,
            });
        }
    }

    /// Attach each recorded read to its observer, rejecting a source no declaration provides.
    ///
    /// An ungrounded fact means the checker resolved a name the IR cannot show — a pass-ordering
    /// mistake, reported and dropped rather than panicked on, because a compiler that crashes on its
    /// own inconsistency tells the author nothing.
    fn ingest(&mut self, ir: &ApplicationIr, facts: &[Fact], diagnostics: &mut Diagnostics) {
        let known: HashSet<Observer> = self.nodes.iter().map(|node| node.observer).collect();
        for fact in facts {
            if !known.contains(&fact.observer) {
                continue;
            }
            if !grounded(ir, fact.source) {
                diagnostics.error(
                    code::DEP_SOURCE_UNGROUNDED,
                    fact.location.clone(),
                    format!(
                        "{} of '{}' reads {}, which no declaration provides",
                        fact.observer.role(),
                        ir.symbol_path(fact.observer.symbol()),
                        describe(ir, fact.source)
                    ),
                );
                continue;
            }
            self.reads
                .entry(fact.observer)
                .or_default()
                .push(fact.source);
            // Only a derivation produces a value, so reading a derived field means waiting for that
            // derivation; reading a stored field waits for nothing. A derivation that reads its own
            // field keeps its self-edge, which is what turns it into a reported cycle.
            if let Source::Field(produced) = fact.source {
                let producer = Observer::Derived(produced);
                if known.contains(&producer) {
                    self.waits.entry(fact.observer).or_default().push(producer);
                }
            }
        }
        for sources in self.reads.values_mut() {
            sources.sort_unstable();
            sources.dedup();
        }
        for producers in self.waits.values_mut() {
            producers.sort_by_key(|observer| ir.symbol_path(observer.symbol()).to_string());
            producers.dedup();
        }
    }

    /// Index the sources once the node set and the recompute order are final.
    fn link(&mut self) {
        let mut sources: Vec<Source> = self.reads.values().flatten().copied().collect();
        sources.sort_unstable();
        sources.dedup();
        let mut triggered: HashMap<Source, Vec<Observer>> = HashMap::new();
        for &observer in &self.order {
            if let Some(reads) = self.reads.get(&observer) {
                for source in reads {
                    triggered.entry(*source).or_default().push(observer);
                }
            }
        }
        self.sources = sources;
        self.triggered = triggered;
    }

    // ------------------------------------------------------------- questions

    pub fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    /// Every node in recompute order.
    pub fn order(&self) -> &[Observer] {
        &self.order
    }

    /// What one declaration reads, sorted.
    pub fn reads(&self, observer: Observer) -> &[Source] {
        self.reads
            .get(&observer)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    /// Which derivations must run before `observer`.
    pub fn waits_for(&self, observer: Observer) -> &[Observer] {
        self.waits
            .get(&observer)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    /// The nodes a change to `source` invalidates, in recompute order.
    pub fn triggered_by(&self, source: Source) -> &[Observer] {
        self.triggered
            .get(&source)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    pub fn depth(&self, observer: Observer) -> Option<usize> {
        self.node(observer).map(|node| node.depth)
    }

    pub fn location(&self, observer: Observer) -> Option<&Loc> {
        self.node(observer).map(|node| &node.location)
    }

    pub fn node(&self, observer: Observer) -> Option<&Node> {
        self.nodes.iter().find(|node| node.observer == observer)
    }

    pub fn cycles(&self) -> &[Vec<Observer>] {
        &self.cycles
    }

    pub fn is_cyclic(&self) -> bool {
        !self.cycles.is_empty()
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Every distinct source any derivation, rule or binding reads.
    pub fn sources(&self) -> &[Source] {
        &self.sources
    }
}

fn property_location(owner: &Loc, group: &str, name: &str) -> Loc {
    owner
        .push(crate::diagnostic::Key::name(group))
        .push(crate::diagnostic::Key::name(name))
}

fn grounded(ir: &ApplicationIr, source: Source) -> bool {
    match source {
        Source::Field(id) => ir.field(id).is_some(),
        Source::Members(id) => ir.unit(id).is_some(),
        Source::Links(id) => ir.relation(id).is_some(),
    }
}

/// A source named the way an author would name it, for diagnostics that must say what is missing.
///
/// Shared with the image because a plan refusing an undeclared read and a graph refusing an ungrounded
/// edge are the same complaint seen from two passes; two spellings of it would read like two bugs.
pub(crate) fn describe(ir: &ApplicationIr, source: Source) -> String {
    let path = ir.symbol_path(source.symbol());
    match source {
        Source::Field(_) => format!("the field '{path}'"),
        Source::Members(_) => format!("the members of '{path}'"),
        Source::Links(_) => format!("the links of '{path}'"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::SymbolId;

    #[test]
    fn a_fact_no_declaration_grounds_is_reported_and_dropped() {
        // UAR802 is unreachable from any definition an author could write: it means the checker claimed
        // to have resolved a name the IR cannot show. So the lie is fed in directly. Two things have to
        // hold — the pass survives its own inconsistency instead of panicking in a later one, and the
        // invented edge is dropped rather than stored, because a graph with a phantom source would
        // invalidate state that no write can ever touch.
        //
        // `lower::build` is used here and nowhere else in this module: a test fixture may reach for the
        // front end, production code in this subsystem may not know the compiler exists.
        let source = r#"{"format":"uar/1","app":{"name":"t","version":"0.1.0"},
            "units":[{"name":"thing","properties":[
                {"name":"count","type":"int","required":true},
                {"name":"twice","type":"int","derived":"count + 1"}]}]}"#;
        let mut lowered = Diagnostics::new();
        let ir =
            crate::compiler::lower::build(source, &mut lowered).expect("the fixture must lower");
        let count = ir.units[0].property("count").unwrap().id;
        let twice = ir.units[0].property("twice").unwrap().id;
        let observer = Observer::Derived(twice);
        let ghost = Source::Field(SymbolId(0x0000_dead_0000_0001));
        let facts = vec![
            Fact {
                observer,
                source: Source::Field(count),
                location: Loc::Whole,
            },
            Fact {
                observer,
                source: ghost,
                location: Loc::Whole,
            },
        ];
        let mut diagnostics = Diagnostics::new();
        let graph = DependencyGraph::analyze(&ir, facts, &mut diagnostics);
        assert!(
            diagnostics
                .items()
                .iter()
                .any(|item| item.code == code::DEP_SOURCE_UNGROUNDED),
            "{:?}",
            diagnostics.items()
        );
        assert_eq!(graph.reads(observer), [Source::Field(count)]);
        assert!(graph.triggered_by(ghost).is_empty());
    }
}
