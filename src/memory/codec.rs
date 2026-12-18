//! The byte encoding: how a value, an identity and a length become durable bytes.
//!
//! # Why this is written rather than serialized
//!
//! `Value` has no `Serialize` impl, and that is a decision rather than an omission. A generic serializer
//! would pick a representation for each variant — usually the *smallest* one, which is text for a decimal —
//! and the store would then depend on a library's choice of float formatting for the correctness of money.
//! Two requirements here are stronger than convenience:
//!
//! * **Exactness.** A `decimal(2)` must come back with scale 2, not with whatever the encoder thought it
//!   looked like. So a decimal is stored as its mantissa and its scale, exactly as [`Decimal`] holds them,
//!   and the round trip is an identity rather than a parse.
//! * **Canonicity.** An integrity digest is only meaningful if the same state always produces the same
//!   bytes. Every integer is little-endian and fixed width — the same promise
//!   [`ObjId::to_bytes`](crate::identity::ObjId::to_bytes) makes — so a journal written on one machine
//!   replays identically on another, and a digest mismatch means damage rather than a platform difference.
//!
//! Values are *self-describing*: each carries a tag byte. The store therefore never needs the definition to
//! decode a record, which is what lets recovery read a journal before the IR has been consulted about
//! anything, and what lets `uar memory` report a graph whose definition has since changed. Type validation
//! is applied afterwards, as a *refusal* ([`Kind::TypeRefused`]) rather
//! than as a decoding rule — a value that will not be accepted is still a value that must be readable.
//!
//! # What is deliberately refused
//!
//! [`Value::Missing`] cannot be encoded. Absence is the *absence of a cell*, and a format that can write
//! "missing" as a fact is a format in which a later read cannot tell an erased field from a field that was
//! never in the schema. The store writes an explicit removal record instead.
//!
//! Lengths are bounded: one text or bytes field, one list, and one nested value each have a ceiling, and a
//! depth cap stops a crafted buffer from recursing until the stack is gone. These are the format's limits,
//! stated as constants so that a future version bump is an explicit decision.

use crate::identity::{ObjId, SymbolId};
use crate::memory::error::{Error, Kind};
use crate::value::{Date, Decimal, Timestamp, Value};

/// Tag for [`Value::Bool`]. Adding a tag, or changing one, is a format version bump: persisted journals
/// and snapshots are matched against them.
const TAG_BOOL: u8 = 1;
const TAG_INT: u8 = 2;
const TAG_DECIMAL: u8 = 3;
const TAG_TEXT: u8 = 4;
const TAG_BYTES: u8 = 5;
const TAG_DATE: u8 = 6;
const TAG_TIMESTAMP: u8 = 7;
const TAG_ENUM: u8 = 8;
const TAG_REF: u8 = 9;
const TAG_LIST: u8 = 10;

/// One text or bytes field may not exceed this. A declaration caps a property far tighter; this is the
/// ceiling of the *format*, so that a damaged length prefix cannot ask for gigabytes. It is set below the
/// journal's [`MAX_FRAME`](crate::memory::journal::MAX_FRAME) so that one legal value is always journalable
/// on its own — a format whose largest field does not fit its own transaction frame has two limits, and one
/// of them is a lie.
pub const MAX_BLOB: usize = 1024 * 1024;
/// One list may hold at most this many items.
pub const MAX_ITEMS: usize = 1 << 20;
/// How deep a value may nest. The decoder enforces it as it goes, so a crafted buffer cannot recurse
/// past the stack.
pub const MAX_DEPTH: usize = 32;

/// A growing byte buffer. Infallible for fixed-width pushes; the length-carrying ones can refuse.
#[derive(Default, Clone, Debug)]
pub struct Writer {
    out: Vec<u8>,
}

impl Writer {
    pub fn new() -> Self {
        Writer::default()
    }

    pub fn len(&self) -> usize {
        self.out.len()
    }

    pub fn is_empty(&self) -> bool {
        self.out.is_empty()
    }

    pub fn bytes(&self) -> &[u8] {
        &self.out
    }

