use super::*;

impl Checker<'_> {
    // ------------------------------------------------------------- declarations

    pub(super) fn units(&mut self) {
        let count = self.ir.units.len();
        for index in 0..count {
            let name = self.ir.units[index].name.to_string();
            let location = Loc::field(["units", &name]);
            let unit = &self.ir.units[index];
            if let Some(title) = unit.title {
                let known = unit.properties.iter().any(|property| property.id == title);
                if !known {
                    let label = unit
                        .title
                        .and_then(|id| self.ir.symbols.path(id))
                        .unwrap_or("?")
                        .to_string();
                    self.error(
                        code::UNKNOWN_PROPERTY,
                        location.push(Key::name("title")),
                        format!(
                            "unit '{name}' is labelled by '{label}', which it does not declare"
                        ),
                    );
                }
            }
            let positions = self.ir.units[index].properties.len();
            for position in 0..positions {
                let property = &self.ir.units[index].properties[position];
                let field = location
                    .push(Key::name("properties"))
                    .push(Key::name(&*property.name));
                let property = property.clone();
                self.property(&property, &name, Scope::Unit(index), &field);
            }
        }
    }

    pub(super) fn property(
        &mut self,
        property: &PropertyIr,
        owner: &str,
        scope: Scope,
        field: &Loc,
    ) {
        if matches!(property.type_, Type::Error) {
            // The type was already rejected while lowering; repeating it would bury the cause.
            return;
        }
        let name = property.name.to_string();
        self.ground_references(&property.type_, owner, &name, field);
        // Uniqueness is only enforced for unit properties, so the two other unique refusals would be
        // reporting on a rule the runtime does not have. A relationship attribute is a cell on an edge, and
        // an edge has no identity of its own: unlinking releases the value as a side effect, so the rule
        // would have to be re-proved on every link rewrite for a promise no declaration can keep.
        let attribute = property.unique && matches!(scope, Scope::Relation { .. });
        if attribute {
            self.error(
                code::PROPERTY_UNIQUE_UNSUPPORTED,
                field.clone(),
                format!(
                    "'{owner}.{name}' is a relationship attribute declared unique; uniqueness is enforced \
                     for unit properties, and an edge has no identity whose erasure would release the value"
                ),
            );
        }
        if !attribute && property.unique && !property.type_.is_uniquifiable() {
            self.error(
                code::PROPERTY_UNIQUE_UNSUPPORTED,
                field.clone(),
                format!(
                    "'{owner}.{name}' is declared unique, but no index is defined over {}",
                    property.type_.label()
                ),
            );
        }
        if !attribute && property.unique && property.is_derived() {
            self.error(
                code::PROPERTY_UNIQUE_UNSUPPORTED,
                field.clone(),
                format!(
                    "'{owner}.{name}' is unique and derived, so every unrelated write would have \
                     to re-prove uniqueness across the whole unit"
                ),
            );
        }
        if property.is_derived() && property.default.is_some() {
            self.warn(
                code::PROPERTY_DERIVED_DEFAULT,
                field.clone(),
                format!(
                    "'{owner}.{name}' declares a default and a derivation; the default can never \
                     be observed"
                ),
            );
        }
        if let Some(default) = &property.default {
            if !property.type_.assigns(default) {
                self.error(
                    code::TYPE_MISMATCH,
                    field.push(Key::name("default")),
                    format!("{default} does not fit {}", property.type_.label()),
                );
            }
        }
        self.bounds(&property.type_, &property.min, &property.max, field);
        self.enum_variants(property, field);
        if let Some(derived) = &property.derived {
            let derived = derived.clone();
            let at = field.push(Key::name("derived"));
            // A derivation is the one declaration the runtime recomputes, so what it reads has to be
            // recorded while it is being resolved rather than guessed at afterwards.
            let inferred = self
                .observing(Reader::State(Observer::Derived(property.id)), move |this| {
                    this.infer(&derived, scope, at)
                });
            if !self.is_failed(&inferred) {
                if inferred.set {
                    self.error(
                        code::TYPE_MISMATCH,
                        field.push(Key::name("derived")),
                        format!("the derivation of '{name}' evaluates to a collection"),
                    );
                } else if !compatible(&inferred.type_, property.type_.inner()) {
                    self.error(
                        code::TYPE_MISMATCH,
                        field.push(Key::name("derived")),
                        format!(
                            "'{owner}.{name}' is declared {} but its derivation yields {}",
                            property.type_.label(),
                            inferred.type_
                        ),
                    );
                }
                if property.required && property.type_.is_optional() {
                    self.warn(
                        code::TYPE_MISMATCH,
                        field.clone(),
                        format!(
                            "'{owner}.{name}' is required but optional, so a derivation may \
                             legitimately produce no value"
                        ),
                    );
                }
            }
        }
    }

    /// Every unit reference inside a declared type must name a unit the application has.
    ///
    /// Lowering interns a reference before the document is complete, so a dangling `unit:` type is
    /// only decidable once every declaration exists. Left unchecked it survives into the IR and the
    /// memory engine is handed a key with no table behind it — the failure appears far from its cause.
    pub(super) fn ground_references(&mut self, type_: &Type, owner: &str, name: &str, field: &Loc) {
        match type_ {
            Type::Unit(id) => {
                if self.ir.unit(*id).is_none() {
                    self.error(
                        code::UNKNOWN_UNIT,
                        field.clone(),
                        format!(
                            "'{owner}.{name}' refers to unit '{}', which the application does not declare",
                            self.ir.symbol_path(*id)
                        ),
                    );
                }
            }
            Type::List(inner) | Type::Optional(inner) => {
                self.ground_references(inner, owner, name, field);
            }
            _ => {}
        }
    }

    pub(super) fn is_failed(&self, inferred: &Ty) -> bool {
        matches!(inferred.type_, Type::Error)
    }

    /// A declared range is only meaningful where the value domain orders it, and only enforceable where a
    /// runtime reads the value against it. Both a stored property and an operation argument carry bounds, so
    /// the rule is stated once here and applied to each.
    pub(super) fn bounds(
        &mut self,
        type_: &Type,
        min: &Option<Value>,
        max: &Option<Value>,
        field: &Loc,
    ) {
        if min.is_none() && max.is_none() {
            return;
        }
        let numeric_or_instant = matches!(
            type_.inner(),
            Type::Int | Type::Decimal(_) | Type::Date | Type::Timestamp
        );
        if !numeric_or_instant {
            self.error(
                code::RANGE_INVALID,
                field.clone(),
                format!(
                    "'{}' cannot carry min/max; bounds are defined for numbers and instants, and \
                     for text the length limit belongs to the type",
                    type_.label()
                ),
            );
            return;
        }
        for (bound, which) in [(min, "min"), (max, "max")] {
            if let Some(value) = bound
                && !type_.assigns(value)
            {
                self.error(
                    code::TYPE_MISMATCH,
                    field.push(Key::name(which)),
                    format!("{value} is not a valid {}", type_.label()),
                );
            }
        }
        if let (Some(min), Some(max)) = (min, max) {
            match Value::compare(min, max) {
                Some(std::cmp::Ordering::Greater) => {
                    self.error(
                        code::RANGE_INVALID,
                        field.clone(),
                        format!("min {min} is greater than max {max}"),
                    );
                }
                None => {
                    self.error(
                        code::TYPE_MISMATCH,
                        field.clone(),
                        "min and max are not comparable values",
                    );
                }
                Some(_) => {}
            }
        }
    }

    pub(super) fn enum_variants(&mut self, property: &PropertyIr, field: &Loc) {
        let Type::Enum { variants } = property.type_.inner() else {
            return;
        };
        let mut seen = HashSet::new();
        for variant in variants.iter() {
            if !seen.insert(variant.to_string()) {
                self.error(
                    code::ENUM_DUPLICATE,
                    field.clone(),
                    format!("enum variant '{variant}' is declared twice"),
                );
            }
            if variant.is_empty() || variant.contains('.') {
                self.error(
                    code::IDENTITY_INVALID_NAME,
                    field.clone(),
                    format!("enum variant '{variant}' is not a usable name"),
                );
            }
        }
    }
}
