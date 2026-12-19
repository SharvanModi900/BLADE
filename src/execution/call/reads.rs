//! The read instructions: every answer the activation takes from the state graph.

use crate::definition::expression::BinOp;
use crate::definition::ir::FieldOwner;
use crate::dependency::Observer;
use crate::diagnostic::Loc;
use crate::execution::host::Focus;
use crate::execution::kernel;
use crate::execution::regs::Cell;
use crate::execution::trace::Trace;
use crate::execution::trap::{Kind, Trap};
use crate::identity::{ObjId, SymbolId};
use crate::value::Value;

use super::Frame;

impl<'a> Frame<'a> {
    /// `MEM.LOAD` — one field of the instance this frame stands on.
    ///
    /// A derived property has no stored cell, so reading it *evaluates* it. That is not an optimisation
    /// the engine may skip: the shop's `available` says two rules cannot disagree with it because there is
    /// nothing to disagree about, and that claim is only true if nothing ever writes it.
    pub fn load(&mut self, field: SymbolId, at: &Loc) -> Result<Cell, Trap> {
        let property = self.runtime.property(field, at, "MEM.LOAD")?;
        if property.derived.is_some() {
            let cell = self.entry(Observer::Derived(field), self.focus, at, "MEM.LOAD")?;
            let value = match cell {
                Cell::Scalar(value) => value,
                other => {
                    return Err(Trap::new(
                        Kind::TypeMismatch,
                        at.clone(),
                        "MEM.LOAD",
                        format!(
                            "'{}' derives to {} rather than a value",
                            self.runtime.ir.symbol_path(field),
                            other.shape()
                        ),
                    ));
                }
            };
            self.record(Trace::computed(self.focus, field, value.clone()));
            self.check_declared(field, property, &value, at, "MEM.LOAD")?;
            return Ok(Cell::Scalar(value));
        }
        let mut value = self.read(field, at, "MEM.LOAD")?;
        if value.is_missing() && property.required {
            // A required property with a declared default is never absent: `default` is the author saying
            // what the fact costs before anyone writes it. The memory engine will apply it on creation;
            // until then the read is where the declaration is honoured.
            if let Some(default) = property.default.clone() {
                value = default;
            }
        }
        if !value.is_missing() {
            self.check_declared(field, property, &value, at, "MEM.LOAD")?;
        }
        Ok(Cell::Scalar(value))
    }

    /// `MEM.EDGE` — one attribute of the edge this frame stands on.
    pub fn edge(&mut self, field: SymbolId, at: &Loc) -> Result<Cell, Trap> {
        let property = self.runtime.property(field, at, "MEM.EDGE")?;
        let value = self.read(field, at, "MEM.EDGE")?;
        if value.is_missing() && property.required && property.default.is_some() {
            return Ok(Cell::Scalar(property.default.clone().unwrap()));
        }
        if !value.is_missing() {
            self.check_declared(field, property, &value, at, "MEM.EDGE")?;
        }
        Ok(Cell::Scalar(value))
    }

    /// One answer from the state graph, with the two refusals kept apart.
    fn read(&mut self, field: SymbolId, at: &Loc, op: &'static str) -> Result<Value, Trap> {
        self.owns(field, at, op)?;
        let answer = self.state.field(self.focus, field);
        // Recorded before the refusal is built, because the refusal *is* the fact: an activation that learned
        // the state could not answer this cell reasoned from exactly that, and a later writer that made the
        // cell answerable has contradicted it.
        self.record(Trace::field(self.focus, field, answer.clone()));
        answer.ok_or_else(|| {
            Trap::new(
                Kind::StateRefused,
                at.clone(),
                op,
                format!(
                    "the state cannot answer '{}' while standing on {}",
                    self.runtime.ir.symbol_path(field),
                    self.focus.describe()
                ),
            )
        })
    }

    /// Whether this focus is the kind of thing that can hold the field.
    ///
    /// The graph is deliberately schema-free — it answers `Missing` for any field of a live instance, because
    /// which cells exist is the memory engine's business and not this one's. That makes the unit boundary a
    /// check the *engine* has to perform, since it is the side that owns the definition. Reading a customer's
    /// name while standing on a product is not absence, it is a mistake, and answering it with a blank would
    /// turn a wrong question into a plausible one.
    fn owns(&self, field: SymbolId, at: &Loc, op: &'static str) -> Result<(), Trap> {
        let (what, holds) = match self.runtime.ir.field_owner(field) {
            Some(FieldOwner::Unit(i, _)) => (
                self.runtime
                    .ir
                    .symbol_path(self.runtime.ir.units[i].id)
                    .to_string(),
                matches!(self.focus, Focus::Instance(obj) if obj.unit == self.runtime.ir.units[i].id),
            ),
            Some(FieldOwner::Relation(i, _)) => (
                self.runtime
                    .ir
                    .symbol_path(self.runtime.ir.relations[i].id)
                    .to_string(),
                matches!(self.focus, Focus::Edge { relation, .. } if relation == self.runtime.ir.relations[i].id),
            ),
            None => {
                return Err(Trap::new(
                    Kind::StaleImage,
                    at.clone(),
                    op,
                    format!(
                        "'{}' is an operation argument, which no instance holds",
                        self.runtime.ir.symbol_path(field)
                    ),
                ));
            }
        };
        if holds {
            return Ok(());
        }
        Err(Trap::new(
            Kind::StateRefused,
            at.clone(),
            op,
            format!(
                "'{}' is a field of '{what}' and this stands on {}",
                self.runtime.ir.symbol_path(field),
                self.focus.describe()
            ),
        ))
    }