    pub fn take(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.out)
    }

    /// Raw bytes, laid down as they are. Framing has to append a region that was already encoded, and a
    /// length prefix would describe a *field* rather than a continuation.
    pub fn raw(&mut self, bytes: &[u8]) {
        self.out.extend_from_slice(bytes);
    }

    pub fn u8(&mut self, value: u8) {
        self.out.push(value);
    }

    pub fn bool(&mut self, value: bool) {
        self.out.push(u8::from(value));
    }

    pub fn u32(&mut self, value: u32) {
        self.out.extend_from_slice(&value.to_le_bytes());
    }

    pub fn u64(&mut self, value: u64) {
        self.out.extend_from_slice(&value.to_le_bytes());
    }

    pub fn i64(&mut self, value: i64) {
        self.out.extend_from_slice(&value.to_le_bytes());
    }

    pub fn i128(&mut self, value: i128) {
        self.out.extend_from_slice(&value.to_le_bytes());
    }

    /// A count or a byte-length prefix. Refused past [`u32::MAX`], because silently truncating one would
    /// describe a shorter field than the one that was written.
    pub fn len_prefix(&mut self, value: usize, site: &'static str) -> Result<(), Error> {
        let width: u32 = value.try_into().map_err(|_| {
            Error::new(
                Kind::RecordTooLarge,
                crate::diagnostic::Loc::Whole,
                site,
                format!("{value} bytes will not fit in one length prefix"),
            )
        })?;
        self.u32(width);
        Ok(())
    }

    pub fn blob(&mut self, value: &[u8], site: &'static str) -> Result<(), Error> {
        if value.len() > MAX_BLOB {
            return Err(too_large(site, "a field", value.len(), MAX_BLOB));
        }
        self.len_prefix(value.len(), site)?;
        self.out.extend_from_slice(value);
        Ok(())
    }

    pub fn text(&mut self, value: &str, site: &'static str) -> Result<(), Error> {
        self.blob(value.as_bytes(), site)
    }

    pub fn symbol(&mut self, id: SymbolId) {
        self.u64(id.0);
    }

    pub fn object(&mut self, id: ObjId) {
        self.out.extend_from_slice(&id.to_bytes());
    }

    /// One self-describing value. `depth` is how many levels of list this value is already inside, so a
    /// caller encoding a top-level value passes `0`.
    pub fn value(&mut self, value: &Value, depth: usize, site: &'static str) -> Result<(), Error> {
        match value {
            Value::Bool(inner) => {
                self.u8(TAG_BOOL);
                self.bool(*inner);
            }
            Value::Int(inner) => {
                self.u8(TAG_INT);
                self.i64(*inner);
            }
            Value::Decimal(decimal) => {
                self.u8(TAG_DECIMAL);
                self.i128(decimal.mantissa());
                self.u8(decimal.scale());
            }
            Value::Text(text) => {
                self.u8(TAG_TEXT);
                self.text(text, site)?;
            }
            Value::Bytes(raw) => {
                self.u8(TAG_BYTES);
                self.blob(raw, site)?;
            }
            Value::Date(date) => {
                self.u8(TAG_DATE);
                self.i64(i64::from(date.0));
            }
            Value::Timestamp(stamp) => {
                self.u8(TAG_TIMESTAMP);
                self.i64(stamp.micros());
            }
            Value::Enum(variant) => {
                self.u8(TAG_ENUM);
                self.text(variant, site)?;
            }
            Value::Ref(obj) => {
                self.u8(TAG_REF);
                self.object(*obj);
            }
            Value::List(items) => {
                if depth >= MAX_DEPTH {
                    return Err(Error::new(
                        Kind::ValueUnencodable,
                        crate::diagnostic::Loc::Whole,
                        site,
                        format!("a value nests past the {MAX_DEPTH} levels this format carries"),
                    ));
                }
                if items.len() > MAX_ITEMS {
                    return Err(too_large(site, "a list", items.len(), MAX_ITEMS));
                }
                self.u8(TAG_LIST);
                self.len_prefix(items.len(), site)?;
                for item in items.iter() {
                    self.value(item, depth + 1, site)?;
                }
            }
            Value::Missing => {
                // Absence is the absence of a cell. Encoding it would make "nobody wrote this" and "this
                // was erased" the same stored fact, which is the invention the value domain exists to stop.
                return Err(Error::new(
                    Kind::ValueUnencodable,
                    crate::diagnostic::Loc::Whole,
                    site,
                    "absence is not a stored value: the store writes a removal record instead",
                ));
            }
        }
        Ok(())
    }
}

