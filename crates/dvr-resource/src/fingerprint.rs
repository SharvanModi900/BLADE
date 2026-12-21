//! Content fingerprints for deduplication and change detection.
//!
//! Two jobs, one value: a [`ContentFingerprint`] identifies *what the bytes are*, so an identical asset
//! registered twice can share one realization (deduplication), and so a resource whose bytes changed can be
//! shown to have changed (versioning). Filenames are never identity — two different files routinely share a
//! name, and the same file reached by two paths is one asset — and a hash is never proof: every consumer of a
//! fingerprint hit re-checks the actual bytes ([`crate::dedup`]), because a 64-bit hash on attacker-chosen
//! assets can collide.
//!
//! The hash itself is the same FNV-1a accumulation plus splitmix-style finalisation the Milestone-5 render
//! cache uses, so both halves of the engine distribute collisions the same way and the algorithm stays
//! dependency-free and reproducible across platforms (no `DefaultHasher`, whose output is explicitly not
//! stable between Rust versions).

use std::fmt;

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// A 64-bit hash over an asset's content.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ContentFingerprint(pub u64);

impl ContentFingerprint {
    /// The fingerprint of a raw byte blob (a font's source bytes, an encoded file).
    pub fn of_bytes(bytes: &[u8]) -> Self {
        let mut h = FNV_OFFSET;
        // Length first, in full: a prefix of another asset must not share its fingerprint.
        for b in (bytes.len() as u64).to_le_bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(FNV_PRIME);
        }
        for &b in bytes {
            h ^= b as u64;
            h = h.wrapping_mul(FNV_PRIME);
        }
        ContentFingerprint(finalise(h))
    }

    /// The fingerprint of decoded image pixels, including their extent: identical pixel bytes at a different
    /// width/height are a different asset (row stride is part of what the GPU upload consumes).
    pub fn of_pixels(width: u32, height: u32, pixels: &[u8]) -> Self {
        let mut h = FNV_OFFSET;
        for word in [width as u64, height as u64, pixels.len() as u64] {
            for b in word.to_le_bytes() {
                h ^= b as u64;
                h = h.wrapping_mul(FNV_PRIME);
            }
        }
        for &b in pixels {
            h ^= b as u64;
            h = h.wrapping_mul(FNV_PRIME);
        }
        ContentFingerprint(finalise(h))
    }

    /// Whether this is the unset sentinel (`0`), which no real fingerprint ever equals because
    /// [`finalise`] runs on every constructor. Entries carry `Option<ContentFingerprint>`; this is for the
    /// plain-value cases a caller may have zeroed.
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }
}

/// Splitmix-style finalisation: FNV-1a alone leaves weak high bits for short, structured inputs.
fn finalise(mut x: u64) -> u64 {
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

impl fmt::Debug for ContentFingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Content({:016x})", self.0)
    }
}

impl fmt::Display for ContentFingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:016x}", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_bytes_fingerprint_equal() {
        let a = b"png-bytes".to_vec();
        let b = b"png-bytes".to_vec();
        assert_eq!(
            ContentFingerprint::of_bytes(&a),
            ContentFingerprint::of_bytes(&b)
        );
    }

    #[test]
    fn one_byte_difference_changes_the_fingerprint() {
        let a = ContentFingerprint::of_pixels(2, 2, &[0, 1, 2, 3, 4, 5, 6, 7]);
        let b = ContentFingerprint::of_pixels(2, 2, &[0, 1, 2, 3, 4, 5, 6, 8]);
        assert_ne!(a, b);
    }

    #[test]
    fn extent_is_part_of_image_identity() {
        // Same 16 bytes, arranged differently: a 4x2 and a 2x4 image are different assets.
        let bytes = [7u8; 16];
        let wide = ContentFingerprint::of_pixels(4, 2, &bytes);
        let tall = ContentFingerprint::of_pixels(2, 4, &bytes);
        assert_ne!(wide, tall);
    }

    #[test]
    fn a_prefix_does_not_collide_with_its_extension() {
        let short = ContentFingerprint::of_bytes(b"abc");
        let long = ContentFingerprint::of_bytes(b"abcd");
        assert_ne!(short, long);
    }

    #[test]
    fn empty_input_is_still_a_usable_value() {
        let e = ContentFingerprint::of_bytes(&[]);
        // Finalisation of the FNV offset basis is non-zero, so "no content" stays distinguishable.
        assert!(!e.is_empty());
        assert_eq!(e, ContentFingerprint::of_bytes(&[]));
    }

    #[test]
    fn fingerprints_format_as_hex() {
        let f = ContentFingerprint(0xdead_beef);
        assert_eq!(format!("{f}"), "00000000deadbeef");
        assert_eq!(format!("{f:?}"), "Content(00000000deadbeef)");
    }
}
