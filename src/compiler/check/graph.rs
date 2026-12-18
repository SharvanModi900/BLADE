use super::*;

impl Checker<'_> {
    pub(super) fn relations(&mut self) {
        let count = self.ir.relations.len();
        for index in 0..count {
            let name = self.ir.relations[index].name.to_string();
            let location = Loc::field(["relations", &name]);
            let (from, to) = {
                let relation = &self.ir.relations[index];
                (relation.from, relation.to)
            };
            let from_unit = self.ir.unit(from).map(|u| u.name.to_string());
            let to_unit = self.ir.unit(to).map(|u| u.name.to_string());
            if from_unit.is_none() || to_unit.is_none() {
                let missing: Vec<String> = [
                    from_unit
                        .is_none()
                        .then(|| format!("'from' {}", self.ir.symbol_path(from))),
                    to_unit
                        .is_none()
                        .then(|| format!("'to' {}", self.ir.symbol_path(to))),
                ]
                .into_iter()
                .flatten()
                .collect();
                self.error(
                    code::RELATION_ENDPOINT_MISSING,
                    location.clone(),
                    format!(
                        "relation '{name}' connects units that do not exist: {}",
                        missing.join(" and ")
                    ),
                );
            }
            let relation = &self.ir.relations[index];
            if relation.from == relation.to {
                let unit = self
                    .ir
                    .unit(relation.from)
                    .map(|u| u.name.to_string())
                    .unwrap_or_else(|| "?".to_string());
                self.error(
                    code::SELF_RELATION_UNSUPPORTED,
                    location.clone(),
                    format!(
                        "relation '{name}' joins '{unit}' to itself; until an edge can declare a role \
                         for each end, 'from' and 'to' cannot mean anything distinct and traversal, \
                         cardinality and deletion would each guess"
                    ),
                );
            }
            if relation.on_delete == OnDelete::Cascade
                && relation.on_delete_inverse == OnDelete::Cascade
            {
                self.error(
                    code::RELATION_CASCADE_CYCLE,
                    location.clone(),
                    format!(
                        "relation '{name}' cascades in both directions, so a deletion would never \
                         terminate"
                    ),
                );
            }
            if matches!(
                relation.cardinality,
                Cardinality::OneToOne | Cardinality::ManyToOne
            ) && relation.on_delete == OnDelete::Detach
                && relation.attributes.is_empty()
            {
                self.warn(
                    code::RELATION_ATTRIBUTE_CONFLICT,
                    location.clone(),
                    format!(
                        "relation '{name}' is {}, detaches on delete and stores nothing, so the \
                         removal of an edge is unobservable",
                        relation.cardinality.as_str()
                    ),
                );
            }
            let focus = self
                .ir
                .units
                .iter()
                .position(|u| u.id == from)
                .unwrap_or(usize::MAX);
            let attributes: Vec<PropertyIr> = self.ir.relations[index].attributes.clone();
            for attribute in &attributes {
                let field = location
                    .push(Key::name("attributes"))
                    .push(Key::name(&*attribute.name));
                self.property(
                    attribute,
                    &name,
                    Scope::Relation {
                        relation: index,
                        focus,
                    },
                    &field,
                );
            }
        }
        // Cascade cycles that span two or more relations are a genuine hazard, but detecting them needs
        // a walk over the unit graph. Milestone 4 built the memory engine without closing this: nothing
        // erases transitively yet (the `cascade` rule is declared but not walked, and `OnDelete::Cascade`
        // says why), so the hazard stays theoretical rather than reachable. It is recorded here as an open
        // gap, and deliberately not approximated — a partial graph could produce a false all-clear, which
        // is the one outcome worse than no check.
    }

    pub(super) fn constraints(&mut self) {
        let count = self.ir.constraints.len();
        for index in 0..count {
            let name = self.ir.constraints[index].name.to_string();
            let location = Loc::field(["constraints", &name]);
            let target = self.ir.constraints[index].on;
            let scope = match target {
                None => Scope::App,
                Some(id) => match self.resolve_scope(id, &name, &location) {
                    Some(scope) => scope,
                    None => continue,
                },
            };
            let expr = self.ir.constraints[index].expr.clone();
            let severity = self.ir.constraints[index].severity;
            let id = self.ir.constraints[index].id;
            let at = location.push(Key::name("check"));
            // A constraint never produces a value, but it must be re-evaluated when what it reads
            // changes, so it enters the graph as a consumer and never as a source.
            let inferred = self.observing(Reader::State(Observer::Constraint(id)), move |this| {
                this.infer(&expr, scope, at)
            });
            if !self.is_failed(&inferred) {
                if inferred.set {
                    self.error(
                        code::CONSTRAINT_NOT_BOOLEAN,
                        location.clone(),
                        format!("constraint '{name}' evaluates to a collection"),
                    );
                } else if inferred.type_ != Type::Bool {
                    self.error(
                        code::CONSTRAINT_NOT_BOOLEAN,
                        location.clone(),
                        format!(
                            "constraint '{name}' evaluates to {}, not a bool",
                            inferred.type_
                        ),
                    );
                }
            }
            if severity == Severity::Warning {
                self.warn(
                    code::CONSTRAINT_UNREFERENCED,
                    location.clone(),
                    format!(
                        "constraint '{name}' only warns, so state can still reach the condition it \
                         calls undesirable"
                    ),
                );
            }
        }
    }

    /// Attach a constraint to the instance or edge it quantifies over.
    pub(super) fn resolve_scope(
        &mut self,
        id: SymbolId,
        name: &str,
        location: &Loc,
    ) -> Option<Scope> {
        if let Some(index) = self.ir.units.iter().position(|u| u.id == id) {
            return Some(Scope::Unit(index));
        }
        if let Some(index) = self.ir.relations.iter().position(|r| r.id == id) {
            let focus = {
                let relation = &self.ir.relations[index];
                self.ir.units.iter().position(|u| u.id == relation.from)
            };
            return match focus {
                Some(focus) => Some(Scope::Relation {
                    relation: index,
                    focus,
                }),
                None => {
                    self.error(
                        code::CONSTRAINT_ON_UNKNOWN,
                        location.clone(),
                        format!(
                            "constraint '{name}' is attached to a relation whose endpoints are \
                             unresolved"
                        ),
                    );
                    None
                }
            };
        }
        self.error(
            code::CONSTRAINT_ON_UNKNOWN,
            location.clone(),
            format!(
                "constraint '{name}' is attached to '{}', which is neither a unit nor a relation",
                self.ir.symbol_path(id)
            ),
        );
        None
    }
}
