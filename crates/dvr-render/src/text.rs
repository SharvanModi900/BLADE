//! Font rasterisation and the GPU glyph atlas.
//!
//! [fontdue] turns a font + size + codepoint into a grayscale coverage bitmap; those bitmaps are packed by
//! the [`crate::pack`] shelf packer into one texture, and each glyph becomes a textured quad sampling its
//! sub-rectangle. Only the CPU-side parts (packing, blitting a bitmap into the atlas, deriving UVs) are
//! unit-testable without a GPU, and they live as free functions here.
//!
//! ## Deliberate Milestone-1 limits (HarfBuzz extension point)
//!
//! Layout is a single horizontal run advanced by `advance_width`: **no** kerning, no complex-script
//! shaping, no bidi, no glyph-substitution. A real text engine inserts a shaper between "string" and "list
//! of glyph ids"; this module is that seam. Fonts are rasterised at a fixed pixel size and cached by
//! `(font, char, size)`.

use std::collections::HashMap;

use crate::pack::{ShelfPacker, Slot};

/// Identity of a rasterised glyph. Size is quantised to 1/64 px so distinct float sizes do not thrash the cache.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct GlyphKey {
    font: u32,
    ch: char,
    size_q: u32,
}

fn quantise_size(px: f32) -> u32 {
    (px.max(0.0) * 64.0).round() as u32
}

/// Where a glyph sits in the atlas, as a UV sub-rectangle `[u0, v0, du, dv]`.
pub(crate) fn slot_uv(slot: &Slot, atlas_w: u32, atlas_h: u32) -> [f32; 4] {
    [
        slot.x as f32 / atlas_w as f32,
        slot.y as f32 / atlas_h as f32,
        slot.width as f32 / atlas_w as f32,
        slot.height as f32 / atlas_h as f32,
    ]
}

/// Copy a `gw x gh` coverage bitmap into the atlas R8 buffer at `slot` (row-major, `atlas_w` stride).
///
/// The slot is guaranteed by the packer to fit, so no bounds check per pixel; the caller passes a coverage
/// slice of exactly `gw * gh` bytes (fontdue's output).
pub(crate) fn blit_coverage(
    cpu: &mut [u8],
    atlas_w: u32,
    slot: &Slot,
    gw: u32,
    gh: u32,
    coverage: &[u8],
) {
    debug_assert_eq!(coverage.len(), (gw * gh) as usize);
    for row in 0..gh {
        let dst_row = (slot.y + row) * atlas_w + slot.x;
        let src_row = row * gw;
        for col in 0..gw {
            cpu[(dst_row + col) as usize] = coverage[(src_row + col) as usize];
        }
    }
}

/// A rasterised, positioned glyph: its atlas UV plus the layout box relative to the text pen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Glyph {
    pub uv: [f32; 4],
    /// Ink box width/height in pixels.
    pub w: f32,
    pub h: f32,
    /// Offset of the ink box left/top from the pen position (top is above the baseline, positive up).
    pub left: f32,
    pub top: f32,
    /// How far the pen advances after this glyph.
    pub advance: f32,
}

/// A blank glyph (a space): no ink, but still advances the pen.
impl Glyph {
    fn blank(advance: f32) -> Glyph {
        Glyph {
            uv: [0.0; 4],
            w: 0.0,
            h: 0.0,
            left: 0.0,
            top: 0.0,
            advance,
        }
    }
}

/// The single glyph-atlas texture plus its CPU staging buffer and cache.
pub struct GlyphAtlas {
    width: u32,
    height: u32,
    packer: ShelfPacker,
    cpu: Vec<u8>,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    cache: HashMap<GlyphKey, Glyph>,
    dirty: bool,
}

impl GlyphAtlas {
    /// A fixed `width x height` R8 atlas. `width` should be a multiple of 256 so `upload`'s
    /// `bytes_per_row` meets wgpu's copy-alignment requirement without padding.
    pub fn new(device: &wgpu::Device, width: u32, height: u32) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("dvr.glyph_atlas"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        GlyphAtlas {
            width,
            height,
            packer: ShelfPacker::new(width, height, 2),
            cpu: vec![0u8; (width * height) as usize],
            texture,
            view,
            cache: HashMap::new(),
            dirty: true, // upload an empty atlas once so sampling never reads uninitialised memory.
        }
    }

