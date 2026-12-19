//! The write instructions: creating, erasing, standing on and linking instances.

use crate::definition::ir::{Cardinality, Effect, FieldOwner, OnDelete};
use crate::dependency::change::Change;
use crate::diagnostic::Loc;
use crate::execution::host::Focus;
use crate::execution::regs::Cell;
use crate::execution::trace::Trace;
use crate::execution::trap::{Kind, Trap};
use crate::identity::{ObjId, SymbolId};
use crate::value::Value;

use super::Frame;

impl<'a> Frame<'a> {
    /// `MEM.STORE`.
    pub fn store(&mut self, field: SymbolId, value: Value, at: &Loc) -> Result<(), Trap> {
        let obj = self.require_instance("MEM.STORE", at)?;
        let property = self.runtime.property(field, at, "MEM.STORE")?;
        self.effect_of(field, at, "MEM.STORE")?;
        if value.is_missing() {
            if property.required {
                return Err(Trap::new(
                    Kind::ArgumentMissing,
                    at.clone(),
                    "MEM.STORE",
                    format!(
                        "'{}' is required and cannot be erased",
                        self.runtime.ir.symbol_path(field)
                    ),
                ));
            }
            self.state.write(obj, field, Value::Missing);
            self.wrote(Change::Cell { field, obj });
            return Ok(());
        }
        self.check_declared(field, property, &value, at, "MEM.STORE")?;
        self.state.write(obj, field, value);
        self.wrote(Change::Cell { field, obj });
        Ok(())
    }

    /// `MEM.CREATE`.
    pub fn create(&mut self, unit: SymbolId, at: &Loc) -> Result<Cell, Trap> {
        if !self.may(Effect::Unit(unit)) {
            return Err(self.denied(
                at,
                "MEM.CREATE",
                self.runtime.ir.symbol_path(unit),
                "creating an instance",
            ));
        }
        let obj = self.state.create(unit);
        // A new instance is a membership change and nothing else: no cell of it has moved, which is the
        // distinction [`Change`] keeps, and the derivations that aggregate over the unit are the ones reached.
        self.wrote(Change::Member { obj });
        Ok(Cell::Scalar(Value::Ref(obj)))
    }

    /// `MEM.DROP`. `restrict` is decided here, because a rule that blocks a deletion is a policy the
    /// caller has to be told about rather than a graph error. `cascade` is *not* walked: the host erases
    /// the instance it is given, and the graph drops the edges that touched it, so the far side of a
    /// cascading relation survives the call. [`OnDelete::Cascade`] carries why the walk is waiting on a
    /// cycle proof the checker cannot yet give.
    pub fn drop_object(&mut self, value: Value, at: &Loc) -> Result<(), Trap> {
        let obj = match value {
            Value::Ref(obj) => obj,
            other => {
                return Err(Trap::new(
                    Kind::TypeMismatch,
                    at.clone(),
                    "MEM.DROP",
                    format!("it needs an instance and met {}", other.tag().label()),
                ));
            }
        };
        if !self.may(Effect::Unit(obj.unit)) {
            return Err(self.denied(
                at,
                "MEM.DROP",
                self.runtime.ir.symbol_path(obj.unit),
                "deleting an instance of",
            ));
        }
        let there = self.state.exists(obj);
        self.record(Trace::Exists { obj, saw: there });
        if !there {
            return Err(Trap::new(
                Kind::StateRefused,
                at.clone(),
                "MEM.DROP",
                format!("{obj} does not exist"),
            ));
        }
        // A `restrict` rule blocks the deletion: the ledger must not end up pointing at nothing.
        let mut lost: Vec<Change> = Vec::new();
        for relation in self.runtime.ir.relations_of(obj.unit) {
            let rule = if relation.from == obj.unit {
                relation.on_delete
            } else {
                relation.on_delete_inverse
            };
            let edges = self.state.edges(relation.id);
            self.record(Trace::Edges {
                relation: relation.id,
                ends: edges.clone(),
            });
            // An erased instance takes its edges with it, and the edges are the answers that changed: a
            // purchase's total moved because one of its lines went away. Asking the graph after the erase
            // would find no link to walk, so the pairs are named here, while they are still there to see.
            lost.extend(
                edges
                    .iter()
                    .filter(|(from, to)| *from == obj || *to == obj)
                    .map(|(from, to)| Change::Edge {
                        relation: relation.id,
                        from: *from,
                        to: *to,
                    }),
            );
            let blocking = edges
                .into_iter()
                .any(|(from, to)| (from == obj || to == obj) && rule == OnDelete::Restrict);
            if blocking {
                return Err(Trap::new(
                    Kind::ConstraintViolated,
                    at.clone(),
                    "MEM.DROP",
                    format!(
                        "'{}' has `restrict` on {obj}, which still participates in it",
                        relation.name
                    ),
                ));
            }
        }
        self.state.erase(obj);
        self.wrote(Change::Member { obj });
        for change in lost {
            self.wrote(change);
        }
        Ok(())
    }

