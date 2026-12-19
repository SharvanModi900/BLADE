//! Type, expression and literal lowering: the value-shaped half of construction.
//!
//! A type spelling, an expression string and a JSON literal are the three ways an author writes a
//! *value* into the surface format; this child turns each into its IR form, refusing anything inexact
//! rather than guessing at the intent.

use crate::definition::expression::{self, Expr};
use crate::definition::surface::TypeSpecWire;
use crate::diagnostic::{Diagnostic, Key, Loc, code};
use crate::identity::Kind;
use crate::value::{Date, Decimal, MAX_DECIMAL_SCALE, Timestamp, Type, Value};

use super::{Lower, location_keys};

impl<'a> Lower<'a> {
    pub(super) fn expression(
        &mut self,
        text: Option<&str>,
        location: &Loc,
        field: &str,
    ) -> Option<Expr> {
        let text = text?;
        match expression::parse(text) {
            Ok(parsed) => Some(parsed),
            Err(failure) => {
                let mut keys = location_keys(location).unwrap_or_default();
                keys.extend(field.split('.').map(Key::name));
                let mut diagnostic = Diagnostic::error(
                    failure.code,
                    Loc::expr(keys, failure.offset),
                    failure.message,
                );
                if let Some(hint) = failure.hint {
                    diagnostic = diagnostic.with_hint(hint);
                }
                self.diags.push(diagnostic);
                None
            }
        }
    }

    pub(super) fn lower_type(&mut self, wire: &TypeSpecWire, location: Loc) -> Option<Type> {
        let (name, fields) = wire.parts();
        let name = name.trim();
        let optional = wire.optional_flag();
        let scale = fields.and_then(|f| f.scale);
        let max = fields.and_then(|f| f.max);
        let head = name.strip_suffix('?').unwrap_or(name);
        let lowered = self.scalar(head, scale, max, fields, location.clone())?;
        if !optional {
            return Some(lowered);
        }
        if matches!(lowered, Type::List(_)) {
            self.diags.error(
                code::SURFACE_BAD_VALUE,
                location,
                "a list may not be optional as a whole; an absent list and an empty list are different facts",
            );
            return Some(lowered);
        }
        Some(lowered.optional())
    }

