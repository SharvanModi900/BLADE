//! Identity of a *declared* concept.
//!
//! A symbol is not an index into a table and not a slot handed out at parse time: it is a
//! fingerprint of the canonical path the author wrote. Nothing allocates it, so it cannot drift —
//! restart the process, recompile on another machine, rebuild the IR after a crash, and
//! `shop.unit.product.price` is the same `SymbolId` every time. That is what lets a compiled image,
//! a journal entry and a UI binding be compared, cached and invalidated by identity alone.
//!
//! The fingerprint is verified rather than trusted. The table stores the canonical path beside the
//! fingerprint, so an accidental or engineered collision becomes a rejected definition (`UAR110`)
//! instead of two concepts silently merging into one.

use std::fmt;

/// Version of the fingerprinting scheme. Recorded in every persisted image.
///
/// `FNV-1a` is chosen because it is trivial, deterministic across platforms, and not a secret.
/// Changing it invalidates every persisted journal, which is why the scheme is versioned and the
/// memory engine refuses to mix schemes.
pub const IDENTITY_SCHEME: u32 = 1;

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// Identity of a declared concept: a unit, property, relation, constraint, operation,
/// capability, view, view element, or a name an operation body introduces.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
pub struct SymbolId(pub u64);

impl SymbolId {
    /// Sentinel for "no symbol". Never produced by [`fingerprint`].
    pub const NIL: SymbolId = SymbolId(0);

    pub fn is_nil(self) -> bool {
        self == SymbolId::NIL
    }

    /// Short form used in dumps and diagnostics: the full 64-bit value, zero padded, so that
    /// two symbols line up in a diff. The readable path is always available through the symbol
    /// table; this is only for places where no table is at hand.
    pub fn short(self) -> String {
        format!("{:016x}", self.0)
    }
}

impl fmt::LowerHex for SymbolId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::LowerHex::fmt(&self.0, f)
    }
}

impl fmt::Display for SymbolId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:#x}", self.0)
    }
}

/// The category of a declared concept. Part of the canonical path, so that a property and
/// a relation may share the local name `count` without colliding.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum Kind {
    App,
    Unit,
    Property,
    Relation,
    Attribute,
    Constraint,
    Capability,
    Operation,
    Field,
    View,
    Element,
    /// A name introduced inside an operation body (`{"create": "stock", "as": "row"}`). Interned, never
    /// declared: a binding belongs to one body's scope, so it is not a concept the application can be asked
    /// about from outside and no store key is ever derived from it alone.
    Local,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::App => "app",
            Kind::Unit => "unit",
            Kind::Property => "prop",
            Kind::Relation => "rel",
            Kind::Attribute => "attr",
            Kind::Constraint => "constraint",
            Kind::Capability => "cap",
            Kind::Operation => "op",
            Kind::Field => "field",
            Kind::View => "view",
            Kind::Element => "element",
            Kind::Local => "local",
        }
    }
}

/// Builds the canonical path for a concept. `<app>.<kind>.<name>[.<name>...]`.
pub fn canonical(app: &str, kind: Kind, name: &str) -> String {
    format!("{app}.{}.{name}", kind.as_str())
}

/// Content-addressed fingerprint of a canonical path.
pub fn fingerprint(path: &str) -> SymbolId {
    let mut hash = FNV_OFFSET;
    for byte in path.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    // 0 is reserved for SymbolId::NIL; one input in 2^64 gets bumped to 1 instead.
    if hash == 0 {
        SymbolId(1)
    } else {
        SymbolId(hash)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_is_stable_and_nil_free() {
        let a = fingerprint("shop.unit.product");
        let b = fingerprint("shop.unit.product");
        assert_eq!(a, b);
        assert_ne!(a, SymbolId::NIL);
        assert_ne!(fingerprint(""), SymbolId::NIL);
    }

    #[test]
    fn kind_separates_paths_that_share_a_local_name() {
        assert_eq!(
            canonical("shop", Kind::Property, "count"),
            "shop.prop.count"
        );
        assert_ne!(
            fingerprint(&canonical("shop", Kind::Property, "count")),
            fingerprint(&canonical("shop", Kind::Relation, "count"))
        );
    }
}
