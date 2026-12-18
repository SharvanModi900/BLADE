//! The declared-migration pass: does each step the author stated lead anywhere, and does each rename name
//! something this version really declares.

use crate::definition::migration::{Migration, Rename, concept};
use crate::identity::{AppVersion, Kind};

use super::*;

impl Checker<'_> {
    // ------------------------------------------------------------------ migrations

    /// Every declared migration step, checked for the things that make a step unusable rather than merely
    /// ambitious.
    ///
    /// What this pass does *not* decide is whether a step can be walked. `UAR081` (an alias with two meanings) and
    /// `UAR082` (an alias this build cannot carry state along) belong to
    /// [`alias`](crate::lifecycle::alias), because both turn on facts about a store being opened: which names it
    /// holds, and what its cells hold. A definition can declare a perfectly lawful rename that one particular
    /// directory cannot use, and refusing the document for that would be refusing it for something untrue.
    ///
    /// What is decidable inside the document is stated here:
    ///
    /// * a step that bridges a version to itself, or that duplicates another step, declares nothing
    ///   (`UAR112`, `UAR110`);
    /// * a chain no store can finish walking, because the step's far end joins nothing that reaches this version
    ///   (`UAR112`);
    /// * a rename whose target this version does not declare, which would move state onto a concept that does not
    ///   exist (`UAR201`).
    pub(super) fn migrations(&mut self) {
        let steps = self.ir.migrations.clone();
        if steps.is_empty() {
            return;
        }
        let reachable = reaching_versions(&self.ir.app, &steps);
        for (index, step) in steps.iter().enumerate() {
            let location = Loc::field(["migrations", &index.to_string()]);
            if step.from == step.to {
                self.error(
                    code::VERSION_INVALID,
                    location.clone(),
                    format!(
                        "a migration from {} to {} states no step: a version cannot be carried into itself",
                        step.from, step.to
                    ),
                );
            }
            if !reachable.contains(&step.to) {
                self.error(
                    code::VERSION_INVALID,
                    location.push(Key::name("to")),
                    format!(
                        "a migration to {} leads nowhere: this application declares {}, and no step \
                         declared here starts at {}",
                        step.to, self.ir.app.version, step.to
                    ),
                );
            }
            if let Some((other, _)) = steps
                .iter()
                .enumerate()
                .find(|(other, claimed)| *other != index && **claimed == *step)
            {
                self.error(
                    code::IDENTITY_CONFLICT,
                    location.clone(),
                    format!(
                        "the step {} to {} is also declared at migrations[{other}]: one migration states \
                         one step, and a repeated one leaves the walk with two ways to arrive",
                        step.from, step.to
                    ),
                );
            }
            for rename in &step.renames {
                self.rename_target(rename, &location);
            }
        }
    }

    /// Whether the name a rename moves *into* is a concept this version really declares.
    ///
    /// Asked of the IR's own indexes, so that this pass and the rewrite that later walks a state answer it from
    /// one source. A target that is not declared cannot be renamed to: the rewrite would move every cell onto a
    /// field no declaration covers, and the store would refuse the result as
    /// [`MEM_FIELD_UNDECLARED`](crate::diagnostic::code::MEM_FIELD_UNDECLARED) with no way to name the line of the
    /// definition that caused it.
    fn rename_target(&mut self, rename: &Rename, location: &Loc) {
        let declared = match rename.kind {
            // A bare name. A unit or relation rename is refused later, by the alias table, for reasons about
            // instances rather than about names — so a declared one passes here and its author hears the truer
            // sentence from the engine that cannot carry it.
            Kind::Unit | Kind::Relation | Kind::View => {
                self.ir.unit(rename.to).is_some()
                    || self.ir.relation(rename.to).is_some()
                    || self.ir.view(rename.to).is_some()
            }
            Kind::Property | Kind::Attribute => self.ir.field(rename.to).is_some(),
            Kind::Element => self.ir.element(rename.to).is_some(),
            _ => false,
        };
        if declared {
            return;
        }
        let spelling = self.ir.symbol_path(rename.to).to_string();
        self.error(
            code::UNKNOWN_PROPERTY,
            location.clone(),
            format!(
                "a rename to '{spelling}' names no {} this version declares, so the state would be moved \
                 onto a concept that does not exist",
                concept(rename.kind)
            ),
        );
    }
}

/// Which versions a store can arrive at and then keep walking towards the one this definition declares.
///
/// The declared version starts the set, because that is where every chain must end: a step arriving there is
/// usable by definition, and a step arriving nowhere near it cannot be completed by this build. Closing the set
/// backwards along the steps is what lets a chain of any length pass while a step dangling off the end of it —
/// a rename into a version nobody migrates *from* — is reported.
fn reaching_versions(
    app: &crate::definition::ir::AppDecl,
    steps: &[Migration],
) -> HashSet<AppVersion> {
    let mut reached = HashSet::new();
    reached.insert(app.version);
    loop {
        let mut grew = false;
        for step in steps {
            if reached.contains(&step.to) && reached.insert(step.from) {
                grew = true;
            }
        }
        if !grew {
            return reached;
        }
    }
}
