use super::*;
use crate::dependency::Source;

// Every arm below that resolves records what it resolved, as written. The three kinds of source are
// not interchangeable and the distinction is the whole point: reading a property does not care
// whether the instance exists, reading a unit cares only about membership, and reading across a
// relation cares about the edge. Recording them together is what would make "recompute everything in
// the unit" the only sound answer.
//
// The path text travels with the sources because the execution image has to emit an instruction
// without resolving a name again: `this.total` and `sum(order.total)` touch the same field and need
// different access.

impl Checker<'_> {
    // ------------------------------------------------------------- resolution

    /// Resolve a dotted reference against the current scope.
    pub(super) fn resolve(
        &mut self,
        path: &crate::definition::expression::Path,
        scope: Scope,
        location: &Loc,
    ) -> Option<Ty> {
        let segments: Vec<&str> = path.segments.iter().map(|s| &*s.text).collect();
        let root = segments[0];
        let tail = segments.get(1).copied();
        let here = self.at(location, path.segments[0].span.start);
        let joined = path.joined();
        if segments.len() > 2 {
            self.error(
                code::UNKNOWN_PROPERTY,
                here,
                format!(
                    "'{joined}' navigates more than one step; reach another concept through a \
                     declared relation instead of walking into it"
                ),
            );
            return None;
        }

        if root == "this" {
            let Some(name) = tail else {
                self.error(
                    code::CONSTRAINT_SCOPE_MISSING,
                    here,
                    "'this' names an instance, not a value; write 'this.<property>'",
                );
                return None;
            };
            return self.scope_field(name, scope, &here);
        }
        if root == "_input" {
            let Some(name) = tail else {
                self.error(code::UNKNOWN_PROPERTY, here, "'_input' needs a field name");
                return None;
            };
            let Scope::Operation(index) = scope else {
                self.error(
                    code::UNKNOWN_PROPERTY,
                    here,
                    "'_input' is only meaningful inside an operation",
                );
                return None;
            };
            let field = self.ir.operations[index]
                .inputs
                .iter()
                .find(|field| &*field.name == name)
                .map(|field| (field.id, field.type_.clone()));
            return match field {
                Some((input_id, type_)) => {
                    // An argument is state the caller supplied, not state the runtime holds: it is
                    // recorded so a guard can be compiled, and it earns no edge in the graph.
                    self.read(&joined, &[Source::Field(input_id)], false, &here);
                    Some(Ty::value(type_))
                }
                None => {
                    self.error(
                        code::UNKNOWN_PROPERTY,
                        here,
                        format!(
                            "operation '{}' has no input '{name}'",
                            self.ir.operations[index].name
                        ),
                    );
                    None
                }
            };
        }

        // A body's own name outranks every other reading of it, which is what makes
        // `{"find": "product", "as": "product"}` mean the row from that statement on: the body is a sequence
        // and the sequence is what the author wrote. Elsewhere the list is empty, so this arm is inert.
        let local = self
            .locals
            .iter()
            .rev()
            .find(|local| &*local.name == root)
            .cloned();
        if let Some(local) = local {
            let unit = local.unit;
            let slot = Some(Slot {
                local: local.binding,
                unit,
            });
            let reached = tail.and_then(|name| {
                self.ir
                    .unit(unit)
                    .and_then(|unit| unit.property(name))
                    .map(|property| (property.id, property.type_.clone(), property.is_derived()))
            });
            return match tail {
                None => {
                    // A name bound to an instance reads the instance, which is a claim about membership and
                    // not about any one column — and the claim the footprint has to have promised.
                    self.read_slot(&joined, &[Source::Members(unit)], false, slot, &here);
                    Some(Ty::value(Type::Unit(unit)))
                }
                Some(name) => match reached {
                    // One row, one value: never a set, which is the whole reason a body may write it back.
                    Some((property_id, type_, derived)) => {
                        self.read_slot(&joined, &[Source::Field(property_id)], false, slot, &here);
                        Some(Ty::property(type_, derived))
                    }
                    None => {
                        let unit = self
                            .ir
                            .unit(unit)
                            .map(|unit| unit.name.to_string())
                            .unwrap_or_default();
                        self.error(
                            code::UNKNOWN_PROPERTY,
                            here,
                            format!("unit '{unit}' has no property '{name}'"),
                        );
                        None
                    }
                },
            };
        }

        // A bare name first means something in scope.
        let in_scope = self
            .scope_unit(scope)
            .and_then(|unit| unit.property(root))
            .map(|property| (property.id, property.type_.clone(), property.is_derived()));
        if let Some((property_id, type_, derived)) = in_scope {
            self.read(&joined, &[Source::Field(property_id)], false, &here);
            return self.field_result(type_, derived, tail, root, &joined, &here);
        }
        let in_relation = self
            .scope_relation(scope)
            .and_then(|relation| relation.attribute(root))
            .map(|attribute| {
                (
                    attribute.id,
                    attribute.type_.clone(),
                    attribute.is_derived(),
                )
            });
        if let Some((attribute_id, type_, derived)) = in_relation {
            self.read(&joined, &[Source::Field(attribute_id)], false, &here);
            return self.field_result(type_, derived, tail, root, &joined, &here);
        }
        // An operation input is an argument, not stored state: nothing the runtime changed earlier
        // alters it, so it earns no fact and stays out of the graph without a special case.
        if let Scope::Operation(index) = scope {
            let input = self.ir.operations[index]
                .inputs
                .iter()
                .find(|f| &*f.name == root)
                .map(|f| (f.id, f.type_.clone()));
            if let Some((input_id, type_)) = input {
                self.read(&joined, &[Source::Field(input_id)], false, &here);
                return self.field_result(type_, false, tail, root, &joined, &here);
            }
        }

        // Then a unit: the whole collection, or a projection over it.
        if let Some(index) = self.ir.units.iter().position(|u| &*u.name == root) {
            let unit_id = self.unit(index)?.id;
            // Copy what is needed out of the IR first: `observes` mutates the checker, so no borrow
            // of `self` may be held across it.
            let projected = tail.and_then(|name| {
                self.ir.units[index]
                    .property(name)
                    .map(|property| (property.id, property.type_.inner().clone()))
            });
            return match tail {
                None => {
                    self.read(&joined, &[Source::Members(unit_id)], true, &here);
                    Some(Ty::collection(Type::Unit(unit_id)))
                }
                Some(name) => match projected {
                    Some((property_id, type_)) => {
                        // A projection has to find the instances before it can read a column, so it
                        // depends on membership as well as on the field.
                        self.read(
                            &joined,
                            &[Source::Members(unit_id), Source::Field(property_id)],
                            true,
                            &here,
                        );
                        Some(Ty::collection(type_))
                    }
                    None => {
                        self.error(
                            code::UNKNOWN_PROPERTY,
                            here.clone(),
                            format!("unit '{root}' has no property '{name}'"),
                        );
                        None
                    }
                },
            };
        }

        // Then a relation: a traversal from the current instance.
        if let Some(index) = self.ir.relations.iter().position(|r| &*r.name == root) {
            if let Scope::Relation { relation: same, .. } = scope
                && same == index
            {
                self.error(
                    code::RELATION_ATTRIBUTE_CONFLICT,
                    here.clone(),
                    format!(
                        "a rule attached to relation '{root}' cannot traverse that same relation; \
                         state it on one of the units instead"
                    ),
                );
                return None;
            }
            let relation = self.ir.relations.get(index)?;
            let (relation_id, far_side, attributes) =
                (relation.id, relation.to, relation.attributes.clone());
            if let Some(name) = tail {
                let attribute = attributes
                    .iter()
                    .find(|a| &*a.name == name)
                    .map(|a| (a.id, a.type_.inner().clone()));
                if let Some((attribute_id, type_)) = attribute {
                    // An attribute hangs off the edge, so the link set and the column are what this
                    // reads; the endpoints' own membership is not involved.
                    self.read(
                        &joined,
                        &[Source::Links(relation_id), Source::Field(attribute_id)],
                        true,
                        &here,
                    );
                    return Some(Ty::collection(type_));
                }
                // The far endpoint is a set of instances even inside a relation rule: the rule is
                // evaluated per edge, but a property named across a second relation still ranges
                // over everything attached to that endpoint. Aggregation makes the count explicit.
                let reached = self.other_side(index, scope).and_then(|unit| {
                    unit.property(name)
                        .map(|property| (unit.id, property.id, property.type_.inner().clone()))
                });
                if let Some((unit_id, property_id, type_)) = reached {
                    // Traversing reaches instances through an edge, so three separate things can each
                    // change and invalidate the answer: the links, the far membership and the column.
                    self.read(
                        &joined,
                        &[
                            Source::Links(relation_id),
                            Source::Members(unit_id),
                            Source::Field(property_id),
                        ],
                        true,
                        &here,
                    );
                    return Some(Ty::collection(type_));
                }
                self.error(
                    code::UNKNOWN_PROPERTY,
                    here.clone(),
                    format!(
                        "'{root}.{name}' is neither an attribute of relation '{root}' nor a \
                         property of the unit it reaches"
                    ),
                );
                return None;
            }
            // A bare relation name denotes the set of instances it reaches. At application scope
            // there is no standing point, so an unqualified name means the whole edge set and the
            // reachable side is the declared `to`; anywhere else it is the endpoint opposite the
            // one the expression stands on.
            let reached = if matches!(scope, Scope::App) {
                self.ir.unit(far_side).map(|unit| unit.id)
            } else {
                self.other_side(index, scope).map(|unit| unit.id)
            };
            let Some(unit_id) = reached else {
                self.error(
                    code::UNKNOWN_RELATION,
                    here.clone(),
                    format!(
                        "relation '{root}' reaches no unit in this scope, so '{joined}' cannot be \
                         resolved"
                    ),
                );
                return None;
            };
            self.read(
                &joined,
                &[Source::Links(relation_id), Source::Members(unit_id)],
                true,
                &here,
            );
            return Some(Ty::collection(Type::Unit(unit_id)));
        }

        if self.in_body() {
            // Inside a body an unknown root is almost always a statement that reached above itself, and the
            // remedy is a different sentence from the one a rule needs.
            self.error(
                code::OPERATION_BODY_UNKNOWN_NAME,
                here,
                format!(
                    "'{joined}' is not something this body can reach: '{root}' was never found or created \
                     by an earlier statement, and is not an argument, a unit or a relation either"
                ),
            );
            return None;
        }
        self.error(
            code::UNKNOWN_PROPERTY,
            here,
            format!(
                "'{joined}' is not a property in scope, nor a unit or a relation of this application"
            ),
        );
        None
    }

    /// A scope field is a single value; navigation beyond it is not implied by a dot.
    pub(super) fn field_result(
        &mut self,
        type_: Type,
        derived: bool,
        tail: Option<&str>,
        root: &str,
        joined: &str,
        here: &Loc,
    ) -> Option<Ty> {
        match tail {
            None => Some(Ty::property(type_, derived)),
            Some(name) => {
                self.error(
                    code::UNKNOWN_PROPERTY,
                    here.clone(),
                    format!(
                        "'{joined}' cannot be resolved: '{root}' is a {type_}, and UAR does not \
                         infer a relationship from a dot; declare a relation to reach '{name}'"
                    ),
                );
                None
            }
        }
    }

    /// Resolve `this.<name>` inside a unit, relation or operation scope.
    pub(super) fn scope_field(&mut self, name: &str, scope: Scope, location: &Loc) -> Option<Ty> {
        match scope {
            Scope::Unit(index) => {
                let property = self.unit(index).and_then(|unit| {
                    unit.property(name)
                        .map(|p| (p.id, p.type_.clone(), p.is_derived()))
                });
                match property {
                    Some((property_id, type_, derived)) => {
                        // `this` is the instance the rule is standing on, so its existence is the
                        // scope rather than a read: only the column can change underneath it.
                        self.read(
                            &format!("this.{name}"),
                            &[Source::Field(property_id)],
                            false,
                            location,
                        );
                        Some(Ty::property(type_, derived))
                    }
                    None => {
                        let unit = self
                            .unit(index)
                            .map(|u| u.name.to_string())
                            .unwrap_or_default();
                        self.error(
                            code::UNKNOWN_PROPERTY,
                            location.clone(),
                            format!("unit '{unit}' has no property '{name}'"),
                        );
                        None
                    }
                }
            }
            Scope::Relation { relation, .. } => {
                let attribute = self
                    .ir
                    .relations
                    .get(relation)
                    .and_then(|r| r.attribute(name))
                    .map(|a| (a.id, a.type_.clone(), a.is_derived()));
                match attribute {
                    Some((attribute_id, type_, derived)) => {
                        self.read(
                            &format!("this.{name}"),
                            &[Source::Field(attribute_id)],
                            false,
                            location,
                        );
                        Some(Ty::property(type_, derived))
                    }
                    None => {
                        // Endpoints are addressable through `this` as well, but only by their
                        // instance identity, which no M1 expression can name.
                        let label = self
                            .ir
                            .relations
                            .get(relation)
                            .map(|r| r.name.to_string())
                            .unwrap_or_default();
                        self.error(
                            code::UNKNOWN_PROPERTY,
                            location.clone(),
                            format!("relation '{label}' has no attribute '{name}'"),
                        );
                        None
                    }
                }
            }
            Scope::Operation(index) => {
                let input = self.ir.operations[index]
                    .inputs
                    .iter()
                    .find(|f| &*f.name == name)
                    .map(|f| (f.id, f.type_.clone()));
                match input {
                    Some((input_id, type_)) => {
                        self.read(
                            &format!("this.{name}"),
                            &[Source::Field(input_id)],
                            false,
                            location,
                        );
                        Some(Ty::value(type_))
                    }
                    None => {
                        self.error(
                            code::UNKNOWN_PROPERTY,
                            location.clone(),
                            format!(
                                "operation '{}' has no input '{name}'",
                                self.ir.operations[index].name
                            ),
                        );
                        None
                    }
                }
            }
            Scope::App => {
                self.error(
                    code::CONSTRAINT_SCOPE_MISSING,
                    location.clone(),
                    "'this' has no meaning in an application-wide rule; attach it to a unit",
                );
                None
            }
        }
    }

    /// The unit reached by traversing a relation away from the scope.
    pub(super) fn other_side(&self, relation: usize, scope: Scope) -> Option<&UnitIr> {
        let relation = self.ir.relations.get(relation)?;
        let here = match scope {
            Scope::Unit(index) => self.unit(index).map(|u| u.id),
            Scope::Relation { focus, .. } => self.unit(focus).map(|u| u.id),
            Scope::App | Scope::Operation(_) => None,
        }?;
        if relation.from == here {
            self.ir.unit(relation.to)
        } else if relation.to == here {
            self.ir.unit(relation.from)
        } else {
            None
        }
    }
}
