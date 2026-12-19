//! Colour in the DVR runtime.
//!
//! A [`Color`] is always four `f32` channels in the range `0.0..=1.0`, stored non-premultiplied (the alpha
//! is a coverage factor, the rgb channels are the colour itself). This is the vocabulary a paint layer
//! wants: it composes, interpolates and premultiplies predictably. Byte conversion and the sRGB/linear
//! conversion that a GPU blend stage needs live here so no downstream crate re-invents them.

/// An RGBA colour with `f32` channels normalised to `0.0..=1.0`, non-premultiplied.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    pub const TRANSPARENT: Color = Color::rgba(0.0, 0.0, 0.0, 0.0);
    pub const BLACK: Color = Color::rgba(0.0, 0.0, 0.0, 1.0);
    pub const WHITE: Color = Color::rgba(1.0, 1.0, 1.0, 1.0);

    /// Build from float channels. Callers are expected to pass values already in `0.0..=1.0`; [`Color::clamp`]
    /// is available when a computation may overshoot.
    pub const fn rgba(r: f32, g: f32, b: f32, a: f32) -> Self {
        Color { r, g, b, a }
    }

    /// Opaque colour from float channels.
    pub const fn rgb(r: f32, g: f32, b: f32) -> Self {
        Color { r, g, b, a: 1.0 }
    }

    /// Opaque colour from 8-bit channels.
    pub const fn rgb8(r: u8, g: u8, b: u8) -> Self {
        Color {
            r: r as f32 / 255.0,
            g: g as f32 / 255.0,
            b: b as f32 / 255.0,
            a: 1.0,
        }
    }

    /// Colour from 8-bit channels including alpha.
    pub const fn rgba8(r: u8, g: u8, b: u8, a: u8) -> Self {
        Color {
            r: r as f32 / 255.0,
            g: g as f32 / 255.0,
            b: b as f32 / 255.0,
            a: a as f32 / 255.0,
        }
    }

    /// Parse a hexadecimal colour: `#RGB`, `#RGBA`, `#RRGGBB` or `#RRGGBBAA`, with or without the leading
    /// `#`. Short forms are expanded by repeating each nibble, so `#f80` becomes `#ff8800`.
    ///
    /// Returns `None` for a malformed length or a non-hex digit rather than panicking on untrusted input.
    pub fn hex(text: &str) -> Option<Color> {
        let text = text.strip_prefix('#').unwrap_or(text);
        let bytes = text.as_bytes();
        let nibble = |c: u8| -> Option<u32> {
            match c {
                b'0'..=b'9' => Some((c - b'0') as u32),
                b'a'..=b'f' => Some((c - b'a' + 10) as u32),
                b'A'..=b'F' => Some((c - b'A' + 10) as u32),
                _ => None,
            }
        };
        match bytes.len() {
            3 | 4 => {
                let digits: Option<Vec<u32>> = bytes.iter().map(|&c| nibble(c)).collect();
                let d = digits?;
                let expand = |v: u32| (v * 17) as u8; // 0x0N -> 0xNN
                let a = if d.len() == 4 { expand(d[3]) } else { 255 };
                Some(Color::rgba8(expand(d[0]), expand(d[1]), expand(d[2]), a))
            }
            6 | 8 => {
                let digits: Option<Vec<u32>> = bytes.iter().map(|&c| nibble(c)).collect();
                let d = digits?;
                let byte = |i: usize| ((d[i] << 4) | d[i + 1]) as u8;
                let a = if d.len() == 8 { byte(6) } else { 255 };
                Some(Color::rgba8(byte(0), byte(2), byte(4), a))
            }
            _ => None,
        }
    }

    /// Every channel folded into `0.0..=1.0`. Useful after interpolation or arithmetic that can overshoot.
    pub fn clamp(self) -> Color {
        Color {
            r: self.r.clamp(0.0, 1.0),
            g: self.g.clamp(0.0, 1.0),
            b: self.b.clamp(0.0, 1.0),
            a: self.a.clamp(0.0, 1.0),
        }
    }

    /// The colour as 8-bit RGBA bytes, with each channel clamped before quantisation.
    pub fn to_rgba8(self) -> [u8; 4] {
        let c = self.clamp();
        let q = |v: f32| (v * 255.0).round() as u8;
        [q(c.r), q(c.g), q(c.b), q(c.a)]
    }

    /// The colour as 8-bit RGB bytes, discarding alpha.
    pub fn to_rgb8(self) -> [u8; 3] {
        let c = self.clamp();
        let q = |v: f32| (v * 255.0).round() as u8;
        [q(c.r), q(c.g), q(c.b)]
    }

    /// Multiply rgb by alpha, the form most GPU blend stages expect for source-over compositing.
    pub fn premultiply(self) -> Color {
        Color {
            r: self.r * self.a,
            g: self.g * self.a,
            b: self.b * self.a,
            a: self.a,
        }
    }

    /// Undo [`Color::premultiply`]. Fully transparent colours return fully transparent (the rgb is
    /// unrecoverable, so it is left as-is rather than divided by zero).
    pub fn unmultiply(self) -> Color {
        if self.a == 0.0 {
            self
        } else {
            Color {
                r: self.r / self.a,
                g: self.g / self.a,
                b: self.b / self.a,
                a: self.a,
            }
        }
    }

    /// Linear → sRGB transfer, applied to rgb only; alpha is carried through. Feed the result to an
    /// sRGB-format texture or a display that expects gamma-encoded values.
    pub fn to_srgb(self) -> Color {
        let f = |c: f32| {
            if c <= 0.0031308 {
                c * 12.92
            } else {
                1.055 * c.powf(1.0 / 2.4) - 0.055
            }
        };
        Color {
            r: f(self.r),
            g: f(self.g),
            b: f(self.b),
            a: self.a,
        }
    }

    /// sRGB → linear transfer, applied to rgb only. The inverse of [`Color::to_srgb`]; run on authored
    /// colours before arithmetic (interpolation, blur) so the maths happens in light-linear space.
    pub fn to_linear(self) -> Color {
        let f = |c: f32| {
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        Color {
            r: f(self.r),
            g: f(self.g),
            b: f(self.b),
            a: self.a,
        }
    }
}