/// A cursor over encoded bytes. Every read is bounded by what is actually there, so a damaged length never
/// becomes an out-of-range panic: it becomes `None`, which the caller reports as a corrupt record.
#[derive(Clone, Debug)]
pub struct Reader<'a> {
    src: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    pub fn new(src: &'a [u8]) -> Self {
        Reader { src, at: 0 }
    }

    pub fn remaining(&self) -> usize {
        self.src.len().saturating_sub(self.at)
    }

    /// What is left, without consuming it. A digest covers a *region* of bytes, so a reader must be able to
    /// look at the rest of a frame before it decides whether to believe the frame's own promise.
    pub fn remaining_bytes(&self) -> &'a [u8] {
        &self.src[self.at..]
    }

    pub fn is_empty(&self) -> bool {
        self.remaining() == 0
    }

    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(count)?;
        let slice = self.src.get(self.at..end)?;
        self.at = end;
        Some(slice)
    }

    pub fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }

    pub fn bool(&mut self) -> Option<bool> {
        match self.u8()? {
            0 => Some(false),
            1 => Some(true),
            // A flag that is neither is damage, not a truthy value.
            _ => None,
        }
    }

    pub fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    pub fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }

    pub fn i64(&mut self) -> Option<i64> {
        Some(i64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }

    pub fn i128(&mut self) -> Option<i128> {
        Some(i128::from_le_bytes(self.take(16)?.try_into().ok()?))
    }

    /// A length prefix, refused when it claims more than the buffer holds. This is the check that turns a
    /// corrupted count into a refusal instead of an allocation attempt.
    pub fn len_prefix(&mut self) -> Option<usize> {
        let width = self.u32()? as usize;
        if width > self.remaining() {
            return None;
        }
        Some(width)
    }

    pub fn blob(&mut self) -> Option<Vec<u8>> {
        let width = self.len_prefix()?;
        if width > MAX_BLOB {
            return None;
        }
        Some(self.take(width)?.to_vec())
    }

    pub fn text(&mut self) -> Option<String> {
        let raw = self.blob()?;
        String::from_utf8(raw).ok()
    }

    pub fn symbol(&mut self) -> Option<SymbolId> {
        Some(SymbolId(self.u64()?))
    }

    pub fn object(&mut self) -> Option<ObjId> {
        ObjId::from_bytes(self.take(ObjId::SIZE)?)
    }

    pub fn value(&mut self, depth: usize) -> Option<Value> {
        let tag = self.u8()?;
        Some(match tag {
            TAG_BOOL => Value::Bool(self.bool()?),
            TAG_INT => Value::Int(self.i64()?),
            TAG_DECIMAL => Value::Decimal(Decimal::new(self.i128()?, self.u8()?)),
            TAG_TEXT => Value::text(self.text()?),
            TAG_BYTES => Value::Bytes(self.blob()?.into()),
            TAG_DATE => Value::Date(Date(i32::try_from(self.i64()?).ok()?)),
            TAG_TIMESTAMP => Value::Timestamp(Timestamp::from_micros(self.i64()?)),
            TAG_ENUM => Value::Enum(self.text()?.into()),
            TAG_REF => Value::Ref(self.object()?),
            TAG_LIST => {
                if depth >= MAX_DEPTH {
                    return None;
                }
                let count = self.len_prefix()?;
                if count > MAX_ITEMS {
                    return None;
                }
                let mut items = Vec::with_capacity(count.min(1024));
                for _ in 0..count {
                    items.push(self.value(depth + 1)?);
                }
                Value::List(items.into())
            }
            _ => return None,
        })
    }
}