    /// `MEM.STAND` — make the instance on the stack the one every focus-bound write lands on.
    ///
    /// This is what lets a body write to the row it *found*: `MEM.STORE` writes a field of the focus and takes
    /// no operand naming which object it means, because which object it means is a property of the activation
    /// rather than of the instruction. Checking the reference's own unit against the one the compiler carried
    /// is what turns a stale artifact into a refusal instead of a product's field written onto a supplier, and
    /// checking existence is what stops a write conjuring an instance nobody created.
    pub fn stand(&mut self, unit: SymbolId, value: Value, at: &Loc) -> Result<(), Trap> {
        let obj = match value {
            Value::Ref(obj) => obj,
            other => {
                return Err(Trap::new(
                    Kind::TypeMismatch,
                    at.clone(),
                    "MEM.STAND",
                    format!("it needs an instance and met {}", other.tag().label()),
                ));
            }
        };
        if obj.unit != unit {
            return Err(Trap::new(
                Kind::StaleImage,
                at.clone(),
                "MEM.STAND",
                format!(
                    "the plan stands on an instance of '{}' and met {obj}, which is one of '{}'",
                    self.runtime.ir.symbol_path(unit),
                    self.runtime.ir.symbol_path(obj.unit)
                ),
            ));
        }
        // Recorded as a fact the call reasoned from, exactly as `MEM.DROP` records it: standing on an instance
        // *is* reading that it exists, and a later transaction has to know that this call would have changed
        // its mind had someone else deleted it first.
        let there = self.state.exists(obj);
        self.record(Trace::Exists { obj, saw: there });
        if !there {
            return Err(Trap::new(
                Kind::StateRefused,
                at.clone(),
                "MEM.STAND",
                format!("{obj} does not exist, so nothing can be written to it"),
            ));
        }
        self.focus = Focus::Instance(obj);
        Ok(())
    }

    /// `GR.LINK`.
    pub fn link(
        &mut self,
        relation_id: SymbolId,
        from: Value,
        to: Value,
        at: &Loc,
    ) -> Result<(), Trap> {
        let (from, to) = self.ends(&from, &to, at, "GR.LINK")?;
        if !self.may(Effect::Relation(relation_id)) {
            return Err(self.denied(
                at,
                "GR.LINK",
                self.runtime.ir.symbol_path(relation_id),
                "linking through",
            ));
        }
        let relation = self.runtime.relation(relation_id, at, "GR.LINK")?;
        for (obj, expected, side) in [(from, relation.from, "from"), (to, relation.to, "to")] {
            let there = self.state.exists(obj);
            self.record(Trace::Exists { obj, saw: there });
            if !there {
                return Err(Trap::new(
                    Kind::StateRefused,
                    at.clone(),
                    "GR.LINK",
                    format!("{obj} does not exist, so it cannot be the {side} of an edge"),
                ));
            }
            if obj.unit != expected {
                return Err(Trap::new(
                    Kind::TypeMismatch,
                    at.clone(),
                    "GR.LINK",
                    format!(
                        "'{}' joins {} to {}; {obj} is not on the {side} side",
                        relation.name,
                        self.runtime.ir.symbol_path(relation.from),
                        self.runtime.ir.symbol_path(relation.to)
                    ),
                ));
            }
        }
        // Cardinality is part of the declaration, so an edge that breaks it breaks the definition rather
        // than merely looking untidy.
        let unique_from = matches!(
            relation.cardinality,
            Cardinality::OneToOne | Cardinality::ManyToOne
        );
        let unique_to = matches!(
            relation.cardinality,
            Cardinality::OneToOne | Cardinality::OneToMany
        );
        let edges = self.state.edges(relation_id);
        self.record(Trace::Edges {
            relation: relation_id,
            ends: edges.clone(),
        });
        if unique_from && edges.iter().any(|(a, _)| *a == from) {
            return Err(Trap::new(
                Kind::ConstraintViolated,
                at.clone(),
                "GR.LINK",
                format!("'{}' allows one edge from {from}", relation.name),
            ));
        }
        if unique_to && edges.iter().any(|(_, b)| *b == to) {
            return Err(Trap::new(
                Kind::ConstraintViolated,
                at.clone(),
                "GR.LINK",
                format!("'{}' allows one edge into {to}", relation.name),
            ));
        }
        self.state.connect(relation_id, from, to);
        self.wrote(Change::Edge {
            relation: relation_id,
            from,
            to,
        });
        Ok(())
    }

