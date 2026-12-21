//! A single damaged rectangle, in **integer physical pixels**.
//!
//! Damage means "the final pixels inside this box may have changed and must be reconstructed." The
//! coordinates are integers (not logical `f32`) because that is exactly the space the GPU works in: a
//! damage box becomes a [`wgpu::RenderPass::set_scissor_rect`] with no further rounding, and rounding once
//! at logical→physical conversion (here) keeps every downstream consumer honest about which pixels it owns.
//!
//! `x`/`y` may be negative while a region is still author-side (a node translated partly off-screen); the
//! [`DamageRegion::clip`] step against the viewport is what produces a region safe to hand to the GPU
//! (origin non-negative, extent non-negative, fully inside the surface). [`DamageRegion::scissor`] asserts
//! that contract by clamping defensively rather than wrapping a negative coordinate into a huge `u32`.

use dvr_core::Rect;

/// An axis-aligned damaged rectangle in physical pixels: top-left `(x, y)`, size `(width, height)`.
///
/// An empty region (`width == 0` or `height == 0`) damages nothing and compares/merges as the identity, so
/// callers may add zero-size boxes (a node that collapsed to nothing) without special-casing them.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub struct DamageRegion {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl DamageRegion {
    /// The empty region — damages nothing, the identity for [`DamageRegion::union`].
    pub const EMPTY: DamageRegion = DamageRegion {
        x: 0,
        y: 0,
        width: 0,
        height: 0,
    };

    /// A region from a physical-pixel origin and non-negative extent. Negative `width`/`height` are clamped
    /// to zero (a region cannot have negative area) rather than wrapping.
    pub fn new(x: i32, y: i32, width: i64, height: i64) -> Self {
        DamageRegion {
            x,
            y,
            width: width.max(0) as u32,
            height: height.max(0) as u32,
        }
    }

    /// Convert a logical-pixel `rect` to physical pixels at `scale`, rounding the origin down and the far
    /// edge up so no partially-covered pixel is dropped. A non-positive scale, a non-finite rect or an empty
    /// rect yields [`DamageRegion::EMPTY`].
    pub fn from_rect(rect: Rect, scale: f32) -> Self {
        let finite = rect.x.is_finite()
            && rect.y.is_finite()
            && rect.width.is_finite()
            && rect.height.is_finite();
        if rect.is_empty() || !finite || !scale.is_finite() || scale <= 0.0 {
            return DamageRegion::EMPTY;
        }
        let x = (rect.x * scale).floor();
        let y = (rect.y * scale).floor();
        let right = (rect.right() * scale).ceil();
        let bottom = (rect.bottom() * scale).ceil();
        DamageRegion::new(x as i32, y as i32, (right - x) as i64, (bottom - y) as i64)
    }

    pub const fn is_empty(self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// Damaged pixel count (area of the box).
    pub const fn area(self) -> u64 {
        self.width as u64 * self.height as u64
    }

    pub const fn right(self) -> i32 {
        self.x + self.width as i32
    }
    pub const fn bottom(self) -> i32 {
        self.y + self.height as i32
    }

    /// Whether the two boxes share at least one pixel. An empty box overlaps nothing.
    pub fn intersects(self, other: Self) -> bool {
        !self.is_empty()
            && !other.is_empty()
            && self.x < other.right()
            && other.x < self.right()
            && self.y < other.bottom()
            && other.y < self.bottom()
    }

    /// Whether `other` lies entirely inside `self` (or `other` is empty, which trivially fits).
    pub fn contains(self, other: Self) -> bool {
        other.is_empty()
            || (!self.is_empty()
                && other.x >= self.x
                && other.y >= self.y
                && other.right() <= self.right()
                && other.bottom() <= self.bottom())
    }

    /// Smallest region covering both. Empty operands collapse to the other so a builder may fold a seed
    /// [`DamageRegion::EMPTY`] over a list.
    pub fn union(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        let right = self.right().max(other.right());
        let bottom = self.bottom().max(other.bottom());
        DamageRegion::new(x, y, (right - x) as i64, (bottom - y) as i64)
    }

    /// The shared pixels, or `None` when they do not overlap.
    pub fn intersection(self, other: Self) -> Option<Self> {
        if !self.intersects(other) {
            return None;
        }
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        Some(DamageRegion::new(
            x,
            y,
            (right - x) as i64,
            (bottom - y) as i64,
        ))
    }

    /// Grow every edge outward by `gap`. Never shrinks an empty region into a non-empty one.
    pub fn expanded(self, gap: i32) -> Self {
        if self.is_empty() {
            return self;
        }
        DamageRegion::new(
            self.x - gap,
            self.y - gap,
            (self.width as i64) + 2 * (gap as i64),
            (self.height as i64) + 2 * (gap as i64),
        )
    }

    /// Restrict to the viewport `[0, 0, vw, vh]`. Returns `None` when nothing survives (the region sat fully
    /// off-screen), so a caller can drop it rather than issue an empty scissor.
    pub fn clip(self, vw: u32, vh: u32) -> Option<Self> {
        self.intersection(DamageRegion::new(0, 0, vw as i64, vh as i64))
    }

    /// The `(x, y, width, height)` tuple for [`wgpu::RenderPass::set_scissor_rect`] (all `u32`).
    ///
    /// Regions handed to the GPU are expected to have been [`DamageRegion::clip`]ped already, giving a
    /// non-negative origin; the clamp here is a defensive backstop so a stray negative origin can never wrap
    /// into a gigantic `u32` extent (the far edge is kept, the clipped-away left/top is trimmed off).
    /// An empty region scissors to the zero box (draws nothing).
    pub fn scissor(self) -> (u32, u32, u32, u32) {
        if self.is_empty() {
            return (0, 0, 0, 0);
        }
        let right = self.right();
        let bottom = self.bottom();
        let x = self.x.max(0);
        let y = self.y.max(0);
        let width = (right - x).max(0) as u32;
        let height = (bottom - y).max(0) as u32;
        (x as u32, y as u32, width, height)
    }

    /// The region as a physical-pixel [`Rect`] (top-left origin, `f32` edges) for CPU-side geometry maths
    /// that prefers the core rectangle vocabulary.
    pub fn to_rect(self) -> Rect {
        Rect::new(
            self.x as f32,
            self.y as f32,
            self.width as f32,
            self.height as f32,
        )
    }
}

