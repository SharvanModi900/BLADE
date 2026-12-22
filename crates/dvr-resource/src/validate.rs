//! Treating every asset as untrusted input.
//!
//! An asset's bytes arrive from a file, from an archive, or from an application that itself got them from a
//! user. Milestone 6's job is that DVR survives all of them: an image must never be able to ask for an
//! allocation the runtime cannot refuse, and the refusal must happen **before** the decoder is handed the
//! data rather than after it has already reserved memory.
//!
//! Two ordering rules make that real:
//! * The encoded blob's length is checked first (a 4 GB file is rejected without opening it), then the
//!   *declared* dimensions are read out of the container header — which `image` can do without decoding — and
//!   only then is the pixel decode allowed to start. A header claiming 60 000×60 000 is therefore rejected
//!   while the file is still 200 bytes of header.
//! * Every size is computed with checked arithmetic (`width × height × 4` must not wrap), so a hostile extent
//!   cannot sneak past a limit by overflowing it.
//!
//! The decoder's own [`image::Limits`] is applied on top of ours rather than instead of ours: it caps the
//! decoder's internal allocations, while [`AssetLimits`] is what DVR reports to the application and what the
//! CPU budget is compared against.

use std::io::Cursor;

use crate::error::{ResourceError, ResourceResult};
use crate::fingerprint::ContentFingerprint;

/// The image containers DVR decodes. Extended only when a format is justified (Milestone 6 non-goal: no
/// transcoding, no video, no streaming).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ImageFormat {
    Png,
    Jpeg,
}

impl ImageFormat {
    /// The accepted formats' magic signatures.
    ///
    /// Checked here rather than left to `image`'s format guessing because DVR needs to answer a stricter
    /// question than "can something decode these bytes": an asset registered as a PNG must *be* a PNG, so a
    /// blob with a mismatched extension fails as malformed instead of being decoded as whatever it turns out
    /// to be.
    pub fn detect(bytes: &[u8]) -> Option<ImageFormat> {
        const PNG: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        if bytes.starts_with(&PNG) {
            return Some(ImageFormat::Png);
        }
        // JPEG starts with SOI (0xFFD8); the trailing marker is not required to be present in a truncated file.
        if bytes.starts_with(&[0xff, 0xd8]) {
            return Some(ImageFormat::Jpeg);
        }
        None
    }

    pub const fn name(self) -> &'static str {
        match self {
            ImageFormat::Png => "png",
            ImageFormat::Jpeg => "jpeg",
        }
    }

    fn to_image(self) -> image::ImageFormat {
        match self {
            ImageFormat::Png => image::ImageFormat::Png,
            ImageFormat::Jpeg => image::ImageFormat::Jpeg,
        }
    }
}

/// Ceilings applied to every asset before it is admitted to the CPU asset store.
///
/// The defaults are generous for an application and hostile-asset-proof: 16 Mi pixels (64 MiB RGBA) is larger
/// than any UI asset in the existing demos, while still being far below what a 60 000×60 000 PNG header would
/// happily ask the decoder to reserve.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AssetLimits {
    /// Largest encoded blob accepted (a file-size guard, checked before any parsing).
    pub max_encoded_bytes: usize,
    /// Largest single extent (width or height).
    pub max_dimension: u32,
    /// Largest `width × height` product.
    pub max_pixels: u64,
    /// Largest decoded pixel buffer (RGBA8 bytes).
    pub max_decoded_bytes: u64,
    /// Largest font blob accepted.
    pub max_font_bytes: usize,
}

impl Default for AssetLimits {
    fn default() -> Self {
        AssetLimits {
            max_encoded_bytes: 64 * 1024 * 1024,
            max_dimension: 16_384,
            max_pixels: 16 * 1024 * 1024,
            max_decoded_bytes: 64 * 1024 * 1024,
            max_font_bytes: 32 * 1024 * 1024,
        }
    }
}

impl AssetLimits {
    /// Limits that accept anything the decoders accept. Only for tests that deliberately feed huge input; a
    /// frame loop should never use it.
    pub const UNLIMITED: AssetLimits = AssetLimits {
        max_encoded_bytes: usize::MAX,
        max_dimension: u32::MAX,
        max_pixels: u64::MAX,
        max_decoded_bytes: u64::MAX,
        max_font_bytes: usize::MAX,
    };