fn too_large(site: &'static str, what: &str, given: usize, limit: usize) -> Error {
    Error::new(
        Kind::RecordTooLarge,
        crate::diagnostic::Loc::Whole,
        site,
        format!("{what} runs to {given}, and this format carries at most {limit}"),
    )
}

/// The whole encoding of one value, for callers that are not building a larger record.
pub fn write_value(value: &Value, site: &'static str) -> Result<Vec<u8>, Error> {
    let mut writer = Writer::new();
    writer.value(value, 0, site)?;
    Ok(writer.take())
}

/// Decodes one value and requires that nothing is left over. A trailing byte means the record was written
/// against a different format than the one reading it, which must not be answered with a partial value.
pub fn read_value(bytes: &[u8]) -> Option<Value> {
    let mut reader = Reader::new(bytes);
    let value = reader.value(0)?;
    reader.is_empty().then_some(value)
}

/// The IEEE CRC-32 of a buffer, used to frame records.
///
/// Written as the bitwise loop rather than a 256-entry table: the substrate's job is to notice a torn or
/// damaged write, and at these record sizes the table would trade a few instructions for global state that
/// has to be initialized correctly on every platform.
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let low = crc & 1;
            crc >>= 1;
            if low == 1 {
                crc ^= 0xEDB8_8320;
            }
        }
    }
    !crc
}

