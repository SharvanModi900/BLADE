//! Reading one typed value from text, for a caller who has no definition file to write it in.
//!
//! # Why this lives with the types and not with the command line
//!
//! [`Decimal::parse`](crate::value::Decimal::parse), [`Date::parse_iso`](crate::value::Date::parse_iso)
//! and [`Timestamp::parse_iso`](crate::value::Timestamp::parse_iso) already own the grammar of each
//! scalar: what `12.500` means and what `2024-01-02T03:04:05Z` means are decisions of the value domain,
//! made once so that a definition file, a journal replay and a typed argument cannot each develop a
//! slightly different reading of the same text. What was missing is the step that consults a *declaration*
//! to decide which grammar applies — which is exactly the rule this module owns, because "does this text
//! fit this type" is the same question [`Type::assigns`] answers for a value.
//!
//! A CLI that parsed text itself would be a second surface format with its own bugs. This way the only
//! extra rule anywhere in the runtime for turning characters into a fact is here, and it is total: every
//! declared type is either handled or refused by name.
//!
//! # What is deliberately not accepted
//!
//! * **`null`, `~` or an empty string for an absent value.** Absence on a command line is the argument not
//!   being given, which is what [`Frame::argument`](crate::execution::call::Frame::argument) already
//!   reports as [`Value::Missing`]. A second spelling of absence is how a runtime ends up distinguishing
//!   "not supplied" from "supplied as nothing" in production, for no benefit.
//! * **Instance references.** A reference names an instance the memory engine *minted*:
//!   [`Host::create`](crate::execution::Host::create) allocates `(unit, sequence)`, and text typed at a command
//!   line can only assert an identity, never obtain one. `ObjId`'s rendering is a display form rather than an
//!   input grammar, and the reference a call should hold is the one a query handed back.
//! * **Lists.** Written in a definition file, where their element types are checked one by one.

use crate::value::calendar::{Date, Timestamp};
use crate::value::data::Value;
use crate::value::decimal::Decimal;
use crate::value::lattice::Type;