    pub fn view(&self) -> &wgpu::TextureView {
        &self.view
    }

    /// The glyph for `ch` in `font` at `px`, rasterising and packing it on first use.
    ///
    /// Returns `None` only when the atlas is full for a glyph with ink; blanks (space) always succeed with a
    /// zero-ink glyph so a run never breaks on missing room.
    pub fn glyph(
        &mut self,
        font: &fontdue::Font,
        font_id: u32,
        ch: char,
        px: f32,
    ) -> Option<Glyph> {
        let key = GlyphKey {
            font: font_id,
            ch,
            size_q: quantise_size(px),
        };
        if let Some(g) = self.cache.get(&key) {
            return Some(*g);
        }
        let (m, coverage) = font.rasterize(ch, px);
        let gw = m.width as u32;
        let gh = m.height as u32;
        if gw == 0 || gh == 0 {
            let g = Glyph::blank(m.advance_width);
            self.cache.insert(key, g);
            return Some(g);
        }
        let slot = self.packer.alloc(gw, gh)?;
        blit_coverage(&mut self.cpu, self.width, &slot, gw, gh, &coverage);
        self.dirty = true;
        // fontdue reports the ink box via `xmin`/`ymin` (y up from the baseline). `left` is the left side
        // bearing; `top` is the distance from the baseline up to the box's top edge = ymin + height.
        let left = m.xmin as f32;
        let top = (m.ymin + m.height as i32) as f32;
        let g = Glyph {
            uv: slot_uv(&slot, self.width, self.height),
            w: gw as f32,
            h: gh as f32,
            left,
            top,
            advance: m.advance_width,
        };
        self.cache.insert(key, g);
        Some(g)
    }

    /// Push the CPU atlas to the GPU if any glyph was added since the last frame.
    pub fn upload_if_dirty(&mut self, queue: &wgpu::Queue) {
        if !self.dirty {
            return;
        }
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &self.cpu,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(self.width),
                rows_per_image: Some(self.height),
            },
            wgpu::Extent3d {
                width: self.width,
                height: self.height,
                depth_or_array_layers: 1,
            },
        );
        self.dirty = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_quantises_to_64ths() {
        assert_eq!(quantise_size(16.0), 1024);
        assert_eq!(quantise_size(16.01), (16.01f32 * 64.0).round() as u32);
        // Negative clamps to zero rather than wrapping.
        assert_eq!(quantise_size(-3.0), 0);
    }

    #[test]
    fn slot_uv_is_normalised_to_the_atlas() {
        let slot = Slot {
            x: 128,
            y: 256,
            width: 32,
            height: 48,
        };
        let uv = slot_uv(&slot, 512, 512);
        assert_eq!(uv, [0.25, 0.5, 32.0 / 512.0, 48.0 / 512.0]);
    }

    #[test]
    fn blit_writes_coverage_at_the_slot() {
        let atlas_w = 4;
        let mut cpu = vec![0u8; 4 * 4];
        let slot = Slot {
            x: 1,
            y: 1,
            width: 2,
            height: 2,
        };
        let cov = [10, 20, 30, 40];
        blit_coverage(&mut cpu, atlas_w, &slot, 2, 2, &cov);
        // Row 1: cols 1..3 = 10,20 ; Row 2: cols 1..3 = 30,40.
        assert_eq!(&cpu[5..7], &[10, 20]);
        assert_eq!(&cpu[9..11], &[30, 40]);
        // Untouched elsewhere.
        assert_eq!(cpu[0], 0);
        assert_eq!(cpu[15], 0);
    }

    #[test]
    fn blank_glyph_has_no_ink_but_advances() {
        let g = Glyph::blank(6.5);
        assert_eq!((g.w, g.h, g.advance), (0.0, 0.0, 6.5));
        assert_eq!(g.uv, [0.0; 4]);
    }
}
