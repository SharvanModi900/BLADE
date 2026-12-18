//! The type lattice — what a declaration may say about a value.
//!
//! `Type` is a *closed* enum, not an open registry: no user-defined struct type, no `Any`, no host
//! object handles. UAR claims one representation for definition, execution and state, and that claim
//! only holds if the compiler can decide, without consulting anything outside the definition, whether
//! an operation may touch a property. New type constructors are therefore added here, by the same
//! change that teaches the ISA, the memory engine and the renderer about them. That is deliberately
//! expensive: a type only the definition layer understands is a bug waiting to be persisted.
//!
//! Assignment is decided here rather than in the checker, because "does this value fit this
//! declaration" must have one answer for the compiler, the interpreter and the recovery path alike.

use std::fmt;

use crate::identity::SymbolId;
use crate::value::data::Value;

/// Declared type of a property, relation attribute, operation field or expression.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum Type {
    Bool,
    /// Signed 64-bit integer. The only integer type on purpose: two integer widths invite
    /// silent truncation inside expressions, which is where the memory engine is weakest.
    Int,
    /// Exact decimal at a declared scale. Scale is part of the type, because `money` and
    /// `weight` differ by scale and must not be interchangeable.
    Decimal(u8),
    Text {
        /// `None` means bounded by the runtime's global text limit, not unbounded.
        max: Option<u32>,
    },
    Bytes {
        max: Option<u32>,
    },
    /// Calendar date, no time and no zone.
    Date,
    /// Instant, microseconds since the Unix epoch, always UTC.
    Timestamp,
    Enum {
        variants: Box<[Box<str>]>,
    },
    /// Reference to the *definition* of a unit; the stored value is an instance identity.
    Unit(SymbolId),
    List(Box<Type>),
    /// Only legal for a property or an operation field, never nested inside `List`.
    Optional(Box<Type>),
    /// Produced only by a rejected expression so that checking can continue and report the
    /// root cause instead of cascading "unknown type" errors. Never persisted.
    Error,
}

impl Type {
    pub fn decimal(scale: u8) -> Self {
        Type::Decimal(scale)
    }

    pub fn text(max: Option<u32>) -> Self {
        Type::Text { max }
    }

    pub fn optional(self) -> Self {
        match self {
            Type::Optional(inner) => Type::Optional(inner),
            other => Type::Optional(Box::new(other)),
        }
    }

    pub fn is_optional(&self) -> bool {
        matches!(self, Type::Optional(_))
    }

    /// The type with `Optional` stripped, for evaluating a value that may be absent.
    pub fn inner(&self) -> &Type {
        match self {
            Type::Optional(inner) => inner,
            other => other,
        }
    }

    pub fn is_numeric(&self) -> bool {
        matches!(self.inner(), Type::Int | Type::Decimal(_))
    }

    pub fn is_orderable(&self) -> bool {
        matches!(
            self.inner(),
            Type::Int
                | Type::Decimal(_)
                | Type::Text { .. }
                | Type::Date
                | Type::Timestamp
                | Type::Enum { .. }
        )
    }

    /// Types whose values may back a uniqueness constraint. Lists, units and byte blobs are
    /// excluded: an index over them needs a hashing and normalisation policy that the
    /// runtime has not defined yet, and silently indexing them would make uniqueness mean
    /// something different per type.
    pub fn is_uniquifiable(&self) -> bool {
        matches!(
            self.inner(),
            Type::Int
                | Type::Decimal(_)
                | Type::Text { .. }
                | Type::Date
                | Type::Timestamp
                | Type::Enum { .. }
        )
    }

    /// True when a value of `self` may be stored where `target` is declared.
    pub fn assigns(&self, value: &Value) -> bool {
        match (self.inner(), value) {
            (_, Value::Missing) => false,
            (Type::Bool, Value::Bool(_)) => true,
            (Type::Int, Value::Int(_)) => true,
            (Type::Decimal(scale), Value::Decimal(d)) => d.scale() <= *scale,
            (Type::Text { max }, Value::Text(s)) => max.is_none_or(|limit| s.len() as u32 <= limit),
            (Type::Bytes { max }, Value::Bytes(b)) => {
                max.is_none_or(|limit| b.len() as u32 <= limit)
            }
            (Type::Date, Value::Date(_)) => true,
            (Type::Timestamp, Value::Timestamp(_)) => true,
            (Type::Enum { variants }, Value::Enum(v)) => {
                variants.iter().any(|candidate| candidate == v)
            }
            (Type::Unit(unit), Value::Ref(obj)) => obj.unit == *unit,
            // A list is assigned element-wise by the validator; this arm only checks shape.
            (Type::List(item), Value::List(values)) => {
                values.iter().all(|v| Type::assigns_item(item, v))
            }
            (Type::Error, _) => true,
            _ => false,
        }
    }

    fn assigns_item(item: &Type, value: &Value) -> bool {
        match item {
            Type::Optional(inner) => match value {
                Value::Missing => true,
                other => Type::assigns(inner, other),
            },
            other => Type::assigns(other, value),
        }
    }

    /// Short human-readable name used in diagnostics and by the renderer.
    pub fn label(&self) -> String {
        match self {
            Type::Bool => "bool".into(),
            Type::Int => "int".into(),
            Type::Decimal(scale) => format!("decimal({scale})"),
            Type::Text { max } => match max {
                Some(m) => format!("text<{m}>"),
                None => "text".into(),
            },
            Type::Bytes { max } => match max {
                Some(m) => format!("bytes<{m}>"),
                None => "bytes".into(),
            },
            Type::Date => "date".into(),
            Type::Timestamp => "timestamp".into(),
            Type::Enum { variants } => format!(
                "enum{{{}}}",
                variants.iter().map(|v| &**v).collect::<Vec<_>>().join(",")
            ),
            Type::Unit(sym) => format!("ref({sym:#x})"),
            Type::List(item) => format!("list<{}>", item.label()),
            Type::Optional(inner) => format!("{}?", inner.label()),
            Type::Error => "<invalid>".into(),
        }
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.label())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::ObjId;

    #[test]
    fn scale_is_part_of_the_type() {
        let two = Type::Decimal(2);
        assert!(two.assigns(&Value::decimal(1234, 2)));
        assert!(two.assigns(&Value::decimal(12, 0)));
        // Three fractional digits do not fit a property declared at scale 2.
        assert!(!two.assigns(&Value::decimal(12_345, 3)));
    }
    #[test]
    fn missing_assigns_nothing() {
        assert!(!Type::Int.assigns(&Value::Missing));
        assert!(Type::Int.optional().assigns(&Value::Int(1)));
        assert!(
            Type::List(Box::new(Type::Int.optional())).assigns(&Value::List(
                vec![Value::Missing, Value::Int(2)].into_boxed_slice()
            ))
        );
    }

    #[test]
    fn references_carry_their_unit_identity() {
        let unit = crate::identity::fingerprint("shop.unit.product");
        let other = crate::identity::fingerprint("shop.unit.customer");
        let value = Value::Ref(ObjId::new(unit, 1));
        assert!(Type::Unit(unit).assigns(&value));
        assert!(!Type::Unit(other).assigns(&value));
    }
    #[test]
    fn enum_membership_is_checked() {
        let ty = Type::Enum {
            variants: vec!["new".to_string().into_boxed_str()].into_boxed_slice(),
        };
        assert!(ty.assigns(&Value::Enum("new".into())));
        assert!(!ty.assigns(&Value::Enum("paid".into())));
    }
}
