use super::*;

impl Checker<'_> {
    pub(super) fn views(&mut self) {
        let count = self.ir.views.len();
        for index in 0..count {
            let name = self.ir.views[index].name.to_string();
            let location = Loc::field(["views", &name]);
            let unit_symbol = self.ir.views[index].unit;
            let Some(unit_index) = self.ir.units.iter().position(|u| u.id == unit_symbol) else {
                self.error(
                    code::VIEW_UNIT_UNKNOWN,
                    location.clone(),
                    format!(
                        "view '{name}' presents unknown unit '{}'",
                        self.ir.symbol_path(unit_symbol)
                    ),
                );
                continue;
            };
            let elements: Vec<crate::definition::ir::ElementIr> =
                self.ir.views[index].elements.clone();
            for (position, element) in elements.iter().enumerate() {
                let field = location
                    .push(Key::name("elements"))
                    .push(Key::Index(position));
                self.element(element, &name, Scope::Unit(unit_index), &field);
            }
        }
    }

    pub(super) fn element(
        &mut self,
        element: &crate::definition::ir::ElementIr,
        view: &str,
        scope: Scope,
        field: &Loc,
    ) {
        use crate::definition::ir::ElementKind;
        if let Some(operation) = element.operation {
            self.check_operation_ref(Some(operation), element.kind, field, view);
        } else if element.kind == ElementKind::Button {
            self.error(
                code::VIEW_BIND_UNRESOLVED,
                field.clone(),
                format!("the button in view '{view}' declares no operation to invoke"),
            );
        }
        let Some(bind) = element.bind.clone() else {
            match element.kind {
                ElementKind::Heading | ElementKind::Button => {}
                _ => self.warn(
                    code::VIEW_BIND_UNRESOLVED,
                    field.clone(),
                    format!(
                        "the '{}' element in view '{view}' binds nothing, so it shows no state",
                        element.kind.as_str()
                    ),
                ),
            }
            return;
        };
        // A binding is state the user is looking at, so it is a consumer in the graph: a write that
        // reaches what it reads has to repaint it.
        let at = field.clone();
        let inferred = self.observing(Reader::State(Observer::Element(element.id)), move |this| {
            this.infer(&bind, scope, at)
        });
        if self.is_failed(&inferred) {
            return;
        }
        match element.kind {
            ElementKind::Table => {
                if !inferred.set {
                    self.error(
                        code::VIEW_BIND_UNRESOLVED,
                        field.clone(),
                        format!(
                            "a table in view '{view}' must bind a collection; bind a unit or a \
                             relation instead of {}",
                            inferred.type_
                        ),
                    );
                }
            }
            ElementKind::Heading => self.warn(
                code::VIEW_DUPLICATE_FIELD,
                field.clone(),
                format!(
                    "the heading in view '{view}' binds a value but renders its label; drop the \
                     binding"
                ),
            ),
            _ => {
                if inferred.set {
                    self.error(
                        code::VIEW_BIND_UNRESOLVED,
                        field.clone(),
                        format!(
                            "a '{}' element in view '{view}' binds a collection; use a table, or \
                             aggregate it with count(), sum() or exists()",
                            element.kind.as_str()
                        ),
                    );
                }
            }
        }
        if element.writable {
            if !inferred.stored {
                self.error(
                    code::VIEW_BIND_NOT_WRITABLE,
                    field.clone(),
                    format!(
                        "view '{view}' marks a binding writable that is not a stored property of \
                         the unit; a derived or computed value would be silently discarded"
                    ),
                );
            }
            if element.kind == ElementKind::Status {
                self.warn(
                    code::VIEW_BIND_NOT_WRITABLE,
                    field.clone(),
                    "a status element is read-only by nature; remove 'writable'",
                );
            }
        }
    }

    pub(super) fn check_operation_ref(
        &mut self,
        operation: Option<SymbolId>,
        kind: crate::definition::ir::ElementKind,
        location: &Loc,
        view: &str,
    ) {
        let Some(id) = operation else {
            if kind == crate::definition::ir::ElementKind::Button {
                self.error(
                    code::VIEW_BIND_UNRESOLVED,
                    location.clone(),
                    format!("the button in view '{view}' invokes no operation"),
                );
            }
            return;
        };
        match self.ir.operation(id) {
            None => self.error(
                code::UNKNOWN_OPERATION,
                location.clone(),
                format!(
                    "view '{view}' invokes unknown operation '{}'",
                    self.ir.symbol_path(id)
                ),
            ),
            Some(op) if op.mode != Mode::Command => self.error(
                code::OPERATION_OUTPUT_QUERY,
                location.clone(),
                format!(
                    "view '{view}' invokes '{}', which is a query; an interaction must reach state \
                     through a command",
                    op.name
                ),
            ),
            Some(_) => {}
        }
    }
}
