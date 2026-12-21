//! Font registration, the glyph cache and the GPU atlas that carries it.
//!
//! [fontdue] turns a face + size + codepoint into a grayscale coverage bitmap. Those bitmaps are packed by the
//! [`crate::pack`] shelf packer into one texture and each glyph becomes a quad sampling its sub-rectangle. Milestone 6
//! split that job in two so each half can be tested for what it is:
//!
//! * [`Fonts`] — the loaded faces, their stable index and their **epoch**, which rises when a face is replaced.
//! * [`GlyphStore`] — the whole CPU side: packing, the raster cache, each entry's age, what must be re-uploaded, and
//!   the numbers the resource report asks for. No `wgpu` type appears in it, so glyph reuse, eviction and font
//!   replacement are verified here, headless.
//! * [`GlyphAtlas`] — the store plus the one texture and view that draw it, and the *row-range* upload that keeps a
//!   text change from pushing a megabyte.
//!
//! ## Why shelf packing, and what it costs
//!
//! Glyphs are rectangles of wildly varying width and similar height; a shelf packer (fill a row, open a new one when
//! it overflows, advance by the tallest glyph in the row) is the cheapest layout that keeps them tight without the
//! bookkeeping of a general bin packer. Its one real limitation is that a shelf only grows — a glyph that leaves the
//! cache does not hand its pixels back. Rather than move surviving glyphs (which would invalidate every recorded
//! text instance, including the ones drawn this frame), the atlas **compacts at a frame boundary**: stale entries are
//! dropped, the survivors are re-packed from scratch in a stable order, and the caller is told the pixels moved so
//! it can discard its cached text batches. Between compactions a text change costs exactly the rows it touched.
//!
//! ## Deliberate limits (the HarfBuzz extension point)
//!
//! Layout is a single horizontal run advanced by `advance_width`: **no** kerning, no complex-script shaping, no bidi,
//! no glyph substitution, and no colour-font or variable-font axes. A real text engine inserts a shaper between
//! "string" and "list of glyph ids"; this module is that seam. Unicode is supported as far as that goes — any
//! codepoint the loaded face has a glyph for is rasterized and cached, but a script that needs shaping (Arabic,
//! Indic) or vertical layout will be laid out as a run of isolated glyphs, which is wrong for it and is documented
//! here rather than claimed as Unicode support. Fonts are rasterized at a fixed pixel size, quantised to 1/64 px.

use std::collections::HashMap;

use dvr_core::{Error, Result};

use crate::pack::{ShelfPacker, Slot};

/// Identity of a rasterised glyph: which face (and which epoch of it), which codepoint, at which size.
///
/// Public because it is the cache's whole identity story in one value: a replaced face changes `face.epoch`, so its
/// glyphs stop being reachable without anything being deleted yet, and a size that differs by less than 1/64 px
/// stays the same glyph.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GlyphKey {
    pub face: FontSlot,
    pub ch: char,
    /// Pixel size quantised to 64ths, so two float sizes that cannot look different share one entry.
    pub size_q: u32,
}

impl GlyphKey {
    /// The key for drawing `ch` from `face` at `px`.
    pub fn new(face: FontSlot, ch: char, px: f32) -> GlyphKey {
        GlyphKey {
            face,
            ch,
            size_q: quantise_size(px),
        }
    }
}

fn quantise_size(px: f32) -> u32 {
    (px.max(0.0) * 64.0).round() as u32
}

/// A loaded face, addressed stably.
///
/// `index` is the number [`Renderer::text`] takes and never changes; `epoch` rises when the bytes behind it are
/// replaced. A glyph cached against an old epoch is unreachable by construction, so a replaced font cannot be drawn
/// from its predecessor's pixels — and cannot silently keep them alive in the cache either.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FontSlot {
    pub index: u32,
    pub epoch: u32,
}

/// The layout box fontdue reported for one rasterised glyph, in the form the cache stores.
///
/// A type of our own rather than `fontdue::Metrics`, so the cache — and every test of it — is independent of which
/// rasterizer produced the coverage.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ink {
    /// Left side bearing: ink box left, relative to the pen.
    pub left: i32,
    /// Distance from the baseline up to the box's top edge.
    pub top: i32,
    pub width: u32,
    pub height: u32,
    /// How far the pen advances after the glyph.
    pub advance: f32,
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

// ---------------------------------------------------------------------------
// Faces
// ---------------------------------------------------------------------------

/// One loaded face: the rasterizer, how many times it has been replaced, and what it came from.
struct Face {
    font: fontdue::Font,
    epoch: u32,
    /// The resource engine's handle (packed, so it carries its generation) and the content version these bytes
    /// had. Comparing the pair against the engine is how a replaced font is noticed without a second change system.
    source: Option<(u64, u64)>,
    /// The `(resource, version)` whose bytes refused to parse, so the next frame does not re-parse them.
    ///
    /// Without this, a resource left with unbuildable bytes would be handed to the font parser every single frame.
    failed: Option<(u64, u64)>,
}