/// A 64-bit digest over arbitrary bytes, used for transaction and snapshot integrity.
///
/// This is FNV-1a, the same construction [`crate::identity`] uses for concept identity, and it is a
/// separate function on purpose: a *digest of bytes* and an *identity of a declaration* are different
/// promises, and sharing one type between them would let a stored digest be mistaken for a symbol.
pub fn fingerprint(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::fingerprint as symbol;

    fn round_trips(value: Value) {
        let bytes = write_value(&value, "test").expect("the value is encodable");
        let back = read_value(&bytes).expect("the bytes decode");
        assert_eq!(
            back, value,
            "a value must come back identical, not merely equal-looking"
        );
        assert_eq!(
            bytes,
            write_value(&back, "test").expect("re-encoding works"),
            "the encoding is canonical: decoding then encoding again gives the same bytes"
        );
    }

    #[test]
    fn every_value_variant_survives_the_round_trip_exactly() {
        round_trips(Value::Bool(false));
        round_trips(Value::Bool(true));
        round_trips(Value::Int(i64::MIN));
        round_trips(Value::Int(i64::MAX));
        round_trips(Value::decimal(1250, 2));
        // Scale is part of the fact: 12.50 and 12.5 are different decimals, and a format that lost the
        // trailing zero would silently change a price.
        let scaled = write_value(&Value::decimal(1250, 2), "test").unwrap();
        assert_eq!(
            read_value(&scaled),
            Some(Value::decimal(1250, 2)),
            "mantissa and scale are both carried"
        );
        assert_ne!(
            write_value(&Value::decimal(125, 1), "test").unwrap(),
            scaled
        );
        round_trips(Value::text("MUG-1"));
        round_trips(Value::text("₹ rupees — not ascii"));
        round_trips(Value::text(""));
        round_trips(Value::Bytes(vec![0u8, 255, 7].into()));
        round_trips(Value::Date(Date(20_400)));
        round_trips(Value::Timestamp(Timestamp::from_micros(
            -1_700_000_000_000_000,
        )));
        round_trips(Value::Enum("listed".into()));
        round_trips(Value::Ref(ObjId::new(symbol("shop.unit.product"), 7)));
        round_trips(Value::List(
            vec![Value::Int(1), Value::text("two"), Value::Bool(true)].into(),
        ));
        // Absence hidden inside a list is still absence: the refusal has to reach into a nested value.
        let smuggled = Value::List(vec![Value::Int(1), Value::Missing].into());
        let error =
            write_value(&smuggled, "test").expect_err("a list may not carry a missing item");
        assert_eq!(error.kind, Kind::ValueUnencodable);
    }

    #[test]
    fn absence_refuses_to_be_stored() {
        let error = write_value(&Value::Missing, "test").expect_err("missing is not a fact");
        assert_eq!(error.kind, Kind::ValueUnencodable);
        assert!(error.detail.contains("absence"), "{error}");
    }

    #[test]
    fn nesting_past_the_formats_depth_is_refused_on_both_sides() {
        // The limit means the same thing on each side of the format: `MAX_DEPTH` lists deep is carried, one
        // more is refused. A reader and a writer that disagreed would let a value be written that could never
        // be read back, which is a store damaged by its own success.
        let nest = |levels: usize| {
            let mut value = Value::Int(1);
            for _ in 0..levels {
                value = Value::List(vec![value].into());
            }
            value
        };
        round_trips(nest(MAX_DEPTH));

        let error = write_value(&nest(MAX_DEPTH + 1), "test").expect_err("the writer counts depth");
        assert_eq!(error.kind, Kind::ValueUnencodable);

        // The decoder cannot be talked into recursion by a buffer that was written by something else.
        let crafted = |lists: usize| {
            let mut bytes = Vec::new();
            for _ in 0..lists {
                bytes.push(TAG_LIST);
                bytes.extend_from_slice(&1u32.to_le_bytes());
            }
            bytes.push(TAG_INT);
            bytes.extend_from_slice(&1i64.to_le_bytes());
            bytes
        };
        assert_eq!(
            read_value(&crafted(MAX_DEPTH)),
            Some(nest(MAX_DEPTH)),
            "the boundary is the same one the writer stops at"
        );
        assert_eq!(
            read_value(&crafted(MAX_DEPTH + 1)),
            None,
            "depth is enforced while reading"
        );
    }

    #[test]
    fn a_damaged_length_prefix_is_a_refusal_and_never_an_allocation() {
        // The classic substrate bug: a length read from a corrupted buffer is trusted, and the reader asks
        // for four gigabytes. Here the declared length is checked against what is present first.
        let mut bytes = vec![TAG_TEXT];
        bytes.extend_from_slice(&0xFFFF_FFF0u32.to_le_bytes());
        bytes.extend_from_slice(b"short");
        assert_eq!(read_value(&bytes), None);
    }

    #[test]
    fn trailing_bytes_are_not_a_value() {
        let mut bytes = write_value(&Value::Int(3), "test").unwrap();
        bytes.push(0);
        assert_eq!(
            read_value(&bytes),
            None,
            "a record must decode completely or not at all"
        );
    }

    #[test]
    fn an_unknown_tag_and_a_half_written_flag_are_corruption() {
        assert_eq!(read_value(&[99, 1]), None);
        assert_eq!(read_value(&[TAG_BOOL, 2]), None);
        assert_eq!(read_value(&[]), None);
    }

    #[test]
    fn the_crc32_matches_the_reference_check_value() {
        // The published CRC-32/ISO-HDLC check value for "123456789". Pinning it is the only way to know the
        // loop above implements the checksum everyone else calls CRC-32 rather than a private variant.
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(&[]), 0);
        assert_ne!(crc32(b"a"), crc32(b"b"));
    }

    #[test]
    fn the_digest_is_stable_and_changes_with_every_byte() {
        assert_eq!(fingerprint(b"journal"), fingerprint(b"journal"));
        assert_ne!(fingerprint(b"journal"), fingerprint(b"journel"));
        assert_eq!(fingerprint(&[]), 0xcbf2_9ce4_8422_2325);
    }

    #[test]
    fn fixed_width_fields_do_not_depend_on_the_host_word_size() {
        // Two bytes written here must mean the same thing on the machine that reads the journal back.
        let mut writer = Writer::new();
        writer.u32(0x1234_5678);
        writer.u64(0x0102_0304_0506_0708);
        assert_eq!(
            writer.bytes(),
            [
                0x78, 0x56, 0x34, 0x12, 0x08, 0x07, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01
            ]
        );
    }
}