    fn scalar(
        &mut self,
        name: &str,
        scale: Option<u8>,
        max: Option<u32>,
        fields: Option<&crate::definition::surface::TypeWire>,
        location: Loc,
    ) -> Option<Type> {
        // Shorthand parameters: "decimal(2)", "text(64)", "bytes(1024)".
        let (head, parameter) = match name.split_once('(') {
            Some((head, rest)) => (head, Some(rest.trim_end_matches(')'))),
            None => (name, None),
        };
        match head {
            "bool" | "int" | "date" | "timestamp" => {
                if let Some(text) = parameter {
                    self.diags.error(
                        code::SURFACE_BAD_VALUE,
                        location,
                        format!("'{head}({text})' is not a type; '{head}' takes no parameter"),
                    );
                    return None;
                }
                Some(match head {
                    "bool" => Type::Bool,
                    "int" => Type::Int,
                    "date" => Type::Date,
                    _ => Type::Timestamp,
                })
            }
            "text" | "bytes" => {
                let limit = match parameter {
                    None => max,
                    Some(text) => match text.parse::<u32>() {
                        Ok(0) | Err(_) => {
                            self.diags.error(
                                code::SURFACE_BAD_VALUE,
                                location,
                                format!("'{head}({text})' needs a positive character limit"),
                            );
                            return None;
                        }
                        Ok(value) => Some(value),
                    },
                };
                Some(match head {
                    "text" => Type::Text { max: limit },
                    _ => Type::Bytes { max: limit },
                })
            }
            "decimal" => {
                let from_parameter = match parameter {
                    None => None,
                    Some(text) => {
                        match text.parse::<u8>() {
                            Ok(value) if value <= MAX_DECIMAL_SCALE => Some(value),
                            Ok(value) => {
                                self.diags.error(
                                code::SCALE_EXCEEDED,
                                location.clone(),
                                format!("scale {value} exceeds the runtime limit {MAX_DECIMAL_SCALE}"),
                            );
                                return None;
                            }
                            Err(_) => {
                                self.diags.error(
                                    code::SURFACE_BAD_VALUE,
                                    location.clone(),
                                    format!("'{text}' is not a numeric scale"),
                                );
                                return None;
                            }
                        }
                    }
                };
                let chosen = from_parameter.or(scale);
                match chosen {
                    Some(value) if value <= MAX_DECIMAL_SCALE => Some(Type::Decimal(value)),
                    Some(value) => {
                        self.diags.error(
                            code::SCALE_EXCEEDED,
                            location,
                            format!("scale {value} exceeds the runtime limit {MAX_DECIMAL_SCALE}"),
                        );
                        None
                    }
                    None => {
                        self.diags.error(
                            code::SURFACE_MISSING_FIELD,
                            location,
                            "a decimal must declare its scale, because scale is part of its type",
                        );
                        None
                    }
                }
            }
            "enum" => {
                let variants: Vec<Box<str>> = fields
                    .map(|f| {
                        f.values
                            .iter()
                            .map(|v| v.clone().into_boxed_str())
                            .collect()
                    })
                    .unwrap_or_default();
                if variants.is_empty() {
                    self.diags.error(
                        code::ENUM_EMPTY,
                        location,
                        "an enum must declare at least one variant",
                    );
                    return Some(Type::Error);
                }
                Some(Type::Enum {
                    variants: variants.into_boxed_slice(),
                })
            }
            "unit" => {
                let Some(target) = fields.and_then(|f| f.unit.clone()) else {
                    self.diags.error(
                        code::SURFACE_MISSING_FIELD,
                        location,
                        "a reference must name the unit it points at",
                    );
                    return Some(Type::Error);
                };
                let id = self.reference(Kind::Unit, &target, location);
                Some(Type::Unit(id))
            }
            "list" => {
                let Some(item) = fields.and_then(|f| f.item.clone()) else {
                    self.diags.error(
                        code::SURFACE_MISSING_FIELD,
                        location,
                        "a list must declare its element type",
                    );
                    return Some(Type::Error);
                };
                let inner = self.lower_type(&TypeSpecWire::Full(*item), location.clone())?;
                if matches!(inner, Type::Optional(_)) {
                    self.diags.error(
                        code::SURFACE_BAD_VALUE,
                        location,
                        "a list element may not be optional; absence inside a collection has no defined order semantics",
                    );
                    return Some(Type::Error);
                }
                Some(Type::List(Box::new(inner)))
            }
            other => {
                self.diags.error(
                    code::SURFACE_BAD_VALUE,
                    location,
                    format!("'{other}' is not a UAR type"),
                );
                None
            }
        }
    }