/// The renderer's loaded faces, with stable identity and honest replacement.
///
/// Pure CPU work: parsing bytes and keeping numbers. That is what makes invalid-font handling and font replacement
/// testable without an adapter, and it is why [`Renderer::load_font`] is a thin wrapper over this.
#[derive(Default)]
pub struct Fonts {
    faces: Vec<Face>,
}

impl Fonts {
    pub fn new() -> Self {
        Fonts::default()
    }

    /// Parse and add a face. A font that does not parse is refused: no half-loaded entry ever reaches the cache.
    pub fn add(&mut self, bytes: Vec<u8>) -> Result<u32> {
        let font = Self::parse(&bytes)?;
        self.faces.push(Face {
            font,
            epoch: 1,
            source: None,
            failed: None,
        });
        Ok((self.faces.len() - 1) as u32)
    }

    /// Replace the face behind `index`, keeping the index.
    ///
    /// The epoch rises only when the new bytes actually parse — a bad replacement leaves the working face and its
    /// glyphs exactly as they were, and reports the failure.
    pub fn replace(&mut self, index: u32, bytes: &[u8]) -> Result<FontSlot> {
        let font = Self::parse(bytes)?;
        let Some(face) = self.faces.get_mut(index as usize) else {
            return Err(Error::Config(format!("no font {index}")));
        };
        face.font = font;
        face.epoch += 1;
        face.failed = None;
        Ok(FontSlot {
            index,
            epoch: face.epoch,
        })
    }

    fn parse(bytes: &[u8]) -> Result<fontdue::Font> {
        fontdue::Font::from_bytes(bytes, fontdue::FontSettings::default())
            .map_err(|e| Error::Config(format!("bad font: {e}")))
    }

    pub fn get(&self, index: u32) -> Option<&fontdue::Font> {
        self.faces.get(index as usize).map(|face| &face.font)
    }

    /// The cache identity of `index`, or `None` when there is no such face.
    pub fn slot(&self, index: u32) -> Option<FontSlot> {
        self.faces.get(index as usize).map(|face| FontSlot {
            index,
            epoch: face.epoch,
        })
    }

    /// Which engine resource and content version this face was built from.
    pub fn source(&self, index: u32) -> Option<(u64, u64)> {
        self.faces.get(index as usize).and_then(|face| face.source)
    }

    pub fn set_source(&mut self, index: u32, source: (u64, u64)) {
        if let Some(face) = self.faces.get_mut(index as usize) {
            face.source = Some(source);
        }
    }

    /// Which bytes this face last refused to parse, so the same garbage is not handed to the parser every frame.
    pub fn failed(&self, index: u32) -> Option<(u64, u64)> {
        self.faces.get(index as usize).and_then(|face| face.failed)
    }

    pub fn note_failed(&mut self, index: u32, source: (u64, u64)) {
        if let Some(face) = self.faces.get_mut(index as usize) {
            face.failed = Some(source);
        }
    }

    /// Forget the engine resource behind a face, so a later sync does not try to rebuild it from a stale handle.
    pub fn forget_source(&mut self, resource: u64) {
        for face in &mut self.faces {
            if face.source.is_some_and(|(id, _)| id == resource) {
                face.source = None;
            }
            if face.failed.is_some_and(|(id, _)| id == resource) {
                face.failed = None;
            }
        }
    }

    pub fn len(&self) -> usize {
        self.faces.len()
    }

    pub fn is_empty(&self) -> bool {
        self.faces.is_empty()
    }
}

/// What one face-sync pass did, as reported by [`Renderer::sync_fonts`].
///
/// A face's identity is its index, so every number here is about content: faces rebuilt from new bytes, bytes that
/// refused to parse, resources that went away, and the cached glyph entries retired along with them. Nothing is
/// counted that did not happen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FontSyncReport {
    /// Faces rebuilt from bytes the engine's version said were new.
    pub replaced: usize,
    /// Bytes that did not parse: the previous face is still in place and still drawing.
    pub failed: usize,
    /// Font resources that are gone, so their face is no longer reachable through the engine.
    pub released: usize,
    /// Glyph entries retired across the pass, whose atlas space comes back at the next frame boundary.
    pub glyphs_retired: usize,
}

// ---------------------------------------------------------------------------
// The CPU glyph cache
// ---------------------------------------------------------------------------

