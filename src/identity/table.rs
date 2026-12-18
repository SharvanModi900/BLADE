//! The symbol table — the only place a fingerprint and its readable path are linked.
//!
//! Every subsystem that prints an identity goes through here, which is what keeps diagnostics
//! readable while hot paths keep comparing `u64`. Two maps are held rather than one because both
//! directions are needed constantly: the compiler interns as it reads a definition, and a journal
//! recovered from disk has only numbers and must be explained to a human.
//!
//! `declared` is the subtle third map. Referencing a concept interns its identity so a diagnostic
//! can name it, but ownership of a name must belong to the declaration alone — otherwise an
//! operation that mentions a unit would make that unit's own declaration look like a duplicate.

use std::collections::{HashMap, HashSet};

use crate::identity::concept::{SymbolId, fingerprint};

/// A name that could not be interned.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct InternError {
    pub incoming: String,
    /// The already-interned path that produced the same fingerprint.
    pub existing: String,
    /// The incoming path is not merely a collision but a malformed identity.
    pub malformed: bool,
}

/// Bidirectional map between fingerprints and canonical paths.
#[derive(Clone, Debug, Default)]
pub struct SymbolTable {
    by_id: HashMap<SymbolId, Box<str>>,
    by_path: HashMap<Box<str>, SymbolId>,
    /// Which interned paths a definition actually *declared*. Referencing a concept interns its
    /// identity so that diagnostics can name it, but ownership of the name belongs to the
    /// declaration alone — otherwise an operation that mentions a unit would make that unit's own
    /// declaration look like a duplicate.
    declared: HashSet<SymbolId>,
}

impl SymbolTable {
    pub fn new() -> Self {
        Self::default()
    }

    /// Intern a canonical path. Interning the same path twice is idempotent.
    ///
    /// Rejects: empty paths, embedded control characters, and fingerprint collisions
    /// between genuinely different paths.
    pub fn intern(&mut self, path: &str) -> Result<SymbolId, InternError> {
        // Canonical paths legitimately contain '.', so only whitespace and control bytes
        // are rejected outright: they cannot survive round-tripping into a journal.
        let malformed = path.is_empty()
            || path.trim() != path
            || path.chars().any(|c| c.is_control() || c == ' ');
        if malformed {
            return Err(InternError {
                incoming: path.to_string(),
                existing: String::new(),
                malformed: true,
            });
        }

        let id = fingerprint(path);
        if let Some(existing) = self.by_id.get(&id) {
            if &**existing != path {
                return Err(InternError {
                    incoming: path.to_string(),
                    existing: existing.to_string(),
                    malformed: false,
                });
            }
            return Ok(id);
        }

        let stored: Box<str> = path.to_string().into_boxed_str();
        self.by_path.insert(stored.clone(), id);
        self.by_id.insert(id, stored);
        Ok(id)
    }

    /// Intern a canonical path and claim it as a declaration.
    ///
    /// Fails on a malformed path, on a fingerprint collision between genuinely different paths,
    /// and on a second declaration of the same path.
    pub fn declare(&mut self, path: &str) -> Result<SymbolId, InternError> {
        let id = self.intern(path)?;
        if !self.declared.insert(id) {
            return Err(InternError {
                incoming: path.to_string(),
                existing: path.to_string(),
                malformed: false,
            });
        }
        Ok(id)
    }

    /// Whether some declaration owns this identity, as opposed to it merely being referenced.
    pub fn is_declared(&self, id: SymbolId) -> bool {
        self.declared.contains(&id)
    }

    /// The canonical path behind an identity, if this runtime knows it.
    pub fn path(&self, id: SymbolId) -> Option<&str> {
        self.by_id.get(&id).map(|s| &**s)
    }

    /// The identity behind a canonical path, if it was interned.
    pub fn lookup(&self, path: &str) -> Option<SymbolId> {
        self.by_path.get(path).copied()
    }

    pub fn len(&self) -> usize {
        self.by_id.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_id.is_empty()
    }

    /// All pairs, ordered by canonical path. Ordering exists so that IR dumps, compiled
    /// images and journal contents are byte-reproducible.
    pub fn sorted(&self) -> Vec<(SymbolId, &str)> {
        let mut out: Vec<(SymbolId, &str)> =
            self.by_id.iter().map(|(id, path)| (*id, &**path)).collect();
        out.sort_unstable_by(|a, b| a.1.cmp(b.1).then(a.0.cmp(&b.0)));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interning_is_idempotent() {
        let mut table = SymbolTable::new();
        let first = table.intern("shop.unit.product").unwrap();
        let second = table.intern("shop.unit.product").unwrap();
        assert_eq!(first, second);
        assert_eq!(table.len(), 1);
        assert_eq!(table.path(first), Some("shop.unit.product"));
    }

    #[test]
    fn collision_is_rejected_not_merged() {
        let mut table = SymbolTable::new();
        table.intern("shop.unit.product").unwrap();
        // A real FNV-1a collision cannot be synthesised cheaply, so point the taken
        // fingerprint at a different path to drive the guard directly.
        let taken = fingerprint("shop.unit.product");
        table
            .by_id
            .insert(taken, "other.path".to_string().into_boxed_str());
        let err = table.intern("shop.unit.product").unwrap_err();
        assert!(!err.malformed);
        assert_eq!(err.existing, "other.path");
        // A rejected intern must not overwrite the symbol that was already there.
        assert_eq!(table.path(taken), Some("other.path"));
        assert_eq!(table.len(), 1);
    }

    #[test]
    fn malformed_paths_are_rejected() {
        let mut table = SymbolTable::new();
        assert!(table.intern("").unwrap_err().malformed);
        assert!(table.intern(" lead").unwrap_err().malformed);
        assert!(table.intern("bad\tname").unwrap_err().malformed);
    }

    #[test]
    fn a_reference_does_not_become_a_declaration() {
        let mut table = SymbolTable::new();
        let referenced = table.intern("shop.unit.product").unwrap();
        assert!(!table.is_declared(referenced));
        table.declare("shop.unit.product").unwrap();
        assert!(table.is_declared(referenced));
        // The second declaration of the same path is a duplicate, not an idempotent intern.
        assert!(table.declare("shop.unit.product").is_err());
    }

    #[test]
    fn sorted_symbols_give_reproducible_order() {
        let mut table = SymbolTable::new();
        for path in ["shop.unit.z", "shop.unit.a", "shop.rel.m"] {
            table.intern(path).unwrap();
        }
        let paths: Vec<&str> = table.sorted().into_iter().map(|(_, p)| p).collect();
        assert_eq!(paths, ["shop.rel.m", "shop.unit.a", "shop.unit.z"]);
    }
}
