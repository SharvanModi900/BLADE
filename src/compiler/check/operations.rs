use super::*;

impl Checker<'_> {
    pub(super) fn capabilities(&mut self) {
        let count = self.ir.capabilities.len();
        for index in 0..count {
            let name = self.ir.capabilities[index].name.to_string();
            let location = Loc::field(["capabilities", &name]);
            let granted: Vec<SymbolId> = self.ir.capabilities[index].operations.clone();
            let mut known = 0;
            for operation in &granted {
                if self.ir.operation(*operation).is_some() {
                    known += 1;
                } else {
                    self.error(
                        code::UNKNOWN_OPERATION,
                        location.clone(),
                        format!(
                            "capability '{name}' grants '{}', which is not an operation",
                            self.ir.symbol_path(*operation)
                        ),
                    );
                }
            }
            if known == 0 && !granted.is_empty() {
                return;
            }
            if granted.is_empty() {
                self.warn(
                    code::OPERATION_UNPROTECTED,
                    location,
                    format!("capability '{name}' grants no operation, so it authorises nothing"),
                );
            }
        }
    }

    pub(super) fn operations(&mut self) {
        let count = self.ir.operations.len();
        for index in 0..count {
            let name = self.ir.operations[index].name.to_string();
            let location = Loc::field(["operations", &name]);
            let operation = &self.ir.operations[index];
            let mut inputs = HashSet::new();
            for field in &operation.inputs {
                let label = field.name.to_string();
                if !inputs.insert(label.clone()) {
                    self.error(
                        code::OPERATION_DUPLICATE_FIELD,
                        location.clone(),
                        format!("operation '{name}' declares input '{label}' more than once"),
                    );
                }
                self.ground_references(&field.type_, &name, &label, &location);
                if matches!(field.type_, Type::Error) {
                    self.error(
                        code::TYPE_MISMATCH,
                        location.clone(),
                        format!("input '{label}' of operation '{name}' has an unresolved type"),
                    );
                }
                if matches!(field.type_, Type::List(_)) && !field.type_.is_optional() {
                    // Legal, but worth saying out loud: a list argument has no ordering
                    // guarantee at the boundary until the execution engine defines one.
                }
                // An argument's declared range is enforced at `SEM.MATCH`, so a range that cannot hold a
                // value of its own type — or a `min` above its `max` — is refused here rather than becoming
                // an argument no caller can supply.
                self.bounds(
                    &field.type_,
                    &field.min,
                    &field.max,
                    &location.push(Key::name(&label)),
                );
            }
            let mut outputs = HashSet::new();
            for field in &operation.outputs {
                let label = field.name.to_string();
                if !outputs.insert(label.clone()) {
                    self.error(
                        code::OPERATION_DUPLICATE_FIELD,
                        location.clone(),
                        format!("operation '{name}' declares output '{label}' more than once"),
                    );
                }
                self.ground_references(&field.type_, &name, &label, &location);
            }
            let operation = &self.ir.operations[index];
            if operation.mode == Mode::Query && !operation.writes.is_empty() {
                self.error(
                    code::OPERATION_OUTPUT_QUERY,
                    location.clone(),
                    format!("query '{name}' declares writes, so it is not read-only"),
                );
            }
            if operation.mode == Mode::Command && operation.writes.is_empty() {
                self.warn(
                    code::OPERATION_OUTPUT_QUERY,
                    location.clone(),
                    format!(
                        "command '{name}' declares no writes; as a query it would skip the \
                         transaction engine entirely"
                    ),
                );
            }
            let effects: Vec<Effect> = operation
                .reads
                .iter()
                .chain(operation.writes.iter())
                .copied()
                .collect();
            for effect in &effects {
                self.effect_exists(*effect, &location, &name);
            }
            let requires = operation.requires;
            let mode = operation.mode;
            match requires {
                None if mode == Mode::Command => self.warn(
                    code::OPERATION_UNPROTECTED,
                    location.clone(),
                    format!(
                        "operation '{name}' declares no capability, so any caller may change state"
                    ),
                ),
                None => self.warn(
                    code::OPERATION_UNPROTECTED,
                    location.clone(),
                    format!("query '{name}' declares no capability and exposes every reader to it"),
                ),
                Some(capability) => {
                    if self.ir.capability(capability).is_none() {
                        self.error(
                            code::UNKNOWN_CAPABILITY,
                            location.clone(),
                            format!(
                                "operation '{name}' requires unknown capability '{}'",
                                self.ir.symbol_path(capability)
                            ),
                        );
                    }
                }
            }
            if let Some(precondition) = self.ir.operations[index].precondition.clone() {
                let field = location.push(Key::name("precondition"));
                // Recorded as a [guard](Reader::Guard), not as an observer: a precondition is
                // re-evaluated inside the transaction that calls it, so it can never be stale and has
                // nothing to be invalidated for. Its reads are still captured, because the execution
                // image has to emit them as instructions and must not resolve the names again.
                let guard = Reader::Guard(operation.id);
                let probe = precondition.clone();
                let spot = field.clone();
                let inferred = self.observing(guard, move |this| {
                    this.infer(&probe, Scope::Operation(index), spot)
                });
                if !self.is_failed(&inferred) && (inferred.set || inferred.type_ != Type::Bool) {
                    self.error(
                        code::TYPE_NOT_BOOLEAN,
                        field.clone(),
                        format!(
                            "the precondition of '{name}' evaluates to {}, not a bool",
                            inferred.type_
                        ),
                    );
                }
                // Footprint soundness: a guard that reads something undeclared would be
                // evaluated against stale state, because invalidation only covers the
                // declared footprint.
                for path in precondition.reads_all() {
                    if !self.path_is_declared(&path, index) {
                        self.error(
                            code::OPERATION_EFFECT_UNKNOWN,
                            field.clone(),
                            format!(
                                "the precondition of '{name}' reads '{path}', which is not in the \
                                 operation's declared reads"
                            ),
                        );
                    }
                }
            }
        }
    }

    pub(super) fn effect_exists(&mut self, effect: Effect, location: &Loc, operation: &str) {
        let (id, known, kind) = match effect {
            Effect::Unit(id) => (id, self.ir.unit(id).is_some(), "unit"),
            Effect::Relation(id) => (id, self.ir.relation(id).is_some(), "relation"),
        };
        if !known {
            self.error(
                code::OPERATION_EFFECT_UNKNOWN,
                location.clone(),
                format!(
                    "operation '{operation}' declares the {kind} '{}', which does not exist",
                    self.ir.symbol_path(id)
                ),
            );
        }
    }

    /// Is a referenced path inside the operation's declared footprint?
    pub(super) fn path_is_declared(&self, path: &str, operation: usize) -> bool {
        let root = path.split('.').next().unwrap_or("");
        if root == "_input" || root == "this" {
            return true;
        }
        let operation: &OperationIr = &self.ir.operations[operation];
        // An argument is not state. A guard may always read what the caller supplied, because the
        // footprint governs what the operation may touch in the live graph, not what it was handed.
        if operation
            .inputs
            .iter()
            .chain(operation.outputs.iter())
            .any(|field| &*field.name == root)
        {
            return true;
        }
        operation
            .reads
            .iter()
            .chain(operation.writes.iter())
            .any(|effect| self.effect_name(*effect).as_deref() == Some(root))
    }

    pub(super) fn effect_name(&self, effect: Effect) -> Option<String> {
        match effect {
            Effect::Unit(id) => self.ir.unit(id).map(|u| u.name.to_string()),
            Effect::Relation(id) => self.ir.relation(id).map(|r| r.name.to_string()),
        }
    }
}