/// A span of atlas rows that has changed and must be pushed to the texture.
///
/// Rows, not rectangles: `bytes_per_row` for a copy has to be a multiple of 256, and the atlas width already is one,
/// so a row range uploads with no padding maths and no alignment hazard while still skipping the ~99% of the atlas
/// that no glyph moved into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirtyRows {
    pub first: u32,
    pub rows: u32,
}

/// What the glyph cache has done, for the resource report and for tests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GlyphStats {
    /// Entries held right now.
    pub cached: usize,
    /// Requests answered from the cache — the number that says text was *not* re-rasterized.
    pub hits: u64,
    /// Glyphs rasterized and packed.
    pub rasterized: u64,
    /// Glyphs that found no room, which is what triggers a compaction.
    pub refused: u64,
    /// Entries dropped: replaced faces, stale faces, or age at a compaction.
    pub evicted: u64,
    /// Whole-atlas rebuilds.
    pub compactions: u64,
    /// Row-range pushes to the texture.
    pub uploads: u64,
    /// Atlas rows those pushes covered, which is what distinguishes "the rows a glyph touched" from "the whole
    /// atlas" in the numbers an application can see.
    pub rows_uploaded: u64,
    /// Bytes of the CPU mirror, which is resident whether or not a glyph needs it.
    pub cpu_bytes: u64,
    /// Coverage bytes retained so a compaction can rebuild without a rasterizer.
    pub coverage_bytes: u64,
}

/// One cached glyph, with what it takes to place it again.
struct Cached {
    glyph: Glyph,
    /// Kept so a compaction can re-pack without asking a font anything: the atlas rebuilds itself.
    coverage: Vec<u8>,
    width: u32,
    height: u32,
    /// The frame the entry was last used, for the eviction rule.
    last: u64,
}

/// The CPU half of the glyph atlas: packing, cache, age, dirty tracking and accounting.
///
/// This is the object the Milestone-6 font rules live in, and it holds no device resource, so all of it is testable
/// with no adapter.
pub struct GlyphStore {
    width: u32,
    height: u32,
    padding: u32,
    packer: ShelfPacker,
    cpu: Vec<u8>,
    entries: HashMap<GlyphKey, Cached>,
    clock: u64,
    /// A glyph asked for room and got none: the next frame boundary should compact.
    full: bool,
    dirty: Option<DirtyRows>,
    /// Survivors' pixels moved, so every cached text instance is stale.
    rebuilt: bool,
    stats: GlyphStats,
}