    /// Convert a JSON literal into a typed value, refusing anything inexact.
    pub(super) fn literal(
        &mut self,
        json: &serde_json::Value,
        type_: &Type,
        location: Loc,
    ) -> Option<Value> {
        let target = type_.inner();
        match json {
            serde_json::Value::Null => {
                self.diags.warning(
                    code::SURFACE_BAD_VALUE,
                    location,
                    "null means 'not declared'; omit the field instead of assigning null",
                );
                None
            }
            serde_json::Value::Bool(b) => match target {
                Type::Bool => Some(Value::Bool(*b)),
                other => self.mismatch(other, Value::Bool(*b), location),
            },
            serde_json::Value::Number(number) => {
                if let Some(int) = number.as_i64() {
                    return match target {
                        Type::Int => Some(Value::Int(int)),
                        Type::Decimal(scale) => {
                            Decimal::from_i64(int).rescale(*scale).map(Value::Decimal)
                        }
                        // Deliberately refused: a sku written `123` must not equal one written
                        // `"123"` or `"0123"`, and silently stringifying would make uniqueness
                        // depend on how a JSON parser happened to print the number.
                        Type::Text { .. } => {
                            self.diags.error(
                                code::TYPE_MISMATCH,
                                location,
                                format!(
                                    "{number} is a number; a text value must be written in quotes"
                                ),
                            );
                            None
                        }
                        other => self.mismatch(other, Value::Int(int), location),
                    };
                }
                // Reached only for a literal with a fractional part. Converting it through f64
                // would mint a value the author did not write.
                self.diags.error(
                    code::FLOAT_LITERAL,
                    location,
                    format!("'{number}' is a JSON floating-point number and cannot be exact"),
                );
                None
            }
            serde_json::Value::String(text) => {
                match target {
                    Type::Text { .. } => Some(Value::text(text.clone())),
                    Type::Enum { .. } => Some(Value::Enum(text.clone().into_boxed_str())),
                    Type::Decimal(scale) => match Decimal::parse(text) {
                        Some(value) if value.scale() <= *scale => Some(Value::Decimal(value)),
                        Some(value) => {
                            self.diags.error(
                            code::SCALE_EXCEEDED,
                            location,
                            format!("'{text}' has {} fractional digits, the property allows {scale}", value.scale()),
                        );
                            None
                        }
                        None => {
                            self.diags.error(
                                code::TYPE_MISMATCH,
                                location,
                                format!("'{text}' is not a decimal number"),
                            );
                            None
                        }
                    },
                    Type::Date => match Date::parse_iso(text) {
                        Some(date) => Some(Value::Date(date)),
                        None => {
                            self.diags.error(
                                code::TYPE_MISMATCH,
                                location,
                                format!("'{text}' is not a YYYY-MM-DD date"),
                            );
                            None
                        }
                    },
                    Type::Timestamp => match Timestamp::parse_iso(text) {
                        Some(stamp) => Some(Value::Timestamp(stamp)),
                        None => {
                            self.diags.error(
                                code::TYPE_MISMATCH,
                                location,
                                format!("'{text}' is not an ISO-8601 timestamp"),
                            );
                            None
                        }
                    },
                    Type::Bool => match text.as_str() {
                        "true" => Some(Value::Bool(true)),
                        "false" => Some(Value::Bool(false)),
                        _ => self.mismatch(target, Value::text(text.clone()), location),
                    },
                    Type::Bytes { .. } => {
                        self.diags.error(
                            code::SURFACE_BAD_VALUE,
                            location,
                            "a bytes default must be written as an array of 0-255 integers",
                        );
                        None
                    }
                    Type::Int => match text.parse::<i64>() {
                        Ok(int) => Some(Value::Int(int)),
                        Err(_) => self.mismatch(target, Value::text(text.clone()), location),
                    },
                    other => {
                        self.diags.error(
                            code::TYPE_MISMATCH,
                            location,
                            format!("'{text}' cannot be a {}", other.label()),
                        );
                        None
                    }
                }
            }
            serde_json::Value::Array(items) => match target {
                Type::List(item_type) => {
                    let mut values = Vec::with_capacity(items.len());
                    for (index, item) in items.iter().enumerate() {
                        let field = location.push(Key::Index(index));
                        let value = self.literal(item, item_type, field)?;
                        values.push(value);
                    }
                    Some(Value::List(values.into_boxed_slice()))
                }
                Type::Bytes { max } => {
                    let mut bytes = Vec::with_capacity(items.len());
                    for (index, item) in items.iter().enumerate() {
                        let field = location.push(Key::Index(index));
                        match item.as_u64() {
                            Some(value) if value <= 255 => bytes.push(value as u8),
                            _ => {
                                self.diags.error(
                                    code::TYPE_MISMATCH,
                                    field,
                                    "a bytes literal is an array of integers from 0 to 255",
                                );
                                return None;
                            }
                        }
                    }
                    if max.is_some_and(|limit| bytes.len() as u32 > limit) {
                        self.diags.error(
                            code::RANGE_INVALID,
                            location,
                            format!("{} bytes exceeds the declared limit", bytes.len()),
                        );
                        return None;
                    }
                    Some(Value::Bytes(bytes.into_boxed_slice()))
                }
                other => {
                    self.diags.error(
                        code::TYPE_MISMATCH,
                        location,
                        format!("a list literal cannot be assigned to {}", other.label()),
                    );
                    None
                }
            },
            serde_json::Value::Object(_) => {
                self.diags.error(
                    code::SURFACE_BAD_VALUE,
                    location,
                    "an object is not a value in UAR; declare a unit and relate it instead",
                );
                None
            }
        }
    }

    fn mismatch(&mut self, expected: &Type, got: Value, location: Loc) -> Option<Value> {
        self.diags.error(
            code::TYPE_MISMATCH,
            location,
            format!("{got} is not a valid {}", expected.label()),
        );
        None
    }
}
