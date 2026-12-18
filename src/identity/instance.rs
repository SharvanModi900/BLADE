//! Identity of a *live* object.
//!
//! Content addressing is wrong here: two products share one definition and are two facts. So
//! instance identity pairs the definition it instantiates with a sequence number handed out by the
//! memory engine. The pair is encoded to a fixed 16 bytes so a journal record gets a cheap,
//! sortable primary key that does not depend on the host architecture.
//!
//! [`Id`] is the single slot consumers take when they may be handed either plane. Keeping one type
//! rather than two is what stops the execution engine from learning to spell a definition as a
//! string in order to report it.

use std::fmt;

use crate::identity::concept::SymbolId;

/// Identity of a live object: which definition it instantiates, and which fact it is.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct ObjId {
    pub unit: SymbolId,
    pub seq: u64,
}

impl ObjId {
    pub const SIZE: usize = 16;

    pub fn new(unit: SymbolId, seq: u64) -> Self {
        ObjId { unit, seq }
    }

    /// Journal/key encoding. Fixed size and little-endian so behaviour does not depend
    /// on the host architecture.
    pub fn to_bytes(self) -> [u8; Self::SIZE] {
        let mut out = [0u8; Self::SIZE];
        out[..8].copy_from_slice(&self.unit.0.to_le_bytes());
        out[8..].copy_from_slice(&self.seq.to_le_bytes());
        out
    }

    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::SIZE {
            return None;
        }
        let unit = u64::from_le_bytes(bytes[..8].try_into().ok()?);
        let seq = u64::from_le_bytes(bytes[8..].try_into().ok()?);
        Some(ObjId {
            unit: SymbolId(unit),
            seq,
        })
    }
}

impl fmt::Display for ObjId {
    /// Compact and stable: safe to embed in a rendered value or a log line.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{}:{}", self.unit.short(), self.seq)
    }
}

impl fmt::LowerHex for ObjId {
    /// The journal key encoding as hex, for tests and for recovery tooling that must match a
    /// record against the object it describes.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.to_bytes() {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

/// One identity, usable in every plane. Consumers that only ever see one variant should
/// still take `Id`, so that a definition and an instance can be compared, keyed and
/// journaled through the same slot.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Id {
    /// Identity of something declared.
    Def(SymbolId),
    /// Identity of something that currently exists.
    Instance(ObjId),
}

impl Id {
    pub fn symbol(self) -> Option<SymbolId> {
        match self {
            Id::Def(s) => Some(s),
            Id::Instance(_) => None,
        }
    }

    pub fn object(self) -> Option<ObjId> {
        match self {
            Id::Instance(o) => Some(o),
            Id::Def(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::concept::fingerprint;

    #[test]
    fn obj_id_round_trips_through_journal_bytes() {
        let id = ObjId::new(fingerprint("shop.unit.product"), 42);
        assert_eq!(ObjId::from_bytes(&id.to_bytes()), Some(id));
        assert_eq!(ObjId::from_bytes(&[0u8; 15]), None);
    }

    #[test]
    fn bytes_are_canonical_so_two_encodings_of_one_object_match() {
        let id = ObjId::new(SymbolId(0x0102_0304_0506_0708), 0x090a);
        assert_eq!(
            id.to_bytes(),
            [
                0x08, 0x07, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01, 0x0a, 0x09, 0, 0, 0, 0, 0, 0
            ]
        );
    }

    #[test]
    fn the_two_planes_never_compare_equal() {
        let symbol = fingerprint("shop.unit.product");
        assert_ne!(Id::Def(symbol), Id::Instance(ObjId::new(symbol, 0)));
        assert_eq!(Id::Def(symbol).symbol(), Some(symbol));
        assert_eq!(Id::Instance(ObjId::new(symbol, 0)).symbol(), None);
    }
}