impl GlyphStore {
    /// An atlas of `width x height` with `padding` transparent columns and rows between glyphs, so bilinear sampling
    /// of one glyph cannot bleed into its neighbour.
    pub fn new(width: u32, height: u32, padding: u32) -> Self {
        let cpu = vec![0u8; (width * height) as usize];
        GlyphStore {
            width,
            height,
            padding,
            packer: ShelfPacker::new(width, height, padding),
            cpu,
            entries: HashMap::new(),
            clock: 0,
            full: false,
            // An empty atlas is still uploaded once, so sampling never reads uninitialised memory.
            dirty: Some(DirtyRows {
                first: 0,
                rows: height,
            }),
            rebuilt: false,
            stats: GlyphStats {
                cpu_bytes: (width as u64) * (height as u64),
                ..GlyphStats::default()
            },
        }
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// The lowest unused scanline: how much of the atlas the current entries occupy.
    pub fn used_height(&self) -> u32 {
        self.packer.used_height()
    }

    /// How far the atlas is from full, as a numerator over `height` — the eviction policy's trigger.
    pub fn used_rows(&self) -> (u32, u32) {
        (self.packer.used_height(), self.height)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn stats(&self) -> GlyphStats {
        let mut stats = self.stats;
        stats.cached = self.entries.len();
        stats
    }

    /// Advance to the next frame. Compaction and the age rule are counted in frames, not in calls.
    pub fn tick(&mut self) {
        self.clock += 1;
    }

    pub fn frame(&self) -> u64 {
        self.clock
    }

    /// The cached glyph for `key`, if there is one, marking it used this frame.
    pub fn get(&mut self, key: GlyphKey) -> Option<Glyph> {
        let now = self.clock;
        let entry = self.entries.get_mut(&key)?;
        entry.last = now;
        self.stats.hits += 1;
        Some(entry.glyph)
    }

    /// Whether `key` is cached, without touching its age: an eviction test needs to look without disturbing.
    pub fn holds(&self, key: GlyphKey) -> bool {
        self.entries.contains_key(&key)
    }

    /// Pack and cache a rasterized glyph, returning the instance the caller draws.
    ///
    /// `None` means the atlas has no room left for it: the entry is *not* half-added, the caller is told through
    /// [`GlyphStore::needs_compaction`], and the next frame boundary reclaims the space.
    pub fn put(&mut self, key: GlyphKey, ink: Ink, coverage: Vec<u8>) -> Option<Glyph> {
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.last = self.clock;
            self.stats.hits += 1;
            return Some(entry.glyph);
        }
        let (gw, gh) = (ink.width, ink.height);
        if gw == 0 || gh == 0 {
            // A blank occupies no pixels but is still worth caching: it is asked for on every space.
            let glyph = Glyph::blank(ink.advance);
            self.insert(key, glyph, Vec::new(), 0, 0);
            return Some(glyph);
        }
        let Some(slot) = self.packer.alloc(gw, gh) else {
            // Nothing was added and the request is remembered, so the next frame boundary reclaims room.
            self.full = true;
            self.stats.refused += 1;
            return None;
        };
        blit_coverage(&mut self.cpu, self.width, &slot, gw, gh, &coverage);
        self.mark_dirty(slot.y, gh);
        let glyph = Glyph {
            uv: slot_uv(&slot, self.width, self.height),
            w: gw as f32,
            h: gh as f32,
            left: ink.left as f32,
            top: ink.top as f32,
            advance: ink.advance,
        };
        self.insert(key, glyph, coverage, gw, gh);
        self.stats.rasterized += 1;
        self.full = false;
        Some(glyph)
    }

    /// Whether room is needed: a glyph asked for pixels and the shelf packer had none.
    pub fn needs_compaction(&self) -> bool {
        self.full && !self.entries.is_empty()
    }

    fn insert(&mut self, key: GlyphKey, glyph: Glyph, coverage: Vec<u8>, w: u32, h: u32) {
        self.stats.coverage_bytes += (w as u64) * (h as u64);
        self.entries.insert(
            key,
            Cached {
                glyph,
                coverage,
                width: w,
                height: h,
                last: self.clock,
            },
        );
    }

    /// Drop every glyph of the face `index`, however many epochs of it are cached.
    ///
    /// The pixels stay until a compaction — moving them now would invalidate instances that are already recorded —
    /// but the entries are gone, so nothing can be drawn from a face that no longer exists.
    pub fn forget_face(&mut self, index: u32) -> usize {
        let keys: Vec<GlyphKey> = self
            .entries
            .keys()
            .filter(|key| key.face.index == index)
            .copied()
            .collect();
        let dropped = keys.len();
        for key in keys {
            if let Some(entry) = self.entries.remove(&key) {
                self.stats.coverage_bytes -= u64::from(entry.width) * u64::from(entry.height);
            }
        }
        self.stats.evicted += dropped as u64;
        dropped
    }

    /// Rebuild the atlas without the entries last used more than `max_age` frames ago.
    ///
    /// Deterministic: survivors are re-packed in key order, so the same cache state always produces the same layout.
    /// Returns how many entries were dropped. A compaction with nothing to drop leaves the atlas exactly as it was.
    pub fn compact(&mut self, max_age: u64) -> usize {
        let cutoff = self.clock.saturating_sub(max_age);
        let keep: Vec<GlyphKey> = {
            let mut keys: Vec<GlyphKey> = self
                .entries
                .keys()
                .filter(|key| self.entries[*key].last >= cutoff)
                .copied()
                .collect();
            keys.sort_by_key(|key| (key.face.index, key.face.epoch, key.size_q, key.ch as u32));
            keys
        };
        let dropped = self.entries.len() - keep.len();
        if dropped == 0 {
            return 0;
        }
        // Take the survivors out, then empty the map: what stays behind is precisely what the age rule rejected, and
        // re-packing must not leave a stale entry pointing at a slot that now holds somebody else's glyph.
        let survivors: Vec<(GlyphKey, Cached)> = keep
            .iter()
            .map(|key| (*key, self.entries.remove(key).expect("just listed")))
            .collect();
        self.entries.clear();
        self.packer = ShelfPacker::new(self.width, self.height, self.padding);
        self.cpu.iter_mut().for_each(|byte| *byte = 0);
        self.stats.coverage_bytes = 0;
        self.full = false;
        self.dirty = Some(DirtyRows {
            first: 0,
            rows: self.height,
        });
        self.rebuilt = true;
        self.stats.compactions += 1;
        self.stats.evicted += dropped as u64;
        for (key, entry) in survivors {
            let (w, h) = (entry.width, entry.height);
            let placed = if w == 0 || h == 0 {
                entry.glyph
            } else {
                match self.packer.alloc(w, h) {
                    Some(slot) => {
                        blit_coverage(&mut self.cpu, self.width, &slot, w, h, &entry.coverage);
                        Glyph {
                            uv: slot_uv(&slot, self.width, self.height),
                            ..entry.glyph
                        }
                    }
                    // Cannot happen in practice — the survivors fitted before, and nothing else is being added —
                    // but an entry that cannot be placed is dropped rather than drawn from the wrong pixels.
                    None => {
                        self.stats.evicted += 1;
                        continue;
                    }
                }
            };
            self.stats.coverage_bytes += u64::from(w) * u64::from(h);
            self.entries.insert(
                key,
                Cached {
                    glyph: placed,
                    coverage: entry.coverage,
                    width: w,
                    height: h,
                    last: entry.last,
                },
            );
        }
        dropped
    }

    /// Take the rows that changed since the last upload, clearing the dirty mark.
    pub fn take_dirty(&mut self) -> Option<DirtyRows> {
        self.dirty.take()
    }

    /// Take (and clear) the "pixels moved" flag, which is the caller's cue to discard cached text instances.
    pub fn take_rebuilt(&mut self) -> bool {
        std::mem::replace(&mut self.rebuilt, false)
    }

    /// Record a push of `rows` scanlines, so the report can show how little a text change cost.
    pub fn note_upload(&mut self, rows: u32) {
        self.stats.uploads += 1;
        self.stats.rows_uploaded += rows as u64;
    }

    /// The CPU mirror, for tests and for a device-loss rebuild.
    pub fn pixels(&self) -> &[u8] {
        &self.cpu
    }

    pub fn pixel(&self, x: u32, y: u32) -> u8 {
        self.cpu[(y * self.width + x) as usize]
    }

    /// Widen the pending span to cover `first..first + rows`, so one frame's glyphs leave as one copy.
    fn mark_dirty(&mut self, first: u32, rows: u32) {
        self.dirty = Some(match self.dirty.take() {
            None => DirtyRows { first, rows },
            Some(old) => {
                let start = old.first.min(first);
                let end = (old.first + old.rows).max(first + rows);
                DirtyRows {
                    first: start,
                    rows: end - start,
                }
            }
        });
    }
}

// ---------------------------------------------------------------------------
// The texture
// ---------------------------------------------------------------------------

/// The glyph atlas: one R8 texture, its CPU cache, and the row-range upload between them.
pub struct GlyphAtlas {
    store: GlyphStore,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
}

impl GlyphAtlas {
    /// A fixed `width x height` R8 atlas. `width` should be a multiple of 256 so an upload's `bytes_per_row` meets
    /// wgpu's copy-alignment requirement without padding.
    pub fn new(device: &wgpu::Device, width: u32, height: u32) -> Self {
        let (texture, view) = make_atlas_texture(device, width, height);
        GlyphAtlas {
            // `dirty` starts full, so an empty atlas is uploaded once and sampling never reads uninitialised memory.
            store: GlyphStore::new(width, height, 2),
            texture,
            view,
        }
    }

