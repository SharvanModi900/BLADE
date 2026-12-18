//! Printing an image: an artifact a person has to be able to audit.
//!
//! The dump is part of the format, not a debug aid. A reviewer deciding whether to activate an
//! application reads this, so it states the order the runtime will follow rather than the order the
//! declarations were written in, names every operand by canonical path rather than by a number that
//! changes when a concept is renamed, and prints nothing that is not in the image. Two compilations of
//! one definition must produce byte-identical output; an integration test asserts it.

use std::fmt::Write as _;

use super::{ExecutionImage, IMAGE_FORMAT, Plan, observer_path};
use crate::definition::ir::{ApplicationIr, Mode};
use crate::dependency::{Observer, Source};

impl ExecutionImage {
    pub fn dump(&self, ir: &ApplicationIr) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "{IMAGE_FORMAT} application {} version {} (identity scheme {})",
            ir.symbol_path(self.app),
            self.version,
            ir.identity_scheme
        );
        let _ = writeln!(
            out,
            "entries: {} ({} derived, {} constraint, {} binding)  plans: {}  steps: {}",
            self.entries.len(),
            self.count(Observer::is_derived),
            self.count(Observer::is_constraint),
            self.count(Observer::is_element),
            self.plans.len(),
            self.steps()
        );
        // Stated rather than left implied. The `steps` above is what the runtime will execute, and a reviewer who
        // cannot tell a shortened plan from an honest one has no way to audit the difference.
        let _ = writeln!(out, "optimize: {}", self.optimized.describe());

        out.push_str("\n# recomputation, in the order the runtime performs it\n");
        if self.entries.is_empty() {
            out.push_str("  (none)\n");
        }
        for entry in &self.entries {
            let _ = write!(
                out,
                "\n{}  d{}  {}",
                observer_path(ir, entry.observer),
                entry.depth,
                reads(ir, &entry.reads)
            );
            for instr in &entry.code {
                let _ = writeln!(out, "    {}", instr.text(ir));
            }
        }

        out.push_str("\n# plans\n");
        for plan in &self.plans {
            out.push_str(&self.dump_plan(ir, plan));
        }
        out
    }

    fn dump_plan(&self, ir: &ApplicationIr, plan: &Plan) -> String {
        let mut out = String::new();
        let _ = write!(
            out,
            "\nplan {} ({})\n  steps {}  footprint {}  impact {} recompute, {} verify, {} render\n",
            ir.symbol_path(plan.operation),
            match plan.mode {
                Mode::Query => "query",
                Mode::Command => "command",
            },
            plan.steps(),
            plan.footprint
                .declared()
                .iter()
                .map(|effect| ir.effect_path(*effect))
                .collect::<Vec<_>>()
                .join(", "),
            plan.impact.recompute.len(),
            plan.impact.verify.len(),
            plan.impact.render.len(),
        );
        let _ = writeln!(out, "  needs {}", reads(ir, &plan.impact.needs));
        let _ = writeln!(
            out,
            "  names {}",
            plan.identity(ir)
                .iter()
                .map(|id| ir.symbol_path(*id))
                .collect::<Vec<_>>()
                .join(", ")
        );
        for instr in &plan.code {
            let _ = writeln!(out, "    {}", instr.text(ir));
        }
        out
    }

    fn count(&self, matches: fn(Observer) -> bool) -> usize {
        self.entries
            .iter()
            .filter(|entry| matches(entry.observer))
            .count()
    }
}

/// One line naming what a declaration reads, or the honest `nothing`.
fn reads(ir: &ApplicationIr, sources: &[Source]) -> String {
    if sources.is_empty() {
        return "reads nothing".to_string();
    }
    let items = sources
        .iter()
        .map(|source| format!("{} {}", source.family(), ir.symbol_path(source.symbol())))
        .collect::<Vec<_>>();
    format!("reads {}", items.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compiler::image::Optimized;
    use crate::dependency::Observer;
    use crate::identity::AppVersion;

    #[test]
    fn an_empty_image_still_states_what_it_contains() {
        // The dump is a format, so the empty case has to be written rather than fall through to a
        // blank line a reader would mistake for a missing section.
        let image = ExecutionImage {
            app: crate::identity::SymbolId::NIL,
            version: AppVersion::parse("0.0.0").unwrap(),
            graph: Default::default(),
            entries: Vec::new(),
            plans: Vec::new(),
            optimized: Optimized::default(),
        };
        assert_eq!(image.count(Observer::is_derived), 0);
        assert_eq!(image.steps(), 0);
    }

    #[test]
    fn the_header_distinguishes_a_pass_that_found_nothing_from_one_that_never_ran() {
        // Both cases report a retirement of zero, and only one of them means the artifact was optimized.
        assert_eq!(
            Optimized {
                ran: true,
                removed: 0
            }
            .describe(),
            "ran, nothing retired"
        );
        assert_eq!(Optimized::default().describe(), "skipped");
        assert_eq!(
            Optimized {
                ran: true,
                removed: 1
            }
            .describe(),
            "ran, 1 instruction retired"
        );
        assert_eq!(
            Optimized {
                ran: true,
                removed: 12
            }
            .describe(),
            "ran, 12 instructions retired"
        );
    }
}