impl Default for Color {
    fn default() -> Self {
        Color::TRANSPARENT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_round_trip_is_lossless_at_the_extremes() {
        for v in [0u8, 1, 127, 128, 255] {
            let c = Color::rgb8(v, v, v);
            assert_eq!(c.to_rgb8(), [v, v, v]);
        }
    }

    #[test]
    fn hex_parses_every_short_and_long_form() {
        assert_eq!(Color::hex("#ff0000"), Some(Color::rgb8(255, 0, 0)));
        assert_eq!(Color::hex("ff0000"), Some(Color::rgb8(255, 0, 0)));
        assert_eq!(Color::hex("#f00"), Some(Color::rgb8(255, 0, 0)));
        assert_eq!(Color::hex("#808080"), Some(Color::rgb8(128, 128, 128)));
        // Short alpha repeats its nibble: #0008 -> a = 0x88 = 136.
        assert_eq!(Color::hex("#0008"), Some(Color::rgba8(0, 0, 0, 136)));
        assert_eq!(
            Color::hex("#11223344"),
            Some(Color::rgba8(0x11, 0x22, 0x33, 0x44))
        );
        assert_eq!(Color::hex("#ABC"), Some(Color::rgb8(0xAA, 0xBB, 0xCC)));
    }

    #[test]
    fn hex_rejects_malformed_input() {
        assert_eq!(Color::hex(""), None);
        assert_eq!(Color::hex("#12345"), None);
        assert_eq!(Color::hex("#gggggg"), None);
        assert_eq!(Color::hex("#1234567"), None);
    }

    #[test]
    fn premultiply_then_unmultiply_returns_the_original() {
        let c = Color::rgba(0.2, 0.4, 0.6, 0.5);
        let back = c.premultiply().unmultiply();
        assert!((back.r - c.r).abs() < 1e-6);
        assert!((back.g - c.g).abs() < 1e-6);
        assert!((back.b - c.b).abs() < 1e-6);
        // Transparent stays transparent rather than dividing by zero.
        let t = Color::rgba(0.3, 0.3, 0.3, 0.0).premultiply().unmultiply();
        assert_eq!(t.a, 0.0);
    }

    #[test]
    fn clamp_and_quantise_bounds() {
        let over = Color::rgba(1.5, -0.2, 0.5, 2.0).clamp();
        assert_eq!(over, Color::rgba(1.0, 0.0, 0.5, 1.0));
        assert_eq!(over.to_rgba8(), [255, 0, 128, 255]);
    }

    #[test]
    fn srgb_linear_round_trip() {
        let c = Color::rgb(0.5, 0.25, 0.75);
        let back = c.to_linear().to_srgb();
        assert!((back.r - c.r).abs() < 1e-4);
        assert!((back.g - c.g).abs() < 1e-4);
        assert!((back.b - c.b).abs() < 1e-4);
        // Endpoints are exact and the transfer is monotonic increasing.
        assert_eq!(Color::BLACK.to_linear(), Color::BLACK);
        assert!(Color::rgb(0.2, 0.0, 0.0).to_linear().r < Color::rgb(0.4, 0.0, 0.0).to_linear().r);
    }
}