    /// Replace the atlas' device objects, keeping every cached glyph — the device-loss path.
    ///
    /// The CPU mirror *is* the durable form of an atlas: a lost device erases the texture and nothing else. The new
    /// texture starts blank, so the whole atlas is marked dirty and the next upload rebuilds it from the mirror
    /// rather than re-rasterizing a single glyph.
    ///
    /// The objects it gives up are returned rather than dropped, so a caller can keep the device that owned them
    /// alive until after everything else of theirs is gone.
    pub fn rebuild(&mut self, device: &wgpu::Device) -> (wgpu::Texture, wgpu::TextureView) {
        let (width, height) = (self.store.width(), self.store.height());
        let (texture, view) = make_atlas_texture(device, width, height);
        let old_texture = std::mem::replace(&mut self.texture, texture);
        let old_view = std::mem::replace(&mut self.view, view);
        self.invalidate();
        (old_texture, old_view)
    }

    pub fn view(&self) -> &wgpu::TextureView {
        &self.view
    }

    pub fn store(&self) -> &GlyphStore {
        &self.store
    }

    /// The glyph for `ch` in `face` at `px`, rasterizing and packing it on first use.
    ///
    /// Returns `None` when the atlas has no room for a glyph with ink; blanks (space) always succeed so a run never
    /// breaks on missing room. A refusal sets [`GlyphStore::needs_compaction`], which the next frame boundary acts on.
    pub fn glyph(
        &mut self,
        font: &fontdue::Font,
        face: FontSlot,
        ch: char,
        px: f32,
    ) -> Option<Glyph> {
        let key = GlyphKey {
            face,
            ch,
            size_q: quantise_size(px),
        };
        if let Some(glyph) = self.store.get(key) {
            return Some(glyph);
        }
        let (metrics, coverage) = font.rasterize(ch, px);
        let ink = Ink {
            left: metrics.xmin,
            // fontdue reports `ymin` up from the baseline; the box's top edge is `ymin + height`.
            top: metrics.ymin + metrics.height as i32,
            width: metrics.width as u32,
            height: metrics.height as u32,
            advance: metrics.advance_width,
        };
        if ink.width == 0 || ink.height == 0 {
            return self.store.put(key, ink, Vec::new());
        }
        self.store.put(key, ink, coverage)
    }