    fn image_limits(&self) -> image::Limits {
        // `image::Limits` is `#[non_exhaustive]`, so it is built from its own constructor and field-assigned
        // rather than with a struct literal.
        let mut l = image::Limits::no_limits();
        l.max_image_width = Some(self.max_dimension);
        l.max_image_height = Some(self.max_dimension);
        l.max_alloc = Some(self.max_decoded_bytes);
        l
    }
}

/// A decoded, validated RGBA8 image with tightly packed rows.
///
/// This is the CPU-side asset `dvr-render` uploads: `pixels.len()` is exactly `width × height × 4`, which is
/// what makes a texture's row padding computable ([`DecodedImage::gpu_bytes`]) instead of guessable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl DecodedImage {
    /// Construct from already-known bytes, re-checking the invariants a caller could otherwise get wrong
    /// (zero extent, a buffer that does not match its extent, an extent that overflows).
    pub fn new(width: u32, height: u32, pixels: Vec<u8>) -> ResourceResult<Self> {
        let need = pixel_bytes(width, height)?;
        if width == 0 || height == 0 {
            return Err(ResourceError::Invalid(format!(
                "image extent {width}x{height} is empty"
            )));
        }
        if pixels.len() as u64 != need {
            return Err(ResourceError::Invalid(format!(
                "image buffer is {} bytes, {width}x{height} RGBA needs {need}",
                pixels.len()
            )));
        }
        Ok(DecodedImage {
            width,
            height,
            pixels,
        })
    }

    /// Retained CPU bytes (the logical buffer length).
    pub fn byte_len(&self) -> u64 {
        self.pixels.len() as u64
    }

    /// What the allocator actually holds for these pixels, which is what the CPU budget must charge — it can
    /// exceed [`DecodedImage::byte_len`] when a decoder reserved room it did not fill.
    pub fn alloc_bytes(&self) -> u64 {
        self.pixels.capacity() as u64
    }

    /// `wgpu` requires a buffer→texture copy's rows to be 256-byte aligned, so that padded extent — not the
    /// tight one — is what a device allocation costs. An *estimate* of texture memory: it counts the mip-0
    /// image of an 8-bit-per-channel RGBA format and no driver overhead.
    pub fn gpu_bytes(&self) -> u64 {
        let row = (self.width as u64 * 4).div_ceil(256) * 256;
        row * self.height as u64
    }

    /// Content identity, including the extent: the same bytes at a different width are a different asset.
    pub fn fingerprint(&self) -> ContentFingerprint {
        ContentFingerprint::of_pixels(self.width, self.height, &self.pixels)
    }
}

/// `width × height × 4` with the overflow the decoders must not be trusted to have checked.
fn pixel_bytes(width: u32, height: u32) -> ResourceResult<u64> {
    let w = width as u64;
    let h = height as u64;
    w.checked_mul(h)
        .and_then(|p| p.checked_mul(4))
        .ok_or_else(|| ResourceError::Invalid(format!("{width}x{height} RGBA overflows")))
}

/// Decode an image, enforcing every ceiling *before* the pixel decode begins.
///
/// `limits` is consulted for the encoded length, the declared extent and the decoded size; the format is
/// sniffed from the signature so a mislabelled or unsupported container is reported as malformed.
pub fn decode_image(bytes: &[u8], limits: &AssetLimits) -> ResourceResult<DecodedImage> {
    let format = check_encoded(bytes, limits)?;
    let (width, height) = read_dimensions(bytes, format, limits)?;

    let mut reader = image::ImageReader::with_format(Cursor::new(bytes), format.to_image());
    // The decoder's own allocation ceiling, applied on top of DVR's checks below.
    reader.limits(limits.image_limits());
    let img = reader
        .decode()
        .map_err(|e| ResourceError::Malformed {
            kind: crate::state::ResourceKind::Image,
            reason: e.to_string(),
        })?
        .to_rgba8();
    let (dw, dh) = (img.width(), img.height());
    if (dw, dh) != (width, height) {
        return Err(ResourceError::Malformed {
            kind: crate::state::ResourceKind::Image,
            reason: format!("header said {width}x{height}, decoder produced {dw}x{dh}"),
        });
    }
    let pixels = img.into_raw();
    let decoded = DecodedImage::new(width, height, pixels)?;
    if decoded.byte_len() > limits.max_decoded_bytes {
        return Err(ResourceError::TooLarge {
            what: "decoded image",
            value: decoded.byte_len(),
            max: limits.max_decoded_bytes,
        });
    }
    Ok(decoded)
}