    /// The live value either way, without the declaration check: for a column's rows, which are checked
    /// against the column's own element type once, in [`Frame::column`], and for a [find](Frame::find)'s
    /// rows, which are not checked against anything — a row failing the rule is simply not the row.
    fn read_row(
        &mut self,
        obj: ObjId,
        field: SymbolId,
        at: &Loc,
        op: &'static str,
    ) -> Result<Value, Trap> {
        let property = self.runtime.property(field, at, op)?;
        if property.derived.is_some() {
            let focus = Focus::Instance(obj);
            let cell = self.entry(Observer::Derived(field), focus, at, op)?;
            let value = match cell {
                Cell::Scalar(value) => value,
                other => {
                    return Err(Trap::new(
                        Kind::TypeMismatch,
                        at.clone(),
                        op,
                        format!(
                            "'{}' derives to {}",
                            self.runtime.ir.symbol_path(field),
                            other.shape()
                        ),
                    ));
                }
            };
            self.record(Trace::computed(focus, field, value.clone()));
            return Ok(value);
        }
        // The set was reached by a scan of one unit, so every row of it is an instance that can hold the
        // field. `owns` is what says so, and a column of a relation's attribute is refused here rather than
        // answering with absence for every row.
        let saved = self.focus;
        self.focus = Focus::Instance(obj);
        let answer = self.read(field, at, op);
        self.focus = saved;
        answer.map(|value| {
            if value.is_missing() && property.required {
                if let Some(default) = property.default.clone() {
                    return default;
                }
            }
            value
        })
    }

    /// `MEM.SCAN` — the instances of a unit.
    ///
    /// `ambient` is the set already in scope, when there is one. A read plan lists what a reference
    /// *depends on* in dependency order, so `rel:purchase_line` then `unit:line` then `line.total` means
    /// the lines this purchase reaches — not every line in the shop. Narrowing here is what makes that
    /// sequence mean the business fact instead of a table dump.
    pub fn scan(
        &mut self,
        unit: SymbolId,
        ambient: Option<&[ObjId]>,
        at: &Loc,
    ) -> Result<Cell, Trap> {
        let held = self.state.members(unit);
        // The state's answer is recorded before the ambient narrowing, because the narrowing is reasoning about
        // the set rather than a different answer from the graph.
        self.record(Trace::members(unit, held.clone()));
        let mut objects = held;
        if let Some(ambient) = ambient {
            if ambient.iter().all(|obj| obj.unit == unit) {
                objects.retain(|obj| ambient.contains(obj));
            }
        }
        self.meter.charge_rows(objects.len(), at, "MEM.SCAN")?;
        Ok(Cell::Set(objects))
    }

    /// `MEM.MEMBERS` — the whole membership of a unit, narrowed by nothing.
    ///
    /// The difference from [`Frame::scan`] is only that there is no ambient set: a body's
    /// `find product as row` names the product table, and the set some earlier read of the plan happened to
    /// leave in scope is not the author's question. Recorded and metered under its own mnemonic, so a
    /// transcript says which of the two the state answered.
    pub fn members(&mut self, unit: SymbolId, at: &Loc) -> Result<Cell, Trap> {
        let objects = self.state.members(unit);
        self.record(Trace::members(unit, objects.clone()));
        self.meter.charge_rows(objects.len(), at, "MEM.MEMBERS")?;
        Ok(Cell::Set(objects))
    }

    /// `GR.FOLLOW` — the instances a relation reaches from here, or its whole far side when the frame
    /// stands on no instance.
    pub fn follow(&mut self, relation: SymbolId, at: &Loc) -> Result<Cell, Trap> {
        let from = self.focus.instance();
        let objects = self.state.reach(from, relation);
        self.record(Trace::reach(from, relation, objects.clone()));
        self.meter.charge_rows(objects.len(), at, "GR.FOLLOW")?;
        Ok(Cell::Set(objects))
    }

