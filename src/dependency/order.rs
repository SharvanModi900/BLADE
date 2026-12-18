//! Evaluation order: the one sequence in which recomputation is guaranteed to terminate, and the
//! cycles that prove a definition has no such sequence.
//!
//! # Why order is computed rather than assumed
//!
//! A derived property is only correct if everything it reads was produced first. Declaring that in the
//! author's written order would work for a file and fail for a merge, so the compiler derives a
//! topological order and refuses the definition when none exists. Two consequences matter downstream:
//! the execution image emits recomputations in exactly this order, and a cycle is a *rejection*, not a
//! runtime hazard to be noticed later.
//!
//! # Ties are broken by canonical path
//!
//! Kahn's frontier is kept sorted by the symbol path instead of being used as a queue. The result is
//! reproducible across runs and machines, which is what lets two compilations of one definition be
//! compared byte for byte — a claim the whole artifact format depends on.

use std::collections::{HashMap, HashSet};

use crate::definition::ir::ApplicationIr;
use crate::dependency::fact::Observer;
use crate::dependency::graph::{DependencyGraph, MAX_DERIVATION_DEPTH};
use crate::diagnostic::{Diagnostic, Diagnostics, code};

/// Fill `order`, set each node's depth, and report the derivations that cannot be ordered.
pub(super) fn sequence(
    ir: &ApplicationIr,
    graph: &mut DependencyGraph,
    diagnostics: &mut Diagnostics,
) {
    let waits: HashMap<Observer, Vec<Observer>> = graph
        .nodes
        .iter()
        .map(|node| (node.observer, graph.waits_for(node.observer).to_vec()))
        .collect();
    let mut dependents: HashMap<Observer, Vec<Observer>> = HashMap::new();
    let mut remaining: HashMap<Observer, usize> = HashMap::new();
    for node in &graph.nodes {
        let producers = waits.get(&node.observer).cloned().unwrap_or_default();
        remaining.insert(node.observer, producers.len());
        for producer in producers {
            dependents.entry(producer).or_default().push(node.observer);
        }
    }
    for list in dependents.values_mut() {
        list.sort_by_key(|observer| ir.symbol_path(observer.symbol()).to_string());
        list.dedup();
    }

    let by_path = |observer: &Observer| ir.symbol_path(observer.symbol()).to_string();
    let mut ready: Vec<Observer> = graph
        .nodes
        .iter()
        .filter(|node| remaining.get(&node.observer).copied().unwrap_or(0) == 0)
        .map(|node| node.observer)
        .collect();
    ready.sort_by_key(by_path);

    let mut order: Vec<Observer> = Vec::with_capacity(graph.nodes.len());
    let mut depth: HashMap<Observer, usize> = HashMap::new();
    while !ready.is_empty() {
        ready.sort_by_key(by_path);
        let next = ready.remove(0);
        let here = depth.get(&next).copied().unwrap_or(0);
        order.push(next);
        for consumer in dependents.get(&next).cloned().unwrap_or_default() {
            let entry = depth.entry(consumer).or_insert(0);
            if here + 1 > *entry {
                *entry = here + 1;
            }
            let left = remaining.entry(consumer).or_insert(0);
            *left -= 1;
            if *left == 0 {
                ready.push(consumer);
            }
        }
    }
    debug_assert_eq!(order.len() + blocked_count(&remaining), graph.nodes.len());

    for node in &mut graph.nodes {
        node.depth = depth.get(&node.observer).copied().unwrap_or(0);
    }
    graph.order = order;

    let blocked: HashSet<Observer> = remaining
        .iter()
        .filter(|(_, left)| **left > 0)
        .map(|(observer, _)| *observer)
        .collect();
    graph.cycles = cycles(&blocked, &waits, ir);
    for cycle in &graph.cycles {
        let path = cycle
            .iter()
            .map(|observer| ir.symbol_path(observer.symbol()))
            .collect::<Vec<_>>()
            .join(" -> ");
        let location = cycle
            .first()
            .and_then(|observer| graph.location(*observer))
            .cloned()
            .unwrap_or_default();
        diagnostics.push(
            Diagnostic::error(
                code::DEP_CYCLE,
                location,
                format!("cyclic derivation: {path}"),
            )
            .with_hint("make one step of the chain a stored property instead of a derivation"),
        );
    }

    for observer in &graph.order {
        let node_depth = graph.depth(*observer).unwrap_or(0);
        if node_depth >= MAX_DERIVATION_DEPTH {
            diagnostics.push(
                Diagnostic::error(
                    code::DEP_DEPTH_EXCEEDED,
                    graph.location(*observer).cloned().unwrap_or_default(),
                    format!(
                        "'{}' depends on stored state through {node_depth} derivations, over the \
                         limit of {MAX_DERIVATION_DEPTH}",
                        ir.symbol_path(observer.symbol())
                    ),
                )
                .with_hint("store the intermediate value and derive from that instead"),
            );
        }
    }
}

fn blocked_count(remaining: &HashMap<Observer, usize>) -> usize {
    remaining.values().filter(|left| **left > 0).count()
}

/// One closed path per cycle, so the author reads the chain instead of a list of everything that
/// happened to be blocked by it.
fn cycles(
    blocked: &HashSet<Observer>,
    waits: &HashMap<Observer, Vec<Observer>>,
    ir: &ApplicationIr,
) -> Vec<Vec<Observer>> {
    let mut found: Vec<Vec<Observer>> = Vec::new();
    let mut seen_sets: Vec<HashSet<Observer>> = Vec::new();
    let mut covered: HashSet<Observer> = HashSet::new();
    let mut starts: Vec<Observer> = blocked.iter().copied().collect();
    starts.sort_by_key(|observer| ir.symbol_path(observer.symbol()).to_string());

    for start in starts {
        if covered.contains(&start) {
            continue;
        }
        let mut path: Vec<Observer> = Vec::new();
        let mut current = start;
        loop {
            if let Some(at) = path.iter().position(|observer| *observer == current) {
                let cycle: Vec<Observer> = path[at..].iter().copied().chain([current]).collect();
                let set: HashSet<Observer> = cycle.iter().copied().collect();
                if !seen_sets.contains(&set) {
                    seen_sets.push(set);
                    for observer in &cycle {
                        covered.insert(*observer);
                    }
                    found.push(cycle);
                }
                break;
            }
            if covered.contains(&current) {
                break;
            }
            path.push(current);
            let producers = waits.get(&current).map(Vec::as_slice).unwrap_or_default();
            // Determinism: the first blocked producer in canonical order, always.
            let Some(&producer) = producers
                .iter()
                .filter(|observer| blocked.contains(observer))
                .min_by_key(|observer| ir.symbol_path(observer.symbol()).to_string())
            else {
                break;
            };
            current = producer;
        }
    }
    found
}
