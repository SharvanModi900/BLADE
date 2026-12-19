//! Basic 2D geometry for the DVR runtime.
//!
//! Coordinates are logical (device-independent) `f32` units. A pixel-perfect geometry deliberately lives
//! on top of these — this module only has to describe *where* things are and *whether* two of them meet,
//! which is the part worth testing and reusing across the layout and painting layers.

use std::ops::{Add, Sub};

/// A point or offset in 2D logical space.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec2 {
    pub x: f32,
    pub y: f32,
}

impl Vec2 {
    pub const ZERO: Vec2 = Vec2 { x: 0.0, y: 0.0 };

    pub const fn new(x: f32, y: f32) -> Self {
        Vec2 { x, y }
    }

    /// Euclidean length.
    pub fn length(self) -> f32 {
        (self.x * self.x + self.y * self.y).sqrt()
    }

    /// The same direction scaled to unit length; a zero vector maps to itself rather than to `NaN`.
    pub fn normalize(self) -> Vec2 {
        let len = self.length();
        if len == 0.0 {
            self
        } else {
            Vec2::new(self.x / len, self.y / len)
        }
    }

    pub fn dot(self, other: Vec2) -> f32 {
        self.x * other.x + self.y * other.y
    }
}

impl Add for Vec2 {
    type Output = Vec2;
    fn add(self, rhs: Vec2) -> Vec2 {
        Vec2::new(self.x + rhs.x, self.y + rhs.y)
    }
}

impl Sub for Vec2 {
    type Output = Vec2;
    fn sub(self, rhs: Vec2) -> Vec2 {
        Vec2::new(self.x - rhs.x, self.y - rhs.y)
    }
}

/// A width and height, always intended to be non-negative but not forced to be — an empty extent is a
/// legitimate state (a hidden node, a frame before layout) rather than a bug to hide with `abs`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Size {
    pub width: f32,
    pub height: f32,
}

impl Size {
    pub const ZERO: Size = Size {
        width: 0.0,
        height: 0.0,
    };

    pub const fn new(width: f32, height: f32) -> Self {
        Size { width, height }
    }

    /// Whether the extent encloses no area, so a caller can skip drawing rather than emit a degenerate quad.
    pub fn is_empty(self) -> bool {
        self.width <= 0.0 || self.height <= 0.0
    }
}

