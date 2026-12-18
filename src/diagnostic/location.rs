//! Where a diagnostic points.
//!
//! Note what is *not* here: no `line`/`col` for most diagnostics. The surface format is JSON, and
//! walking a `serde_json::Value` yields a *key path* rather than a byte offset. Key paths
//! (`units.product.stock.kind`) are strictly more useful than line numbers for a declarative format,
//! because they name the concept being declared rather than a position that a reformat would break.
//! Real byte spans arrive with the textual DSL; [`Loc::LineCol`] is reserved for it.

use std::fmt;

/// Address of a declaration inside the source document.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub enum Loc {
    /// Address expressed as a path of document keys and array indices.
    Field(Vec<Key>),
    /// Address inside a declaration string (constraint expression, binding, ...).
    Expr { field: Vec<Key>, offset: usize },
    /// Reserved for the future textual surface format.
    LineCol { line: usize, column: usize },
    /// The whole document, or a location we could not recover.
    #[default]
    Whole,
}

/// One step of a [`Loc::Field`] path.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Key {
    Name(String),
    Index(usize),
}

impl Key {
    pub fn name(s: impl Into<String>) -> Self {
        Key::Name(s.into())
    }
}

impl Loc {
    pub fn field<I, S>(keys: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Loc::Field(keys.into_iter().map(|k| Key::name(k.into())).collect())
    }

    pub fn key(keys: Vec<Key>) -> Self {
        Loc::Field(keys)
    }

    pub fn expr(field: Vec<Key>, offset: usize) -> Self {
        Loc::Expr { field, offset }
    }

    pub fn push(&self, key: Key) -> Self {
        match self {
            Loc::Field(path) => {
                let mut path = path.clone();
                path.push(key);
                Loc::Field(path)
            }
            Loc::Expr { field, offset } => Loc::Expr {
                field: {
                    let mut field = field.clone();
                    field.push(key);
                    field
                },
                offset: *offset,
            },
            other => other.clone(),
        }
    }

    /// Sorts diagnostics: document order first, then message (fully deterministic).
    pub fn sort_key(&self) -> (u8, String, usize) {
        match self {
            Loc::Field(path) => (
                0,
                path.iter().map(key_text).collect::<Vec<_>>().join("."),
                0,
            ),
            Loc::Expr { field, offset } => (
                1,
                field.iter().map(key_text).collect::<Vec<_>>().join("."),
                *offset,
            ),
            Loc::LineCol { line, column } => (2, format!("{line:06}"), *column),
            Loc::Whole => (3, String::new(), 0),
        }
    }
}

fn key_text(key: &Key) -> String {
    match key {
        Key::Name(name) => name.clone(),
        Key::Index(i) => format!("[{i}]"),
    }
}

impl fmt::Display for Loc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Loc::Field(path) => {
                if path.is_empty() {
                    f.write_str("<document>")
                } else {
                    let mut first = true;
                    for key in path {
                        match key {
                            Key::Name(name) => {
                                if !first {
                                    f.write_str(".")?;
                                }
                                f.write_str(name)?;
                            }
                            Key::Index(i) => write!(f, "[{i}]")?,
                        }
                        first = false;
                    }
                    Ok(())
                }
            }
            Loc::Expr { field, offset } => {
                write!(f, "{}", Loc::Field(field.clone()))?;
                write!(f, " @{offset}")
            }
            Loc::LineCol { line, column } => write!(f, "{line}:{column}"),
            Loc::Whole => f.write_str("<document>"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loc_display_uses_key_path() {
        let loc = Loc::field(["units", "product", "price"]);
        assert_eq!(loc.to_string(), "units.product.price");
        assert_eq!(
            Loc::Field(vec![Key::name("steps"), Key::Index(2)]).to_string(),
            "steps[2]"
        );
    }

    #[test]
    fn pushing_a_key_extends_the_path_without_mutating_the_parent() {
        let parent = Loc::field(["units", "product"]);
        let child = parent.push(Key::name("price"));
        assert_eq!(child.to_string(), "units.product.price");
        assert_eq!(parent.to_string(), "units.product");
        // A location that has no path to extend keeps its own address.
        assert_eq!(Loc::Whole.push(Key::name("x")).to_string(), "<document>");
    }

    #[test]
    fn expression_offsets_sort_after_the_field_they_sit_in() {
        let field = Loc::field(["units", "product"]);
        let expr = Loc::expr(vec![Key::name("units"), Key::name("product")], 4);
        assert!(field.sort_key() < expr.sort_key());
    }
}