    /// `GR.UNLINK`.
    pub fn unlink(
        &mut self,
        relation_id: SymbolId,
        from: Value,
        to: Value,
        at: &Loc,
    ) -> Result<(), Trap> {
        let (from, to) = self.ends(&from, &to, at, "GR.UNLINK")?;
        if !self.may(Effect::Relation(relation_id)) {
            return Err(self.denied(
                at,
                "GR.UNLINK",
                self.runtime.ir.symbol_path(relation_id),
                "unlinking",
            ));
        }
        self.state.disconnect(relation_id, from, to);
        self.wrote(Change::Edge {
            relation: relation_id,
            from,
            to,
        });
        Ok(())
    }

    fn ends(
        &self,
        from: &Value,
        to: &Value,
        at: &Loc,
        op: &'static str,
    ) -> Result<(ObjId, ObjId), Trap> {
        let pair = |value: &Value| match value {
            Value::Ref(obj) => Ok(*obj),
            other => Err(Trap::new(
                Kind::TypeMismatch,
                at.clone(),
                op,
                format!("an edge needs instances and met {}", other.tag().label()),
            )),
        };
        Ok((pair(from)?, pair(to)?))
    }

    fn require_instance(&self, op: &'static str, at: &Loc) -> Result<ObjId, Trap> {
        self.focus.instance().ok_or_else(|| {
            Trap::new(
                Kind::StateRefused,
                at.clone(),
                op,
                format!(
                    "{op} stands on {}, which is not one instance",
                    self.focus.describe()
                ),
            )
        })
    }

    fn may(&self, effect: Effect) -> bool {
        self.effects.contains(&effect)
    }

    /// The unit or relation that owns a field must be in the declared write set.
    fn effect_of(&self, field: SymbolId, at: &Loc, op: &'static str) -> Result<(), Trap> {
        let owner = match self.runtime.ir.field_owner(field) {
            Some(FieldOwner::Unit(i, _)) => Effect::Unit(self.runtime.ir.units[i].id),
            Some(FieldOwner::Relation(i, _)) => Effect::Relation(self.runtime.ir.relations[i].id),
            None => {
                return Err(Trap::new(
                    Kind::StaleImage,
                    at.clone(),
                    op,
                    format!(
                        "'{}' is an operation argument, which cannot be written to state",
                        self.runtime.ir.symbol_path(field)
                    ),
                ));
            }
        };
        if self.may(owner) {
            Ok(())
        } else {
            Err(self.denied(at, op, self.runtime.ir.symbol_path(field), "writing"))
        }
    }

    fn denied(&self, at: &Loc, op: &'static str, what: &str, verb: &str) -> Trap {
        let name = self
            .operation
            .and_then(|id| self.runtime.ir.operation(id))
            .map(|operation| &*operation.name)
            .unwrap_or("<derivation>");
        Trap::new(
            Kind::EffectDenied,
            at.clone(),
            op,
            format!("'{name}' never declared that it may {verb} {what}"),
        )
    }
}