/// Read `text` as a value of the declared type, or say in one sentence why it is not one.
///
/// The message is written for a terminal reader: it names what the declaration asked for rather than
/// echoing the input, which is the form that lets a person fix a mistyped argument without opening the
/// definition.
pub fn from_text(declared: &Type, text: &str) -> Result<Value, String> {
    match declared {
        // `Optional` says a value may be absent, not that it is spelled differently, so the grammar is the
        // one underneath. Absence itself is the argument not being given — see the module documentation.
        Type::Optional(inner) => from_text(inner, text),
        Type::Bool => match text {
            "true" => Ok(Value::Bool(true)),
            "false" => Ok(Value::Bool(false)),
            _ => Err("a bool is written `true` or `false`".to_string()),
        },
        Type::Int => match text.parse::<i64>() {
            Ok(value) => Ok(Value::Int(value)),
            Err(_) => Err(format!("'{text}' is not a whole number")),
        },
        Type::Decimal(scale) => {
            let decimal =
                Decimal::parse(text).ok_or_else(|| format!("'{text}' is not a decimal number"))?;
            // The declared scale is the one the value is stored and printed at, so `12.5` supplied for a
            // `decimal(2)` is read as `12.50`. Going the other way is refused rather than rounded: the extra
            // digits are the caller's meaning, and no runtime should guess which way to drop them.
            decimal.rescale(*scale).map(Value::Decimal).ok_or_else(|| {
                format!("'{text}' has more fractional digits than the declared scale {scale}")
            })
        }
        Type::Text { max } => {
            if let Some(limit) = max {
                if text.len() as u32 > *limit {
                    return Err(format!(
                        "'{text}' is longer than the declared {limit} characters"
                    ));
                }
            }
            Ok(Value::text(text))
        }
        Type::Date => Date::parse_iso(text)
            .map(Value::Date)
            .ok_or_else(|| format!("'{text}' is not a date written YYYY-MM-DD")),
        Type::Timestamp => Timestamp::parse_iso(text)
            .map(Value::Timestamp)
            .ok_or_else(|| {
                format!("'{text}' is not an instant written YYYY-MM-DDTHH:MM:SS with a zone")
            }),
        Type::Enum { variants } => {
            if variants.iter().any(|variant| &**variant == text) {
                Ok(Value::Enum(text.into()))
            } else {
                Err(format!(
                    "'{text}' is not one of the declared variants: {}",
                    variants
                        .iter()
                        .map(|variant| &**variant)
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
            }
        }
        Type::Unit(_) => Err(format!(
            "'{text}' names an instance, and instance identities are minted by the memory engine, which \
             this build does not have yet"
        )),
        Type::List(item) => Err(format!(
            "a list of {} is declared in a definition file rather than on a command line",
            item.label()
        )),
        Type::Bytes { .. } => Err(
            "a byte string is declared in a definition file, not typed as an argument".to_string(),
        ),
        // Only produced by a rejected expression, so a declaration that reached here was never checked.
        Type::Error => Err("the argument's declared type is itself unresolved".to_string()),
    }
}

/// Whether the declared type has any textual form at all, so a caller can say "this argument cannot be
/// supplied on a command line" before the user has typed a value.
///
/// Every variant is named rather than caught by a wildcard: a future type constructor has to be decided
/// here, in the same change that teaches the ISA and the renderer about it.
pub fn is_typable(declared: &Type) -> bool {
    match declared {
        Type::Bool
        | Type::Int
        | Type::Decimal(_)
        | Type::Text { .. }
        | Type::Date
        | Type::Timestamp
        | Type::Enum { .. } => true,
        Type::Optional(inner) => is_typable(inner),
        Type::Unit(_) | Type::List(_) | Type::Bytes { .. } | Type::Error => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(value: Value) -> String {
        value.render()
    }

    #[test]
    fn a_scalar_is_read_at_its_declared_type() {
        assert_eq!(from_text(&Type::Bool, "true"), Ok(Value::Bool(true)));
        assert_eq!(from_text(&Type::Int, "-4040"), Ok(Value::Int(-4040)));
        assert_eq!(
            from_text(&Type::Decimal(2), "12.50"),
            Ok(Value::decimal(1250, 2))
        );
        assert_eq!(
            from_text(&Type::Text { max: Some(32) }, "MUG-1"),
            Ok(Value::text("MUG-1"))
        );
        assert_eq!(
            from_text(&Type::Date, "2024-01-02"),
            Ok(Value::Date(Date::parse_iso("2024-01-02").unwrap()))
        );
        assert_eq!(
            from_text(&Type::Timestamp, "2024-01-02T03:04:05Z"),
            Ok(Value::Timestamp(
                Timestamp::parse_iso("2024-01-02T03:04:05Z").unwrap()
            ))
        );
    }

    #[test]
    fn a_number_is_read_at_the_scale_the_type_declares() {
        // `12.5` into a `decimal(2)` is the same money, and the declared scale is what a receipt prints, so
        // the value keeps the declaration's digits rather than the text's.
        let value = from_text(&Type::Decimal(2), "12.5").unwrap();
        assert_eq!(value, Value::decimal(1250, 2));
        assert_eq!(value.render(), "12.50", "printed at the declared scale");
        // More digits than the type allows cannot be held without inventing a rounding rule.
        let error = from_text(&Type::Decimal(2), "12.555").unwrap_err();
        assert!(error.contains("more fractional digits"), "{error}");
    }

    #[test]
    fn a_value_outside_its_declaration_is_refused_with_the_declaration() {
        assert_eq!(
            from_text(&Type::Text { max: Some(3) }, "MUG-1"),
            Err("'MUG-1' is longer than the declared 3 characters".to_string())
        );
        assert!(
            from_text(&Type::Bool, "yes")
                .unwrap_err()
                .contains("`true` or `false`"),
            "the message says what to type"
        );
        assert!(
            from_text(&Type::Int, "1,000").is_err(),
            "a separator is not a number"
        );
    }

    #[test]
    fn an_enum_must_be_a_declared_variant() {
        let declared = Type::Enum {
            variants: ["draft", "published"].iter().map(|s| (*s).into()).collect(),
        };
        assert_eq!(
            from_text(&declared, "published"),
            Ok(Value::Enum("published".into()))
        );
        let error = from_text(&declared, "archived").unwrap_err();
        assert!(error.contains("draft, published"), "{error}");
    }

    #[test]
    fn a_type_with_no_textual_form_says_so_instead_of_guessing() {
        let unit = crate::identity::SymbolId(1);
        assert!(!is_typable(&Type::Unit(unit)));
        assert!(!is_typable(&Type::List(Box::new(Type::Int))));
        assert!(
            is_typable(&Type::Int),
            "a list's element is not the argument's type"
        );
        // `Optional` is the declaration's concern, not a different grammar, however it is nested.
        assert!(is_typable(&Type::Optional(Box::new(Type::Int))));
        assert!(
            !is_typable(&Type::Optional(Box::new(Type::List(Box::new(Type::Int))))),
            "optional does not make an unwriteable type writeable"
        );
        assert_eq!(
            from_text(&Type::Optional(Box::new(Type::Int)), "7"),
            Ok(Value::Int(7))
        );
        assert_eq!(
            from_text(&Type::Optional(Box::new(Type::Bool)), "maybe"),
            Err("a bool is written `true` or `false`".to_string())
        );
    }

    #[test]
    fn what_is_read_is_what_the_type_would_accept() {
        // The two rules must agree, or the command line would accept a value the runtime then refuses:
        // reading a literal is the same contract the checker applies.
        let cases: &[(&Type, &[&str])] = &[
            (&Type::Decimal(2), &["12.50", "0.00", "-1.25", "3000"]),
            (&Type::Text { max: Some(32) }, &["MUG-1", ""]),
            (&Type::Int, &["0", "-1", "9223372036854775807"]),
        ];
        for (declared, readings) in cases {
            for case in *readings {
                let value = from_text(declared, case)
                    .unwrap_or_else(|error| panic!("'{case}' as {}: {error}", declared.label()));
                assert!(
                    declared.assigns(&value),
                    "'{case}' read as {} but {} would refuse it",
                    declared.label(),
                    declared.label()
                );
                assert!(
                    !text(value).is_empty() || case.is_empty(),
                    "'{case}' rendered as nothing"
                );
            }
        }
    }
}
