use super::*;

impl Checker<'_> {
    // ------------------------------------------------------------- inference

    pub(super) fn infer(&mut self, expr: &Expr, scope: Scope, location: Loc) -> Ty {
        match &expr.kind {
            ExprKind::Lit(value) => Ty::value(self.literal_type(value, &location)),
            ExprKind::Path(path) => self
                .resolve(path, scope, &location)
                .unwrap_or_else(Ty::failed),
            ExprKind::Not(inner) => {
                let inner = (**inner).clone();
                let inferred = self.infer(&inner, scope, location.clone());
                if !self.is_failed(&inferred) {
                    self.expect_bool(&inferred, self.at(&location, inner.span.start));
                }
                Ty::value(Type::Bool)
            }
            ExprKind::Neg(inner) => {
                let inner = (**inner).clone();
                let inferred = self.infer(&inner, scope, location.clone());
                if self.is_failed(&inferred) {
                    return Ty::failed();
                }
                if inferred.set {
                    self.error(
                        code::TYPE_INCOMPATIBLE_OPERAND,
                        self.at(&location, inner.span.start),
                        "cannot negate a collection",
                    );
                    return Ty::failed();
                }
                if !inferred.type_.is_numeric() {
                    self.error(
                        code::TYPE_INCOMPATIBLE_OPERAND,
                        self.at(&location, inner.span.start),
                        format!("cannot negate {}", inferred.type_),
                    );
                    return Ty::failed();
                }
                inferred
            }
            ExprKind::Bin { op, lhs, rhs } => {
                let (op, lhs, rhs) = (*op, (**lhs).clone(), (**rhs).clone());
                self.binary(op, &lhs, &rhs, scope, location)
            }
            ExprKind::Call { func, name, args } => {
                let (func, name, args) = (*func, name.to_string(), args.clone());
                self.call(func, &name, &args, scope, location)
            }
            ExprKind::Index { base, index } => {
                let base = (**base).clone();
                let index = (**index).clone();
                let base_type = self.infer(&base, scope, location.clone());
                let index_type = self.infer(&index, scope, self.at(&location, index.span.start));
                if !matches!(index_type.type_, Type::Int | Type::Error) {
                    self.error(
                        code::TYPE_MISMATCH,
                        self.at(&location, index.span.start),
                        format!("an index must be an int, not {}", index_type.type_),
                    );
                }
                let item = match base_type.type_.inner() {
                    Type::List(item) => Some((**item).clone()),
                    Type::Text { .. } => Some(Type::Text { max: Some(1) }),
                    Type::Bytes { .. } => Some(Type::Int),
                    Type::Error => Some(Type::Error),
                    other => {
                        self.error(
                            code::TYPE_INCOMPATIBLE_OPERAND,
                            self.at(&location, base.span.start),
                            format!("cannot index into {other}"),
                        );
                        None
                    }
                };
                Ty::value(item.unwrap_or(Type::Error))
            }
        }
    }

    pub(super) fn literal_type(&mut self, value: &Value, location: &Loc) -> Type {
        match value {
            Value::Bool(_) => Type::Bool,
            Value::Int(_) => Type::Int,
            Value::Decimal(decimal) => Type::Decimal(decimal.scale()),
            Value::Text(text) => Type::Text {
                max: Some(text.len() as u32),
            },
            Value::Bytes(bytes) => Type::Bytes {
                max: Some(bytes.len() as u32),
            },
            Value::Date(_) => Type::Date,
            Value::Timestamp(_) => Type::Timestamp,
            Value::Enum(variant) => Type::Text {
                max: Some(variant.len() as u32),
            },
            Value::Ref(_) => {
                self.error(
                    code::SURFACE_BAD_VALUE,
                    location.clone(),
                    "an instance reference cannot appear in a definition; instance identity belongs \
                     to state, and a definition naming one cannot be rebuilt after a recovery",
                );
                Type::Error
            }
            Value::List(items) => {
                let mut distinct: Vec<Type> = Vec::new();
                for item in items {
                    let type_ = self.literal_type(item, location);
                    if !distinct.contains(&type_) {
                        distinct.push(type_);
                    }
                }
                if distinct.len() > 1 {
                    self.error(
                        code::TYPE_MISMATCH,
                        location.clone(),
                        format!(
                            "a list literal must hold one type, found {}",
                            distinct
                                .iter()
                                .map(Type::label)
                                .collect::<Vec<_>>()
                                .join(", ")
                        ),
                    );
                    return Type::Error;
                }
                Type::List(Box::new(distinct.into_iter().next().unwrap_or(Type::Error)))
            }
            Value::Missing => Type::Optional(Box::new(Type::Error)),
        }
    }

    pub(super) fn expect_bool(&mut self, inferred: &Ty, location: Loc) {
        if matches!(inferred.type_, Type::Error) {
            return;
        }
        if inferred.set || inferred.type_ != Type::Bool {
            self.error(
                code::TYPE_NOT_BOOLEAN,
                location,
                format!(
                    "expected a bool, found {}",
                    if inferred.set {
                        format!("a collection of {}", inferred.type_)
                    } else {
                        inferred.type_.label()
                    }
                ),
            );
        }
    }

    pub(super) fn binary(
        &mut self,
        op: BinOp,
        lhs: &Expr,
        rhs: &Expr,
        scope: Scope,
        location: Loc,
    ) -> Ty {
        if matches!(op, BinOp::And | BinOp::Or) {
            let left = self.infer(lhs, scope, self.at(&location, lhs.span.start));
            let right = self.infer(rhs, scope, self.at(&location, rhs.span.start));
            self.expect_bool(&left, self.at(&location, lhs.span.start));
            self.expect_bool(&right, self.at(&location, rhs.span.start));
            return Ty::value(Type::Bool);
        }
        if op == BinOp::Div {
            // Evaluate both sides anyway, so their own faults are still reported.
            self.infer(lhs, scope, self.at(&location, lhs.span.start));
            self.infer(rhs, scope, self.at(&location, rhs.span.start));
            self.error(
                code::DIVISION_ROUNDING_REQUIRED,
                self.at(&location, lhs.span.end),
                "'/' has no defined rounding; write div(a, b, scale), div_down(...) or div_even(...)",
            );
            return Ty::failed();
        }
        let left = self.infer(lhs, scope, self.at(&location, lhs.span.start));
        let right = self.infer(rhs, scope, self.at(&location, rhs.span.start));
        if self.is_failed(&left) || self.is_failed(&right) {
            // The root cause is already reported; propagate without a second message.
            return Ty::value(if op.is_comparison() {
                Type::Bool
            } else {
                Type::Error
            });
        }
        for (side, expr) in [(&left, lhs), (&right, rhs)] {
            let at = self.at(&location, expr.span.start);
            if side.set {
                self.error(
                    code::TYPE_INCOMPATIBLE_OPERAND,
                    at,
                    format!(
                        "'{}' cannot use a collection; aggregate it with count(), sum(), exists() \
                         or len()",
                        op.as_str()
                    ),
                );
                return Ty::failed();
            }
            if side.type_.is_optional() {
                self.error(
                    code::TYPE_MISMATCH,
                    at,
                    format!(
                        "{} is optional; write coalesce(value, default) or is_set(value) to say \
                         what absence means",
                        side.type_
                    ),
                );
                return Ty::failed();
            }
        }
        match op {
            BinOp::Eq | BinOp::Ne => {
                if !comparable(&left.type_, &right.type_) {
                    self.error(
                        code::TYPE_INCOMPATIBLE_OPERAND,
                        location.clone(),
                        format!(
                            "'{}' cannot compare {} with {}",
                            op.as_str(),
                            left.type_,
                            right.type_
                        ),
                    );
                }
                self.enum_literal_operand(lhs, &right, &location);
                self.enum_literal_operand(rhs, &left, &location);
                Ty::value(Type::Bool)
            }
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                if !comparable(&left.type_, &right.type_)
                    || !left.type_.is_orderable()
                    || !right.type_.is_orderable()
                {
                    self.error(
                        code::TYPE_INCOMPATIBLE_OPERAND,
                        location,
                        format!(
                            "'{}' needs ordered operands of one type, got {} and {}",
                            op.as_str(),
                            left.type_,
                            right.type_
                        ),
                    );
                }
                Ty::value(Type::Bool)
            }
            BinOp::Add => {
                let both_text = matches!(left.type_, Type::Text { .. })
                    && matches!(right.type_, Type::Text { .. });
                if both_text {
                    // Concatenation cannot know its result length, so a bounded operand is
                    // refused rather than silently overrunning its declared bound.
                    self.error(
                        code::SCALE_EXCEEDED,
                        location,
                        "concatenating bounded text has no declared result length; declare the \
                         length on the derived property instead of here",
                    );
                    return Ty::failed();
                }
                Ty::value(self.numeric(op, &left.type_, &right.type_, &location))
            }
            BinOp::Sub => Ty::value(self.numeric(op, &left.type_, &right.type_, &location)),
            BinOp::Mul => {
                if let (Type::Decimal(a), Type::Decimal(b)) = (&left.type_, &right.type_) {
                    let scale = *a + *b;
                    if scale > MAX_DECIMAL_SCALE {
                        self.error(
                            code::SCALE_EXCEEDED,
                            location,
                            format!(
                                "decimal({a}) * decimal({b}) needs scale {scale}, above the \
                                 runtime limit {MAX_DECIMAL_SCALE}"
                            ),
                        );
                        return Ty::failed();
                    }
                    return Ty::value(Type::Decimal(scale));
                }
                Ty::value(self.numeric(op, &left.type_, &right.type_, &location))
            }
            BinOp::Mod => {
                if !(matches!(left.type_, Type::Int) && matches!(right.type_, Type::Int)) {
                    self.error(
                        code::TYPE_INCOMPATIBLE_OPERAND,
                        location,
                        format!(
                            "'%' is defined for int operands only, got {} and {}",
                            left.type_, right.type_
                        ),
                    );
                    return Ty::failed();
                }
                Ty::value(Type::Int)
            }
            BinOp::Div | BinOp::And | BinOp::Or => {
                unreachable!("handled above")
            }
        }
    }

    /// An enum compared against a text literal is only correct if the literal is a variant.
    pub(super) fn enum_literal_operand(&mut self, candidate: &Expr, other: &Ty, location: &Loc) {
        let Type::Enum { variants } = &other.type_ else {
            return;
        };
        let ExprKind::Lit(Value::Text(want)) = &candidate.kind else {
            return;
        };
        if !variants.iter().any(|variant| variant == want) {
            self.error(
                code::UNKNOWN_ENUM_VARIANT,
                self.at(location, candidate.span.start),
                format!(
                    "'{want}' is not a declared variant; the type allows {}",
                    variants.iter().map(|v| &**v).collect::<Vec<_>>().join(", ")
                ),
            );
        }
    }

    pub(super) fn numeric(&mut self, op: BinOp, left: &Type, right: &Type, location: &Loc) -> Type {
        if !(left.is_numeric() && right.is_numeric()) {
            self.error(
                code::TYPE_INCOMPATIBLE_OPERAND,
                location.clone(),
                format!("'{}' needs numbers, got {left} and {right}", op.as_str()),
            );
            return Type::Error;
        }
        match (left, right) {
            (Type::Int, Type::Int) => Type::Int,
            (Type::Int, Type::Decimal(scale)) | (Type::Decimal(scale), Type::Int) => {
                Type::Decimal(*scale)
            }
            // Addition and subtraction are exact at the wider scale, so no rounding is needed
            // and the result type is decidable statically.
            (Type::Decimal(a), Type::Decimal(b)) => Type::Decimal((*a).max(*b)),
            _ => Type::Error,
        }
    }

    pub(super) fn call(
        &mut self,
        func: Func,
        name: &str,
        args: &[Expr],
        scope: Scope,
        location: Loc,
    ) -> Ty {
        let mut inferred = Vec::with_capacity(args.len());
        for arg in args {
            let arg = arg.clone();
            let at = self.at(&location, arg.span.start);
            inferred.push(self.infer(&arg, scope, at));
        }
        // An argument that failed has already been reported at its own location. Saying
        // "'sum' expects a numeric collection" on top of "'ghost' is not a property in scope"
        // restates the consequence instead of the cause, which is the rule `binary` follows.
        if inferred.iter().any(|ty| self.is_failed(ty)) {
            return Ty::failed();
        }
        let element = |type_: &Type| -> Option<Type> {
            match type_.inner() {
                Type::List(item) => Some((**item).clone()),
                _ => None,
            }
        };
        let fail = |this: &mut Self, expected: &str| {
            this.error(
                code::TYPE_INCOMPATIBLE_OPERAND,
                location.clone(),
                format!("'{name}' expects {expected}"),
            );
            Ty::failed()
        };
        let first = inferred.first();
        match func {
            Func::Count | Func::Exists => {
                let Some(type_) = first else {
                    return Ty::failed();
                };
                if !type_.set && element(&type_.type_).is_none() {
                    return fail(self, "a collection, as in count(purchases)");
                }
                Ty::value(match func {
                    Func::Count => Type::Int,
                    _ => Type::Bool,
                })
            }
            Func::Sum => {
                let Some(type_) = first else {
                    return Ty::failed();
                };
                let item = if type_.set {
                    type_.type_.clone()
                } else {
                    match element(&type_.type_) {
                        Some(item) => item,
                        None => return fail(self, "a numeric collection"),
                    }
                };
                if !item.is_numeric() {
                    return fail(self, "a numeric collection");
                }
                // A sum over an empty collection is zero at the element scale, which is why the
                // result type is the element type rather than an unknown.
                Ty::value(item)
            }
            Func::Len => {
                let Some(type_) = first else {
                    return Ty::failed();
                };
                let ok = type_.set
                    || matches!(
                        type_.type_.inner(),
                        Type::List(_) | Type::Text { .. } | Type::Bytes { .. } | Type::Error
                    );
                if !ok {
                    return fail(self, "text, bytes or a collection");
                }
                Ty::value(Type::Int)
            }
            Func::Abs => {
                let Some(type_) = first else {
                    return Ty::failed();
                };
                if !type_.type_.is_numeric() {
                    return fail(self, "a number");
                }
                type_.clone()
            }
            Func::Round => {
                let Some(type_) = first else {
                    return Ty::failed();
                };
                if !type_.type_.is_numeric() {
                    return fail(self, "a number");
                }
                Ty::value(Type::Int)
            }
            Func::Min | Func::Max => {
                if inferred.len() < 2 {
                    return Ty::failed();
                }
                if !comparable(&inferred[0].type_, &inferred[1].type_) {
                    return fail(self, "two values of one type");
                }
                Ty::value(wider(&inferred[0].type_, &inferred[1].type_))
            }
            Func::Coalesce => {
                if inferred.is_empty() {
                    return Ty::failed();
                }
                let mut result: Option<Type> = None;
                for arg in &inferred {
                    let inner = arg.type_.inner().clone();
                    match &result {
                        None => result = Some(inner),
                        Some(existing) => {
                            if !compatible(&inner, existing) && !compatible(existing, &inner) {
                                return fail(self, "arguments of one type");
                            }
                        }
                    }
                }
                let mut result = result.unwrap_or(Type::Error);
                // If every argument is optional the fallback is still optional, and the caller
                // must resolve it: coalesce never invents a value.
                if inferred.iter().all(|arg| arg.type_.is_optional()) {
                    result = result.optional();
                }
                Ty::value(result)
            }
            Func::IsSet => Ty::value(Type::Bool),
            Func::Upper | Func::Lower => {
                let Some(type_) = first else {
                    return Ty::failed();
                };
                if !matches!(type_.type_.inner(), Type::Text { .. } | Type::Error) {
                    return fail(self, "text");
                }
                Ty::value(Type::Text { max: None })
            }
            Func::StartsWith => {
                if inferred.len() < 2 {
                    return Ty::failed();
                }
                for side in &inferred[..2] {
                    if !matches!(side.type_.inner(), Type::Text { .. } | Type::Error) {
                        return fail(self, "two texts");
                    }
                }
                Ty::value(Type::Bool)
            }
            Func::Contains => {
                if inferred.len() < 2 {
                    return Ty::failed();
                }
                let haystack = &inferred[0];
                let needle = &inferred[1];
                let item = if haystack.set {
                    haystack.type_.clone()
                } else {
                    match element(&haystack.type_) {
                        Some(item) => item,
                        None => return fail(self, "a collection or text"),
                    }
                };
                if !comparable(&item, &needle.type_) {
                    return fail(self, &format!("a value of the collection's type ({item})"));
                }
                Ty::value(Type::Bool)
            }
            Func::Div | Func::DivDown | Func::DivEven => {
                if inferred.len() < 3 {
                    return Ty::failed();
                }
                for side in &inferred[..2] {
                    if !side.type_.is_numeric() {
                        return fail(self, "two numbers and a scale");
                    }
                }
                let scale = match &args[2].kind {
                    ExprKind::Lit(Value::Int(value)) => match u8::try_from(*value) {
                        Ok(scale) if scale <= MAX_DECIMAL_SCALE => scale,
                        _ => {
                            self.error(
                                code::SCALE_EXCEEDED,
                                self.at(&location, args[2].span.start),
                                format!("scale {value} is outside 0..{MAX_DECIMAL_SCALE}"),
                            );
                            return Ty::failed();
                        }
                    },
                    _ => {
                        self.error(
                            code::TYPE_MISMATCH,
                            self.at(&location, args[2].span.start),
                            format!("the scale argument of '{name}' must be an integer literal"),
                        );
                        return Ty::failed();
                    }
                };
                Ty::value(Type::Decimal(scale))
            }
        }
    }
}