    /// Drop one face's cached glyphs (its pixels return at the next compaction).
    pub fn forget_face(&mut self, index: u32) -> usize {
        self.store.forget_face(index)
    }

    /// The frame boundary: age every entry, then rebuild the atlas if it is full and stale enough to profit.
    ///
    /// Returns the number of entries dropped, which is also the signal that recorded text instances are stale — the
    /// caller must drop its cached text batches when this is non-zero (see [`GlyphAtlas::rebuilt`]).
    pub fn begin_frame(&mut self, max_age: u64) -> usize {
        self.store.tick();
        if self.store.needs_compaction() {
            self.store.compact(max_age)
        } else {
            0
        }
    }

    /// Whether the atlas pixels moved at the last [`GlyphAtlas::begin_frame`] (one-shot).
    pub fn rebuilt(&mut self) -> bool {
        self.store.take_rebuilt()
    }

    /// Force the whole atlas back onto the texture — the device-loss path, where the old contents are gone.
    pub fn invalidate(&mut self) {
        self.store.dirty = Some(DirtyRows {
            first: 0,
            rows: self.store.height(),
        });
    }

    /// Push the rows that changed since the last frame — a few scanlines for ordinary text, not the whole atlas.
    pub fn upload_if_dirty(&mut self, queue: &wgpu::Queue) {
        let Some(pending) = self.store.take_dirty() else {
            return;
        };
        let (width, height) = (self.store.width(), self.store.height());
        // Clamp the span into the atlas, so a dirty mark at the bottom edge cannot read past the mirror.
        let first = pending.first.min(height);
        let rows = pending.rows.min(height - first);
        if rows == 0 {
            return;
        }
        let stride = width as usize;
        let pixels =
            &self.store.pixels()[first as usize * stride..(first + rows) as usize * stride];
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.texture,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: 0,
                    y: first,
                    z: 0,
                },
                aspect: wgpu::TextureAspect::All,
            },
            pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                // The atlas width is a multiple of 256, which is what makes a row range a legal copy at all.
                bytes_per_row: Some(width),
                rows_per_image: Some(rows),
            },
            wgpu::Extent3d {
                width,
                height: rows,
                depth_or_array_layers: 1,
            },
        );
        self.store.note_upload(rows);
    }

    pub fn stats(&self) -> GlyphStats {
        self.store.stats()
    }

    pub fn used_height(&self) -> u32 {
        self.store.used_height()
    }

    pub fn len(&self) -> usize {
        self.store.len()
    }

    pub fn is_empty(&self) -> bool {
        self.store.is_empty()
    }
}

