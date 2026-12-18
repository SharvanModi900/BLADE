//! Values — the facts a live application holds.
//!
//! A value is self-describing and finite, which is what lets the memory engine journal it without a
//! schema lookup and lets the experience engine render it without asking the definition what it
//! means. [`TypeTag`] is the cheap projection of [`Value`] used by runtime checks that must not
//! rebuild a declared [`crate::value::Type`].
//!
//! `Value::Missing` exists only while evaluating an expression over an absent optional, so that "read
//! a field nobody wrote" is an explicit third state rather than an invented zero. The checker forbids
//! it from reaching storage, comparison or an operation argument unless a default is applied.

use std::cmp::Ordering;
use std::fmt;

use crate::identity::ObjId;
use crate::value::calendar::{Date, Timestamp};
use crate::value::decimal::Decimal;

/// A stored or computed fact.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum Value {
    Bool(bool),
    Int(i64),
    Decimal(Decimal),
    Text(Box<str>),
    Bytes(Box<[u8]>),
    Date(Date),
    Timestamp(Timestamp),
    /// Tagged member of a declared enum.
    Enum(Box<str>),
    /// Reference to an existing object through its instance identity.
    Ref(ObjId),
    List(Box<[Value]>),
    /// Result of reading an absent optional. Never a legal stored value.
    Missing,
}

impl Value {
    pub fn text(s: impl Into<Box<str>>) -> Self {
        Value::Text(s.into())
    }

    pub fn decimal(mantissa: i128, scale: u8) -> Self {
        Value::Decimal(Decimal::new(mantissa, scale))
    }

    /// The shape of this value, ignoring declared bounds. Used for mismatch messages.
    pub fn tag(&self) -> TypeTag {
        match self {
            Value::Bool(_) => TypeTag::Bool,
            Value::Int(_) => TypeTag::Int,
            Value::Decimal(_) => TypeTag::Decimal,
            Value::Text(_) => TypeTag::Text,
            Value::Bytes(_) => TypeTag::Bytes,
            Value::Date(_) => TypeTag::Date,
            Value::Timestamp(_) => TypeTag::Timestamp,
            Value::Enum(_) => TypeTag::Enum,
            Value::Ref(_) => TypeTag::Ref,
            Value::List(_) => TypeTag::List,
            Value::Missing => TypeTag::Missing,
        }
    }

    pub fn is_missing(&self) -> bool {
        matches!(self, Value::Missing)
    }

    /// Integer view of a numeric value, or `None` if it is not exactly integral.
    pub fn as_int(&self) -> Option<i64> {
        match self {
            Value::Int(i) => Some(*i),
            Value::Decimal(d) => d.rescale(0).map(|d| d.mantissa() as i64),
            _ => None,
        }
    }

    pub fn as_decimal(&self, scale: u8) -> Option<Decimal> {
        match self {
            Value::Int(i) => Decimal::from_i64(*i).rescale(scale),
            Value::Decimal(d) => d.rescale(scale),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Text(s) | Value::Enum(s) => Some(s),
            _ => None,
        }
    }

    /// Render for a terminal cell. Authoritative formatting rules belong to the experience
    /// engine; this is the honest, type-driven default it starts from.
    pub fn render(&self) -> String {
        match self {
            Value::Bool(b) => b.to_string(),
            Value::Int(i) => i.to_string(),
            Value::Decimal(d) => d.to_string(),
            Value::Text(s) => s.to_string(),
            Value::Bytes(b) => format!("<{} bytes>", b.len()),
            Value::Date(d) => d.to_string(),
            Value::Timestamp(t) => t.to_string(),
            Value::Enum(v) => v.to_string(),
            Value::Ref(o) => o.to_string(),
            Value::List(items) => format!(
                "[{}]",
                items
                    .iter()
                    .map(|v| v.render())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Value::Missing => String::new(),
        }
    }

    /// Ordering across heterogeneous values. Total, so that a list index or a unique-key
    /// check never has to guess.
    pub fn compare(&self, other: &Value) -> Option<Ordering> {
        match (self, other) {
            (Value::Bool(a), Value::Bool(b)) => Some(a.cmp(b)),
            (Value::Int(a), Value::Int(b)) => Some(a.cmp(b)),
            (Value::Decimal(a), Value::Decimal(b)) => Some(a.cmp(b)),
            (Value::Int(a), Value::Decimal(b)) => Decimal::from_i64(*a).partial_cmp(b),
            (Value::Decimal(a), Value::Int(b)) => a.partial_cmp(&Decimal::from_i64(*b)),
            (Value::Text(a), Value::Text(b)) | (Value::Enum(a), Value::Enum(b)) => Some(a.cmp(b)),
            (Value::Bytes(a), Value::Bytes(b)) => Some(a.cmp(b)),
            (Value::Date(a), Value::Date(b)) => Some(a.cmp(b)),
            (Value::Timestamp(a), Value::Timestamp(b)) => Some(a.cmp(b)),
            (Value::Ref(a), Value::Ref(b)) => Some(a.cmp(b)),
            (Value::List(a), Value::List(b)) => {
                let n = a.len().min(b.len());
                for i in 0..n {
                    match Value::compare(&a[i], &b[i])? {
                        Ordering::Equal => {}
                        ord => return Some(ord),
                    }
                }
                Some(a.len().cmp(&b.len()))
            }
            _ => None,
        }
    }
}

/// Coarse shape of a [`Value`], for messages that must not echo the whole value.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TypeTag {
    Bool,
    Int,
    Decimal,
    Text,
    Bytes,
    Date,
    Timestamp,
    Enum,
    Ref,
    List,
    Missing,
}

impl TypeTag {
    /// The shape as a person would say it, for a runtime message that must not echo a whole value.
    pub fn label(self) -> &'static str {
        match self {
            TypeTag::Bool => "a bool",
            TypeTag::Int => "an int",
            TypeTag::Decimal => "a decimal",
            TypeTag::Text => "text",
            TypeTag::Bytes => "bytes",
            TypeTag::Date => "a date",
            TypeTag::Timestamp => "a timestamp",
            TypeTag::Enum => "an enum value",
            TypeTag::Ref => "a reference",
            TypeTag::List => "a list",
            TypeTag::Missing => "nothing",
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Text(s) => write!(f, "\"{s}\""),
            other => f.write_str(&other.render()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn heterogeneous_compare_is_undefined_not_wrong() {
        assert_eq!(Value::Int(1).compare(&Value::text("x")), None);
    }
}