/// An axis-aligned rectangle: an origin and an extent.
///
/// A `Rect` is stored as given and is not forced positive; use [`Rect::normalize`] when a caller needs the
/// invariant that `width`/`height` are non-negative (intersection and containment assume it).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub const ZERO: Rect = Rect {
        x: 0.0,
        y: 0.0,
        width: 0.0,
        height: 0.0,
    };

    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    pub fn from_origin_size(origin: Vec2, size: Size) -> Self {
        Rect::new(origin.x, origin.y, size.width, size.height)
    }

    /// Build a rectangle from two opposite corners, in any order.
    pub fn from_points(a: Vec2, b: Vec2) -> Self {
        let (x, width) = if a.x <= b.x {
            (a.x, b.x - a.x)
        } else {
            (b.x, a.x - b.x)
        };
        let (y, height) = if a.y <= b.y {
            (a.y, b.y - a.y)
        } else {
            (b.y, a.y - b.y)
        };
        Rect::new(x, y, width, height)
    }

    /// Re-express with a non-negative extent, moving the origin when the width or height was negative.
    pub fn normalize(self) -> Rect {
        let (x, width) = if self.width < 0.0 {
            (self.x + self.width, -self.width)
        } else {
            (self.x, self.width)
        };
        let (y, height) = if self.height < 0.0 {
            (self.y + self.height, -self.height)
        } else {
            (self.y, self.height)
        };
        Rect::new(x, y, width, height)
    }

    pub fn origin(self) -> Vec2 {
        Vec2::new(self.x, self.y)
    }

    pub fn size(self) -> Size {
        Size::new(self.width, self.height)
    }

    pub fn right(self) -> f32 {
        self.x + self.width
    }

    pub fn bottom(self) -> f32 {
        self.y + self.height
    }

    pub fn center(self) -> Vec2 {
        Vec2::new(self.x + self.width / 2.0, self.y + self.height / 2.0)
    }

    pub fn area(self) -> f32 {
        self.width * self.height
    }

    pub fn is_empty(self) -> bool {
        self.width <= 0.0 || self.height <= 0.0
    }

    /// Whether `p` lies within the half-open region `[x, x+width)`. An empty rectangle contains nothing.
    pub fn contains(self, p: Vec2) -> bool {
        !self.is_empty()
            && p.x >= self.x
            && p.x < self.right()
            && p.y >= self.y
            && p.y < self.bottom()
    }

    /// The overlapping region, or `None` when they do not overlap. Assumes normalized operands.
    pub fn intersection(self, other: Rect) -> Option<Rect> {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        if right > x && bottom > y {
            Some(Rect::new(x, y, right - x, bottom - y))
        } else {
            None
        }
    }

    /// The smallest axis-aligned rectangle covering both.
    pub fn union(self, other: Rect) -> Rect {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        Rect::new(
            x,
            y,
            self.right().max(other.right()) - x,
            self.bottom().max(other.bottom()) - y,
        )
    }

    /// Grow each edge outward by `amount` (negative shrinks inward).
    pub fn inflate(self, amount: f32) -> Rect {
        Rect::new(
            self.x - amount,
            self.y - amount,
            self.width + 2.0 * amount,
            self.height + 2.0 * amount,
        )
    }

    pub fn translate(self, offset: Vec2) -> Rect {
        Rect::new(
            self.x + offset.x,
            self.y + offset.y,
            self.width,
            self.height,
        )
    }
}

/// The corner radii of a rounded rectangle, one per corner.
///
/// Stored as four independent radii because a card may round only its top edge; [`Corners::uniform`] covers
/// the common case. Radii are clamped per corner against half the shorter side by [`Corners::clamped`] so a
/// radius larger than the box cannot self-overlap into a broken SDF.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Corners {
    pub top_left: f32,
    pub top_right: f32,
    pub bottom_right: f32,
    pub bottom_left: f32,
}

impl Corners {
    pub const NONE: Corners = Corners {
        top_left: 0.0,
        top_right: 0.0,
        bottom_right: 0.0,
        bottom_left: 0.0,
    };

    pub const fn new(top_left: f32, top_right: f32, bottom_right: f32, bottom_left: f32) -> Self {
        Corners {
            top_left,
            top_right,
            bottom_right,
            bottom_left,
        }
    }

    pub const fn uniform(radius: f32) -> Self {
        Corners {
            top_left: radius,
            top_right: radius,
            bottom_right: radius,
            bottom_left: radius,
        }
    }

    /// Whether every corner is sharp, so a caller can pick the cheaper rectangle pipeline over the SDF one.
    pub fn is_sharp(self) -> bool {
        self.top_left <= 0.0
            && self.top_right <= 0.0
            && self.bottom_right <= 0.0
            && self.bottom_left <= 0.0
    }

    /// The largest radius any single corner may take without the two horizontal or two vertical corners
    /// overlapping: half the shorter side.
    pub fn max_radius(size: Size) -> f32 {
        size.width.min(size.height) / 2.0
    }