/// The atlas texture and its view: one R8 sheet, sampled and copy-written, never rendered into.
fn make_atlas_texture(
    device: &wgpu::Device,
    width: u32,
    height: u32,
) -> (wgpu::Texture, wgpu::TextureView) {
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
    (texture, view)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(index: u32, epoch: u32, ch: char, px: f32) -> GlyphKey {
        GlyphKey {
            face: FontSlot { index, epoch },
            ch,
            size_q: quantise_size(px),
        }
    }

    fn ink(w: u32, h: u32) -> Ink {
        Ink {
            left: 0,
            top: h as i32,
            width: w,
            height: h,
            advance: w as f32 + 1.0,
        }
    }

    fn coverage(w: u32, h: u32, v: u8) -> Vec<u8> {
        vec![v; (w * h) as usize]
    }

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

    #[test]
    fn a_second_request_for_the_same_glyph_is_answered_from_the_cache() {
        let mut store = GlyphStore::new(64, 64, 2);
        let k = key(0, 1, 'A', 16.0);
        let first = store.put(k, ink(8, 8), coverage(8, 8, 200));
        let second = store.put(k, ink(8, 8), coverage(8, 8, 200));
        assert_eq!(first, second, "the same pixels, requested twice");
        let stats = store.stats();
        assert_eq!(
            (stats.rasterized, stats.hits),
            (1, 1),
            "one pack, and the repeat answered from the cache"
        );
        assert_eq!(stats.cached, 1);
        assert_eq!(store.used_height(), 8, "one shelf, as tall as its glyph");
    }

    #[test]
    fn a_replaced_face_never_answers_from_the_old_faces_glyphs() {
        let mut store = GlyphStore::new(64, 64, 2);
        let old = key(0, 1, 'a', 12.0);
        store.put(old, ink(5, 7), coverage(5, 7, 90));
        // The face behind index 0 is replaced: same index, new epoch.
        let new = key(0, 2, 'a', 12.0);
        assert!(
            store.get(new).is_none(),
            "a new face starts with nothing cached"
        );
        let glyph = store
            .put(new, ink(6, 9), coverage(6, 9, 111))
            .expect("room for a second glyph");
        assert_ne!(glyph.uv, store.get(old).expect("old still there").uv);
        assert_eq!(
            store.stats().cached,
            2,
            "both are resident until the face is forgotten"
        );

        assert_eq!(store.forget_face(0), 2);
        assert_eq!(store.len(), 0);
        assert_eq!(store.stats().evicted, 2);
        assert_eq!(
            store.stats().coverage_bytes,
            0,
            "the retained bitmaps went with the entries"
        );
    }

    #[test]
    fn compaction_drops_stale_entries_and_keeps_the_live_ones_in_place() {
        let mut store = GlyphStore::new(32, 32, 0);
        let stale = key(0, 1, 'x', 8.0);
        let fresh = key(0, 1, 'y', 8.0);
        // Full-width glyphs, so each one owns a shelf of its own and the atlas is demonstrably two shelves deep.
        store.put(stale, ink(32, 10), coverage(32, 10, 40));
        store.tick();
        store.put(fresh, ink(32, 10), coverage(32, 10, 80));
        assert_eq!(store.used_height(), 20);
        assert_eq!(
            store.compact(0),
            1,
            "only the entry not used this frame goes"
        );
        assert_eq!(store.used_height(), 10, "the shelf it held is now free");
        assert!(!store.holds(stale));
        assert!(
            store.get(stale).is_none(),
            "a dropped entry cannot be answered from the cache with its old position"
        );
        let kept = store.get(fresh).expect("the live entry survived");
        assert_eq!(
            kept.uv[1], 0.0,
            "and it was rebuilt at the top of the atlas"
        );
        assert!(store.take_rebuilt(), "the caller is told the pixels moved");
        assert_eq!(
            store.take_dirty(),
            Some(DirtyRows { first: 0, rows: 32 }),
            "a rebuild is a whole-atlas upload"
        );
        let stats = store.stats();
        assert_eq!((stats.compactions, stats.evicted), (1, 1));
        assert_eq!(
            store.pixel(0, 10),
            0,
            "the freed shelf is transparent again"
        );
    }

    #[test]
    fn a_compaction_with_nothing_stale_changes_nothing() {
        let mut store = GlyphStore::new(32, 32, 0);
        let k = key(0, 1, 'z', 8.0);
        let before = store.put(k, ink(9, 9), coverage(9, 9, 210));
        store.get(k);
        assert_eq!(
            store.compact(3),
            0,
            "the entry is younger than the age limit"
        );
        assert!(
            !store.take_rebuilt(),
            "nothing moved, so nothing was rebuilt"
        );
        assert_eq!(store.get(k), before);
        assert_eq!(store.stats().compactions, 0);
    }

    #[test]
    fn a_text_change_dirties_only_the_rows_it_touched() {
        let mut store = GlyphStore::new(32, 256, 0);
        assert_eq!(
            store.take_dirty(),
            Some(DirtyRows {
                first: 0,
                rows: 256
            }),
            "a fresh atlas is uploaded once, empty, so sampling never reads garbage"
        );
        store.put(key(0, 1, 'a', 8.0), ink(32, 4), coverage(32, 4, 12));
        assert_eq!(
            store.take_dirty(),
            Some(DirtyRows { first: 0, rows: 4 }),
            "one glyph is four rows, not the whole atlas"
        );
        // A full-width glyph opens the next shelf; two of them make one span, and nothing above it is re-uploaded.
        store.put(key(0, 1, 'b', 8.0), ink(32, 6), coverage(32, 6, 13));
        store.put(key(0, 1, 'c', 8.0), ink(32, 5), coverage(32, 5, 14));
        let dirty = store.take_dirty().expect("two shelves were written");
        assert_eq!(
            dirty,
            DirtyRows { first: 4, rows: 11 },
            "exactly the rows between the new glyphs' top and bottom"
        );
        assert_eq!(
            store.take_dirty(),
            None,
            "and nothing until the next change"
        );
        assert_eq!(store.stats().uploads, 0, "taking a span is not an upload");
    }

    #[test]
    fn a_full_atlas_refuses_rather_than_corrupts_and_asks_for_room() {
        let mut store = GlyphStore::new(16, 16, 0);
        for i in 0..4 {
            store.put(
                key(0, 1, char::from_u32(0x3000 + i).unwrap(), 8.0),
                ink(16, 4),
                coverage(16, 4, 200),
            );
        }
        assert_eq!(store.used_height(), 16, "the atlas is exactly full");
        assert!(
            !store.needs_compaction(),
            "a full atlas nobody asked for is not yet a problem"
        );
        assert_eq!(
            store.put(key(0, 1, '!', 8.0), ink(8, 8), coverage(8, 8, 250)),
            None,
            "a glyph that cannot be packed is not added at all"
        );
        assert_eq!(
            store.len(),
            4,
            "the failed request left the cache as it was"
        );
        assert!(
            store.needs_compaction(),
            "and the missed request is remembered"
        );
        assert_eq!(store.stats().refused, 1);
        assert_eq!(
            store.stats().cached,
            4,
            "the report counts real entries, not phantoms"
        );

        // The frame boundary acts on it: what is not drawn again goes, and the reclaimed room is usable at once.
        store.tick();
        store.get(key(0, 1, char::from_u32(0x3003).unwrap(), 8.0));
        let dropped = store.compact(0);
        assert_eq!(dropped, 3, "only the glyph touched after the tick is young");
        assert_eq!(store.stats().compactions, 1);
        assert_eq!(store.len(), 1, "the live entry outlived its neighbours");
        assert!(store.take_rebuilt(), "the survivor's pixels moved");
        assert_eq!(store.pixel(0, 0), 200, "and are still the same ink");
        assert_eq!(
            store.pixel(0, 15),
            0,
            "the shelf the last stale glyph held is transparent again"
        );
        assert!(
            store
                .put(key(0, 1, '!', 8.0), ink(8, 8), coverage(8, 8, 250))
                .is_some(),
            "the refused glyph now fits"
        );
        assert!(!store.needs_compaction());
        assert_eq!(store.used_height(), 12, "one shelf each for the survivors");
    }

    #[test]
    fn faces_are_replaced_by_index_and_the_epoch_rises_only_on_success() {
        let mut fonts = Fonts::new();
        assert!(fonts.is_empty());
        // Not a font, so not a face: the invalid bytes are reported and nothing is half-loaded.
        assert!(fonts.add(b"not a font".to_vec()).is_err());
        assert!(fonts.is_empty(), "a refused font costs no slot");

        let Some(bytes) = system_font() else {
            eprintln!("skipping face replacement test: no system font on this machine");
            return;
        };
        let index = fonts.add(bytes.clone()).expect("a real face");
        let first = fonts.slot(index).expect("face 0");
        assert_eq!((first.index, first.epoch), (0, 1));
        assert!(fonts.get(index).is_some());
        assert_eq!(
            fonts.source(index),
            None,
            "hand-loaded faces name no resource"
        );
        fonts.set_source(index, (7, 1));
        assert_eq!(fonts.source(index), Some((7, 1)));

        // A bad replacement leaves the working face and its epoch exactly as they were.
        assert!(fonts.replace(index, b"still not a font").is_err());
        assert_eq!(fonts.slot(index), Some(first));

        let replaced = fonts.replace(index, &bytes).expect("replaced");
        assert_eq!(
            (replaced.index, replaced.epoch),
            (0, 2),
            "same slot, new face"
        );
        assert_ne!(fonts.slot(index), Some(first));
        assert!(fonts.replace(99, &bytes).is_err(), "no face at index 99");

        let second = fonts.add(bytes).expect("a second face");
        assert_eq!(second, 1);
        assert_eq!(fonts.len(), 2);
        fonts.forget_source(7);
        assert_eq!(fonts.source(index), None, "a dead resource names no bytes");
        assert_eq!(fonts.source(second), None);

        // Bytes that refused to parse stay refused: remembering is what keeps a broken asset from being parsed
        // again on every following frame, and forgetting the resource clears the mark with the source.
        fonts.note_failed(index, (8, 3));
        assert_eq!(fonts.failed(index), Some((8, 3)));
        assert_eq!(
            fonts.failed(second),
            None,
            "one face's garbage is not another's"
        );
        fonts.replace(index, b"nope").expect_err("still not a font");
        assert_eq!(
            fonts.failed(index),
            Some((8, 3)),
            "a failed replacement does not overwrite the mark with the attempt"
        );
        fonts.forget_source(8);
        assert_eq!(fonts.failed(index), None);
    }

    /// A font is a chunk of binary, so the "valid" half of the test above needs a real one. Windows ships the faces
    /// the examples already look for; without one that half is skipped with a reason, while every glyph-cache test in
    /// this module — which needs no rasterizer at all — still runs.
    fn system_font() -> Option<Vec<u8>> {
        ["segoeui.ttf", "arial.ttf", "tahoma.ttf", "verdana.ttf"]
            .iter()
            .map(|name| std::path::Path::new("C:\\Windows\\Fonts").join(name))
            .find_map(|path| std::fs::read(path).ok())
    }
}