/// The length/signature half of validation, exposed separately so a caller that only wants to know whether a
/// blob is admissible does not pay for a decode.
pub fn check_encoded(bytes: &[u8], limits: &AssetLimits) -> ResourceResult<ImageFormat> {
    if bytes.is_empty() {
        return Err(ResourceError::Malformed {
            kind: crate::state::ResourceKind::Image,
            reason: "empty asset".into(),
        });
    }
    if bytes.len() > limits.max_encoded_bytes {
        return Err(ResourceError::TooLarge {
            what: "encoded image",
            value: bytes.len() as u64,
            max: limits.max_encoded_bytes as u64,
        });
    }
    ImageFormat::detect(bytes).ok_or_else(|| ResourceError::Malformed {
        kind: crate::state::ResourceKind::Image,
        reason: "not a PNG or JPEG signature".into(),
    })
}

/// Read the extent out of the container header without decoding pixels, then apply the extent ceilings.
fn read_dimensions(
    bytes: &[u8],
    format: ImageFormat,
    limits: &AssetLimits,
) -> ResourceResult<(u32, u32)> {
    let (width, height) = image::ImageReader::with_format(Cursor::new(bytes), format.to_image())
        .into_dimensions()
        .map_err(|e| ResourceError::Malformed {
            kind: crate::state::ResourceKind::Image,
            reason: format!("header: {e}"),
        })?;
    check_dimensions(width, height, limits)?;
    Ok((width, height))
}

/// Dimension and pixel-count validation, shared by the header path and by any caller that already knows the
/// extent (an in-memory RGBA buffer handed straight to the store).
pub fn check_dimensions(width: u32, height: u32, limits: &AssetLimits) -> ResourceResult<()> {
    for (what, value) in [("width", width), ("height", height)] {
        if value == 0 {
            return Err(ResourceError::Invalid(format!("image {what} is zero")));
        }
        if value > limits.max_dimension {
            return Err(ResourceError::TooLarge {
                what: "image dimension",
                value: value as u64,
                max: limits.max_dimension as u64,
            });
        }
    }
    let pixels = (width as u64)
        .checked_mul(height as u64)
        .ok_or_else(|| ResourceError::Invalid(format!("{width}x{height} pixel count overflows")))?;
    if pixels > limits.max_pixels {
        return Err(ResourceError::TooLarge {
            what: "image pixels",
            value: pixels,
            max: limits.max_pixels,
        });
    }
    // And the resulting RGBA buffer must fit the decoded-byte ceiling: this is the check that stops a
    // 16 384x16 384 image (268 Mp, 1 GiB) from being admitted by the pixel limit alone.
    let bytes = pixel_bytes(width, height)?;
    if bytes > limits.max_decoded_bytes {
        return Err(ResourceError::TooLarge {
            what: "decoded image",
            value: bytes,
            max: limits.max_decoded_bytes,
        });
    }
    Ok(())
}

/// Validate font bytes without rasterising anything.
///
/// `fontdue` parses sfnt-based fonts only (TrueType and OpenType), so the check is the sfnt version tag plus a
/// length floor: enough to reject an empty file, a renamed image, or a blob truncated before its first table
/// directory, without duplicating the font parser. WOFF/WOFF2 are reported as unsupported rather than
/// silently accepted, because they need decompression DVR does not have.
pub fn check_font(bytes: &[u8], limits: &AssetLimits) -> ResourceResult<()> {
    if bytes.len() > limits.max_font_bytes {
        return Err(ResourceError::TooLarge {
            what: "font",
            value: bytes.len() as u64,
            max: limits.max_font_bytes as u64,
        });
    }
    // 12 bytes is the sfnt header: version, numTables, searchRange, rangeShift.
    if bytes.len() < 12 {
        return Err(ResourceError::Malformed {
            kind: crate::state::ResourceKind::Font,
            reason: "shorter than an sfnt header".into(),
        });
    }
    let tag: [u8; 4] = bytes[..4].try_into().expect("length checked above");
    // sfnt version tags: 1.0 (TrueType), OTTO (OpenType/CFF), true (Apple), ttcf (collection).
    const SFNT: [[u8; 4]; 4] = [[0x00, 0x01, 0x00, 0x00], *b"OTTO", *b"true", *b"ttcf"];
    const WOFF: [[u8; 4]; 2] = [*b"wOFF", *b"wOF2"];
    if !SFNT.contains(&tag) {
        return Err(ResourceError::Malformed {
            kind: crate::state::ResourceKind::Font,
            reason: if WOFF.contains(&tag) {
                "WOFF fonts are not supported"
            } else {
                "not a TrueType/OpenType sfnt"
            }
            .into(),
        });
    }
    Ok(())
}