impl Default for DamageRegion {
    fn default() -> Self {
        DamageRegion::EMPTY
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dvr_core::{Size, Vec2};

    fn r(x: i32, y: i32, w: u32, h: u32) -> DamageRegion {
        DamageRegion {
            x,
            y,
            width: w,
            height: h,
        }
    }

    #[test]
    fn empty_region_damages_nothing() {
        assert!(DamageRegion::EMPTY.is_empty());
        assert_eq!(DamageRegion::EMPTY.area(), 0);
        assert!(!DamageRegion::EMPTY.intersects(r(0, 0, 10, 10)));
        // Zero height or zero width both count as empty.
        assert!(r(5, 5, 0, 100).is_empty());
        assert!(r(5, 5, 100, 0).is_empty());
    }

    #[test]
    fn from_rect_rounds_origin_down_and_extent_up() {
        // A 1.25x scale over a logical rect that straddles pixel boundaries must cover every touched pixel.
        let rect = Rect::new(10.0, 20.0, 33.0, 12.0);
        let d = DamageRegion::from_rect(rect, 1.25);
        // x: floor(12.5)=12, y: floor(25)=25, right: ceil(53.75)=54, bottom: ceil(40)=40
        assert_eq!(d, r(12, 25, 54 - 12, 40 - 25));
    }

    #[test]
    fn from_rect_rejects_degenerate_input() {
        assert_eq!(
            DamageRegion::from_rect(Rect::ZERO, 2.0),
            DamageRegion::EMPTY
        );
        assert_eq!(
            DamageRegion::from_rect(Rect::new(0.0, 0.0, 10.0, 10.0), 0.0),
            DamageRegion::EMPTY
        );
        let nan = Rect::new(0.0, 0.0, f32::NAN, 10.0);
        assert_eq!(DamageRegion::from_rect(nan, 1.0), DamageRegion::EMPTY);
    }

    #[test]
    fn union_covers_both_and_folds_through_empty() {
        let a = r(0, 0, 10, 10);
        let b = r(20, 5, 10, 10);
        assert_eq!(a.union(b), r(0, 0, 30, 15));
        // Union with empty is the identity.
        assert_eq!(a.union(DamageRegion::EMPTY), a);
        assert_eq!(DamageRegion::EMPTY.union(b), b);
    }

    #[test]
    fn intersection_and_disjoint() {
        let a = r(0, 0, 10, 10);
        let b = r(5, 5, 10, 10);
        assert_eq!(a.intersection(b), Some(r(5, 5, 5, 5)));
        let far = r(100, 100, 5, 5);
        assert_eq!(a.intersection(far), None);
        assert!(!a.intersects(far));
    }

    #[test]
    fn clip_drops_offscreen_and_trims_partial() {
        // Fully outside the viewport → None.
        assert_eq!(r(-50, -50, 20, 20).clip(100, 100), None);
        // Partially outside → the surviving in-viewport sub-box.
        assert_eq!(r(-10, -10, 30, 30).clip(100, 100), Some(r(0, 0, 20, 20)));
        // Fully inside → unchanged.
        assert_eq!(r(10, 10, 20, 20).clip(100, 100), Some(r(10, 10, 20, 20)));
    }

    #[test]
    fn expanded_grows_all_edges() {
        assert_eq!(r(10, 10, 20, 20).expanded(5), r(5, 5, 30, 30));
        // Expanding an empty region keeps it empty.
        assert!(r(10, 10, 0, 0).expanded(5).is_empty());
    }

    #[test]
    fn contains_wraps_and_identity() {
        let big = r(0, 0, 100, 100);
        assert!(big.contains(r(10, 10, 20, 20)));
        assert!(!big.contains(r(90, 90, 20, 20)));
        // Any box contains the empty box.
        assert!(big.contains(DamageRegion::EMPTY));
    }

    #[test]
    fn scissor_yields_gpu_tuple_and_clamps_negative_origin() {
        assert_eq!(r(4, 8, 16, 32).scissor(), (4, 8, 16, 32));
        assert_eq!(DamageRegion::EMPTY.scissor(), (0, 0, 0, 0));
        // A stray negative origin must not wrap into a huge u32 extent; it clamps x/y up and trims width.
        let (x, y, w, h) = r(-6, 0, 20, 10).scissor();
        assert_eq!((x, y), (0, 0));
        assert_eq!(w, 14); // 20 - 6 clipped away
        assert_eq!(h, 10);
    }

    #[test]
    fn to_rect_maps_back_to_core_geometry() {
        let d = r(3, 4, 10, 20);
        let rect = d.to_rect();
        assert_eq!(rect.origin(), Vec2::new(3.0, 4.0));
        assert_eq!(rect.size(), Size::new(10.0, 20.0));
    }
}
