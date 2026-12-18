//! A printable, byte-stable view of the graph.
//!
//! The dump is part of the artifact contract, so it is written from the ordered views only — nodes by
//! canonical path, then the recompute order — and every line names concepts by path rather than by
//! position, because a position depends on how a file happens to be written. Two compilations of one
//! definition must print identical bytes; an integration test asserts exactly that.

use std::fmt::Write as _;

use crate::definition::ir::ApplicationIr;
use crate::dependency::fact::{Observer, Source};
use crate::dependency::graph::DependencyGraph;

/// Format version of the dependency listing. A reader that does not recognise it must refuse.
pub const DEPENDENCY_FORMAT: &str = "uar-dep/1";

impl DependencyGraph {
    pub fn dump(&self, ir: &ApplicationIr) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "{DEPENDENCY_FORMAT} application {} version {} (identity scheme {})",
            ir.symbol_path(ir.app.id),
            ir.app.version,
            ir.identity_scheme
        );
        let _ = writeln!(
            out,
            "nodes: {} ({} derived, {} constraint, {} binding)",
            self.len(),
            self.count(Observer::is_derived),
            self.count(Observer::is_constraint),
            self.count(Observer::is_element)
        );
        let _ = writeln!(
            out,
            "sources: {} ({} field, {} members, {} links)",
            self.sources().len(),
            self.count_sources(Source::is_field),
            self.count_sources(Source::is_members),
            self.count_sources(Source::is_links)
        );

        out.push_str("\n# recompute order\n");
        for observer in self.order() {
            let reads = self.reads(*observer);
            let _ = writeln!(
                out,
                "{:<11} {:<46} d{} {}",
                observer.role(),
                ir.symbol_path(observer.symbol()),
                self.depth(*observer).unwrap_or(0),
                if reads.is_empty() {
                    "reads -".to_string()
                } else {
                    format!(
                        "reads {}",
                        reads
                            .iter()
                            .map(|source| describe(ir, *source))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                }
            );
        }

        if self.is_cyclic() {
            out.push_str("\n# cycles\n");
            for cycle in self.cycles() {
                let _ = writeln!(
                    out,
                    "{}",
                    cycle
                        .iter()
                        .map(|observer| ir.symbol_path(observer.symbol()))
                        .collect::<Vec<_>>()
                        .join(" -> ")
                );
            }
        }
        out
    }

    fn count(&self, matches: fn(Observer) -> bool) -> usize {
        self.nodes()
            .iter()
            .filter(|node| matches(node.observer))
            .count()
    }

    fn count_sources(&self, matches: fn(Source) -> bool) -> usize {
        self.sources()
            .iter()
            .filter(|source| matches(**source))
            .count()
    }
}

fn describe(ir: &ApplicationIr, source: Source) -> String {
    format!("{}:{}", source.family(), ir.symbol_path(source.symbol()))
}