    /// `MEM.COLUMN` — one field across a set, and a declared output of the plan when there is one.
    pub fn column(&mut self, field: SymbolId, set: &[ObjId], at: &Loc) -> Result<Cell, Trap> {
        let property = self.runtime.property(field, at, "MEM.COLUMN")?;
        let item = property.type_.clone();
        let mut values = Vec::with_capacity(set.len());
        for &obj in set {
            values.push(self.read_row(obj, field, at, "MEM.COLUMN")?);
        }
        let element = item.inner().clone();
        for value in &values {
            if value.is_missing() {
                if item.is_optional() || property.derived.is_some() {
                    continue;
                }
                if property.default.is_some() {
                    continue;
                }
                return Err(Trap::new(
                    Kind::TypeMismatch,
                    at.clone(),
                    "MEM.COLUMN",
                    format!(
                        "'{}' is required and one row does not hold it",
                        self.runtime.ir.symbol_path(field)
                    ),
                ));
            }
        }
        let column = Cell::Column {
            field,
            item: element,
            values,
        };
        // Only the root activation's columns are a call's declared outputs. A derivation nested inside the
        // plan projects columns to compute *its own* value, and appending those to the caller's result would
        // put a dependency's internals on a receipt. A plan whose operation states a body answers its outputs
        // at the `return` instead — see [`Frame::returns_by_body`] — and an intermediate column of such a body
        // is a step of the work, not a fact the caller asked for.
        if self.depth == 0 && !self.returns_by_body() {
            self.report.columns.push((
                field,
                column.values().map(<[Value]>::to_vec).unwrap_or_default(),
            ));
        }
        Ok(column)
    }

    /// `MEM.FIND` — the one instance of a set that a rule names.
    ///
    /// Each row it consults is read through `read_row`, so a find lands on the transcript and in the
    /// read set like any other read: an answer chosen from live rows has to be retired when one of those rows
    /// changes, and a find that reached into the graph behind the trace would be a fact no commit can justify.
    ///
    /// `field` being `None` is the author stating no rule at all — `find row from products` — which the set
    /// answers only when it holds exactly one instance. With a rule, the comparison is the same
    /// [`kernel::binary`] an authored `==` compiles to, so a row holding `5`
    /// matches a key of `5.00` here exactly as it does in the author's own predicate.
    ///
    /// Finding nothing and finding several are refusals of the **state** and not of the artifact: the
    /// declaration said one row, the graph holds a different number, and a caller that changes the call can be
    /// answered. Handing back the first of several is the one failure mode a shop cannot survive — a write to
    /// the wrong product that looked like a success.
    pub fn find(
        &mut self,
        field: Option<SymbolId>,
        key: Option<&Value>,
        set: &[ObjId],
        at: &Loc,
    ) -> Result<Cell, Trap> {
        let Some(field) = field else {
            // No rule stated: the set names an instance only when it holds exactly one.
            return match set {
                [only] => Ok(Cell::Scalar(Value::Ref(*only))),
                many => Err(Trap::new(
                    Kind::StateRefused,
                    at.clone(),
                    "MEM.FIND",
                    format!(
                        "it states no rule and the set holds {} instances, so it cannot name one",
                        many.len()
                    ),
                )),
            };
        };
        let path = self.runtime.ir.symbol_path(field).to_string();
        let Some(key) = key else {
            // A rule names a field, and a word carrying the field without the value to compare against is a
            // word this encoder never writes.
            return Err(Trap::new(
                Kind::StaleImage,
                at.clone(),
                "MEM.FIND",
                format!("it searches '{path}' and was given no value to search for"),
            ));
        };
        if key.is_missing() {
            return Err(Trap::new(
                Kind::StateRefused,
                at.clone(),
                "MEM.FIND",
                format!("'{path}' is compared against nothing, so no row can be named"),
            ));
        }
        let mut found = Vec::new();
        for &obj in set {
            let value = self.read_row(obj, field, at, "MEM.FIND")?;
            if value.is_missing() {
                // A row that does not hold the field is not the row the rule names. Searching a set means
                // expecting rows that do not qualify, so absence fails the match rather than ending the call —
                // which is what makes an optional field searchable at all.
                continue;
            }
            if matches!(
                kernel::binary(BinOp::Eq, value, key.clone(), at)?,
                Value::Bool(true)
            ) {
                found.push(obj);
            }
        }
        // One answer, or a refusal naming how far off one it was. The two are different messages because they
        // call for different fixes: nothing matching means the call was wrong, several matching means the
        // rule was too weak to identify a row.
        match found.as_slice() {
            [only] => Ok(Cell::Scalar(Value::Ref(*only))),
            [] => Err(Trap::new(
                Kind::StateRefused,
                at.clone(),
                "MEM.FIND",
                format!(
                    "none of the {} instances searched holds '{path}' = {}",
                    set.len(),
                    key.render()
                ),
            )),
            many => Err(Trap::new(
                Kind::StateRefused,
                at.clone(),
                "MEM.FIND",
                format!(
                    "{} of the {} instances searched hold '{path}' = {}, so the rule does not name one",
                    many.len(),
                    set.len(),
                    key.render()
                ),
            )),
        }
    }
}
