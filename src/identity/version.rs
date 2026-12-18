//! Schema version identity.
//!
//! The version is part of the application's identity, not a comment on it: persisted state records
//! which schema produced it, so loading an image whose version differs is a decision the lifecycle
//! engine must make deliberately rather than an accident of parsing.
//!
//! Parsing is therefore strict. A definition format that accepts fuzzy versions invites two readers
//! to disagree about which application is loaded.

use std::fmt;

/// Application identity: name plus the schema version it was declared against.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct AppVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl AppVersion {
    /// Strict parse: exactly three dot-separated decimal components, no leading `v`, no
    /// pre-release suffix. A definition format that accepts fuzzy versions invites two
    /// parsers to disagree about which app is being loaded.
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split('.');
        let number = |part: &str| -> Option<u32> {
            if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            if part.len() > 1 && part.starts_with('0') {
                return None;
            }
            part.parse().ok()
        };
        let major = number(parts.next()?)?;
        let minor = number(parts.next()?)?;
        let patch = number(parts.next()?)?;
        if parts.next().is_some() {
            return None;
        }
        Some(AppVersion {
            major,
            minor,
            patch,
        })
    }
}

impl fmt::Display for AppVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_parse_is_strict() {
        assert_eq!(
            AppVersion::parse("1.2.3"),
            Some(AppVersion {
                major: 1,
                minor: 2,
                patch: 3
            })
        );
        assert_eq!(AppVersion::parse("1.2"), None);
        assert_eq!(AppVersion::parse("1.2.3.4"), None);
        assert_eq!(AppVersion::parse("1.02.3"), None);
        assert_eq!(AppVersion::parse("v1.2.3"), None);
        assert_eq!(AppVersion::parse("1.2.x"), None);
    }

    #[test]
    fn ordering_is_by_component_not_by_spelling() {
        assert!(AppVersion::parse("1.2.10").unwrap() > AppVersion::parse("1.2.9").unwrap());
        assert!(AppVersion::parse("2.0.0").unwrap() > AppVersion::parse("1.99.99").unwrap());
        assert_eq!(
            AppVersion::parse("1.2.3").unwrap().to_string(),
            "1.2.3".to_string()
        );
    }
}