/// The kind an asset blob is valid for, if it is valid for any (`None` means "reject, do not even register").
pub fn kind_of(bytes: &[u8], limits: &AssetLimits) -> Option<crate::state::ResourceKind> {
    use crate::state::ResourceKind;
    if ImageFormat::detect(bytes).is_some() {
        return Some(ResourceKind::Image);
    }
    if check_font(bytes, limits).is_ok() {
        return Some(ResourceKind::Font);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::ResourceKind;

    /// A tiny PNG built with the same encoder the applications use, so the happy path tests the real decoder.
    fn png(w: u32, h: u32) -> Vec<u8> {
        let img = image::DynamicImage::new_rgba8(w, h);
        let mut out = Vec::new();
        img.write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    fn jpeg(w: u32, h: u32) -> Vec<u8> {
        let img = image::DynamicImage::new_rgb8(w, h);
        let mut out = Vec::new();
        img.write_to(&mut Cursor::new(&mut out), image::ImageFormat::Jpeg)
            .unwrap();
        out
    }

    #[test]
    fn signatures_are_recognised() {
        assert_eq!(ImageFormat::detect(&png(4, 4)), Some(ImageFormat::Png));
        assert_eq!(ImageFormat::detect(&jpeg(4, 4)), Some(ImageFormat::Jpeg));
        assert_eq!(ImageFormat::detect(b"GIF89a...."), None);
        assert_eq!(ImageFormat::detect(&[]), None);
    }

    #[test]
    fn valid_png_and_jpeg_decode_to_rgba() {
        let l = AssetLimits::default();
        let p = decode_image(&png(3, 2), &l).expect("a 3x2 PNG decodes");
        assert_eq!((p.width, p.height, p.pixels.len()), (3, 2, 24));
        let j = decode_image(&jpeg(8, 8), &l).expect("a JPEG decodes");
        assert_eq!((j.width, j.height, j.pixels.len()), (8, 8, 256));
    }

    #[test]
    fn corrupt_assets_fail_instead_of_panicking() {
        let l = AssetLimits::default();
        // Right magic, garbage body: a decoder error, not a crash.
        let mut truncated = png(8, 8);
        truncated.truncate(12);
        assert!(matches!(
            decode_image(&truncated, &l),
            Err(ResourceError::Malformed { .. })
        ));
        assert!(matches!(
            decode_image(b"not an image at all", &l),
            Err(ResourceError::Malformed { .. })
        ));
        assert!(matches!(
            decode_image(&[], &l),
            Err(ResourceError::Malformed { .. })
        ));
    }

    #[test]
    fn oversized_images_are_refused_before_decoding() {
        // The header is valid and over the ceiling; the limit must bite on the *declared* extent, so the
        // decoder is never handed a size it would reserve memory for.
        let huge = png(9, 9);
        let tight = AssetLimits {
            max_dimension: 4,
            ..AssetLimits::default()
        };
        let e = decode_image(&huge, &tight).unwrap_err();
        assert!(
            matches!(
                e,
                ResourceError::TooLarge {
                    what: "image dimension",
                    ..
                }
            ),
            "{e}"
        );
        // Pixel-count ceiling, with dimensions allowed: 9x9 = 81 px, past a 50-pixel budget.
        let by_pixels = AssetLimits {
            max_dimension: 4096,
            max_pixels: 50,
            ..AssetLimits::default()
        };
        assert!(matches!(
            decode_image(&huge, &by_pixels),
            Err(ResourceError::TooLarge {
                what: "image pixels",
                ..
            })
        ));
        // Decoded-byte ceiling: 81 px of RGBA is 324 bytes, which a 100-byte budget must refuse even though
        // the pixel limit (which defaults to 16 Mp) is satisfied.
        let by_bytes = AssetLimits {
            max_dimension: 4096,
            max_decoded_bytes: 100,
            ..AssetLimits::default()
        };
        assert!(matches!(
            decode_image(&huge, &by_bytes),
            Err(ResourceError::TooLarge {
                what: "decoded image",
                value: 324,
                max: 100
            })
        ));
    }

    #[test]
    fn encoded_length_is_capped() {
        let l = AssetLimits {
            max_encoded_bytes: 16,
            ..AssetLimits::default()
        };
        assert!(matches!(
            decode_image(&png(32, 32), &l),
            Err(ResourceError::TooLarge {
                what: "encoded image",
                ..
            })
        ));
    }

    #[test]
    fn zero_and_overflowing_extents_are_invalid() {
        let l = AssetLimits::default();
        assert!(DecodedImage::new(0, 4, vec![0; 0]).is_err());
        assert!(
            DecodedImage::new(2, 2, vec![0; 15]).is_err(),
            "short buffer"
        );
        assert!(DecodedImage::new(2, 2, vec![0; 16]).is_ok());
        assert!(
            check_dimensions(u32::MAX, u32::MAX, &AssetLimits::UNLIMITED).is_err(),
            "4 294 967 295^2 x 4 overflows u64 and must be refused, not wrapped"
        );
        assert!(l.max_pixels > 0);
    }

    #[test]
    fn gpu_estimate_counts_padded_rows() {
        // 3 px wide = 12 tight bytes, but a copy needs 256-byte rows.
        let p = DecodedImage::new(3, 2, vec![0u8; 24]).unwrap();
        assert_eq!(p.gpu_bytes(), 512);
        let wide = DecodedImage::new(64, 1, vec![0u8; 256]).unwrap();
        assert_eq!(
            wide.gpu_bytes(),
            256,
            "an exactly aligned row costs what it says"
        );
    }

    #[test]
    fn fingerprint_follows_content_and_extent() {
        let a = DecodedImage::new(2, 2, vec![1; 16]).unwrap().fingerprint();
        let b = DecodedImage::new(2, 2, vec![1; 16]).unwrap().fingerprint();
        let c = DecodedImage::new(2, 2, vec![2; 16]).unwrap().fingerprint();
        let d = DecodedImage::new(4, 1, vec![1; 16]).unwrap().fingerprint();
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_ne!(a, d, "same bytes, different extent is a different asset");
    }

    #[test]
    fn fonts_need_an_sfnt_header() {
        let l = AssetLimits::default();
        assert!(matches!(
            check_font(&[], &l),
            Err(ResourceError::Malformed { .. })
        ));
        assert!(matches!(
            check_font(b"ab", &l),
            Err(ResourceError::Malformed { .. })
        ));
        assert!(matches!(
            check_font(b"wOFFxxxxxxxx", &l),
            Err(ResourceError::Malformed { .. })
        ));
        // Any sfnt-shaped blob passes *this* check; `fontdue` remains the authority on whether it parses.
        assert!(check_font(&[0x00, 0x01, 0x00, 0x00, 0, 0, 0, 0, 0, 0, 0, 0], &l).is_ok());
        assert!(check_font(b"OTTO__________________", &l).is_ok());
        assert!(matches!(
            check_font(
                &[0u8; 64],
                &AssetLimits {
                    max_font_bytes: 8,
                    ..Default::default()
                }
            ),
            Err(ResourceError::TooLarge { what: "font", .. })
        ));
    }

    #[test]
    fn kind_dispatches_on_content() {
        let l = AssetLimits::default();
        assert_eq!(kind_of(&png(2, 2), &l), Some(ResourceKind::Image));
        assert_eq!(
            kind_of(&[0x00, 0x01, 0x00, 0x00, 0, 0, 0, 0, 0, 0, 0, 0], &l),
            Some(ResourceKind::Font)
        );
        assert_eq!(kind_of(b"hello world, plainly neither", &l), None);
    }
}