    /// Scale every radius down together so none exceeds half the shorter side, preserving the relative
    /// look of a pill (`radius = height / 2`) rather than clipping corners to different values.
    pub fn clamped(self, size: Size) -> Corners {
        let max = Self::max_radius(size);
        if max <= 0.0 {
            return Corners::NONE;
        }
        let current = self
            .top_left
            .max(self.top_right)
            .max(self.bottom_right)
            .max(self.bottom_left);
        if current <= max || current <= 0.0 {
            return self;
        }
        let scale = max / current;
        Corners::new(
            self.top_left * scale,
            self.top_right * scale,
            self.bottom_right * scale,
            self.bottom_left * scale,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vec2_arithmetic_and_normalize() {
        assert_eq!(
            Vec2::new(1.0, 2.0) + Vec2::new(3.0, 4.0),
            Vec2::new(4.0, 6.0)
        );
        assert_eq!(Vec2::new(3.0, 4.0).length(), 5.0);
        let unit = Vec2::new(0.0, 5.0).normalize();
        assert_eq!(unit, Vec2::new(0.0, 1.0));
        // A zero vector normalizes to itself, never to NaN.
        assert_eq!(Vec2::ZERO.normalize(), Vec2::ZERO);
    }

    #[test]
    fn rect_from_points_is_order_independent() {
        let a = Rect::from_points(Vec2::new(10.0, 20.0), Vec2::new(30.0, 40.0));
        let b = Rect::from_points(Vec2::new(30.0, 40.0), Vec2::new(10.0, 20.0));
        assert_eq!(a, Rect::new(10.0, 20.0, 20.0, 20.0));
        assert_eq!(a, b);
    }

    #[test]
    fn normalize_moves_origin_when_extent_negative() {
        let r = Rect::new(10.0, 10.0, -4.0, -6.0).normalize();
        assert_eq!(r, Rect::new(6.0, 4.0, 4.0, 6.0));
        assert_eq!(r.right(), 10.0);
        assert_eq!(r.bottom(), 10.0);
    }

    #[test]
    fn contains_is_half_open_and_empty_rects_hold_nothing() {
        let r = Rect::new(0.0, 0.0, 10.0, 10.0);
        assert!(r.contains(Vec2::new(0.0, 0.0)));
        assert!(r.contains(Vec2::new(9.99, 9.99)));
        assert!(!r.contains(Vec2::new(10.0, 5.0)), "right edge is exclusive");
        assert!(!r.contains(Vec2::new(-0.01, 5.0)));
        assert!(
            !Rect::new(0.0, 0.0, 0.0, 5.0).contains(Vec2::new(0.0, 0.0)),
            "an empty rectangle contains nothing"
        );
    }

    #[test]
    fn intersection_and_union() {
        let a = Rect::new(0.0, 0.0, 10.0, 10.0);
        let b = Rect::new(5.0, 5.0, 10.0, 10.0);
        assert_eq!(a.intersection(b), Some(Rect::new(5.0, 5.0, 5.0, 5.0)));
        assert_eq!(a.intersection(Rect::new(20.0, 20.0, 5.0, 5.0)), None);
        // Touching edges share no area.
        assert_eq!(a.intersection(Rect::new(10.0, 0.0, 5.0, 10.0)), None);
        assert_eq!(a.union(b), Rect::new(0.0, 0.0, 15.0, 15.0));
        assert_eq!(Rect::ZERO.union(b), b);
    }

    #[test]
    fn corners_clamp_to_a_pill_proportionally() {
        // A 100x40 box with a 40 radius pill on every corner: half the height is 20, so 40 is too big.
        let corners = Corners::uniform(40.0).clamped(Size::new(100.0, 40.0));
        assert_eq!(corners, Corners::uniform(20.0));
        // A box already small enough is left untouched.
        let same = Corners::uniform(5.0).clamped(Size::new(100.0, 40.0));
        assert_eq!(same, Corners::uniform(5.0));
        assert!(Corners::NONE.is_sharp());
        assert!(!Corners::uniform(1.0).is_sharp());
    }

    #[test]
    fn inflate_and_translate() {
        let r = Rect::new(10.0, 10.0, 20.0, 20.0);
        assert_eq!(r.inflate(5.0), Rect::new(5.0, 5.0, 30.0, 30.0));
        assert_eq!(
            r.translate(Vec2::new(1.0, -2.0)),
            Rect::new(11.0, 8.0, 20.0, 20.0)
        );
    }
}
