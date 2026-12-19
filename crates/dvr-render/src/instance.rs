//! The GPU-side data layout for drawing instanced quads.
//!
//! Every shape DVR draws is a unit quad (four corners, drawn as a triangle strip) scaled and positioned by a
//! per-instance record. Splitting a static quad from a small instance blob is what lets one draw call render
//! thousands of rectangles: the quad is uploaded once, the instances stream through a vertex buffer. These
//! structs are `#[repr(C)]` + `Pod` so they can be handed straight to wgpu as bytes with no unsafe transmute
//! or manual offset maths — the compiler guarantees the layout the WGSL `@location` inputs expect.

use bytemuck::{Pod, Zeroable};
use dvr_core::{Color, Corners, Rect};

/// The four corners of a unit square, as `(x, y)` in `0..=1`, ordered for a `TriangleStrip`
/// (top-left, top-right, bottom-left, bottom-right). Uploaded once and reused by every pipeline.
pub const UNIT_QUAD: [[f32; 2]; 4] = [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]];

/// A sharp, axis-aligned rectangle: position/size plus a straight-alpha colour.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable, PartialEq)]
pub struct RectInstance {
    pub rect: [f32; 4],
    pub color: [f32; 4],
}

impl RectInstance {
    pub fn new(rect: Rect, color: Color) -> Self {
        RectInstance {
            rect: [rect.x, rect.y, rect.width, rect.height],
            color: [color.r, color.g, color.b, color.a],
        }
    }
}

/// A rounded rectangle: a rect, a colour and four per-corner radii (see the `rrect` shader's SDF order).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable, PartialEq)]
pub struct RRectInstance {
    pub rect: [f32; 4],
    pub color: [f32; 4],
    /// Corner radii arranged as the shader expects: `[top_right, bottom_right, top_left, bottom_left]`.
    pub radii: [f32; 4],
}

impl RRectInstance {
    pub fn new(rect: Rect, color: Color, corners: Corners) -> Self {
        let c = corners.clamped(rect.size());
        RRectInstance {
            rect: [rect.x, rect.y, rect.width, rect.height],
            color: [color.r, color.g, color.b, color.a],
            // Order matches sdRoundBox: (x>0 ? r.xy : r.zw) then (y>0 ? r.xx : r.yy), y up.
            radii: [c.top_right, c.bottom_right, c.top_left, c.bottom_left],
        }
    }
}

/// A textured quad: destination rect plus the source sub-rectangle in UV space (`u0, v0, du, dv`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable, PartialEq)]
pub struct TexInstance {
    pub rect: [f32; 4],
    pub uv: [f32; 4],
}

impl TexInstance {
    pub fn new(rect: Rect, uv: [f32; 4]) -> Self {
        TexInstance {
            rect: [rect.x, rect.y, rect.width, rect.height],
            uv,
        }
    }
}

/// A textured glyph: a destination rect, an atlas UV sub-rectangle and a straight-alpha colour.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable, PartialEq)]
pub struct TextInstance {
    pub rect: [f32; 4],
    pub uv: [f32; 4],
    pub color: [f32; 4],
}

/// The uniform block bound to every pipeline: the surface size in physical pixels (logical mapping is done
/// by the caller, so the shader only needs one pair to build the orthographic transform).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable, PartialEq)]
pub struct Globals {
    pub resolution: [f32; 2],
    pub _pad: [f32; 2],
}

impl Globals {
    pub fn new(width: u32, height: u32) -> Self {
        Globals {
            resolution: [width.max(1) as f32, height.max(1) as f32],
            _pad: [0.0; 2],
        }
    }
}

/// Convert a point from top-left-origin logical pixels to Normalised Device Coordinates (`-1..=1`, y up).
///
/// Pure and dependency-free so the transform a WGSL vertex shader performs can be mirrored (and tested) on
/// the CPU — useful for hit-testing and for future CPU-side rasterisation of the glyph atlas.
pub fn to_ndc(x: f32, y: f32, width: f32, height: f32) -> [f32; 2] {
    [(x / width) * 2.0 - 1.0, 1.0 - (y / height) * 2.0]
}

#[cfg(test)]
mod tests {
    use super::*;
    use dvr_core::{Corners, Rect, Size};

    fn bytes<T: Pod>(v: &T) -> &[u8] {
        bytemuck::bytes_of(v)
    }

    #[test]
    fn instances_are_the_size_the_shaders_expect() {
        // No padding: every field is f32 and repr(C) keeps them contiguous.
        assert_eq!(std::mem::size_of::<RectInstance>(), 32);
        assert_eq!(std::mem::size_of::<RRectInstance>(), 48);
        assert_eq!(std::mem::size_of::<TexInstance>(), 32);
        assert_eq!(std::mem::size_of::<Globals>(), 16);
    }

    #[test]
    fn rect_instance_lays_out_field_order() {
        let inst = RectInstance::new(
            Rect::new(1.0, 2.0, 3.0, 4.0),
            Color::rgba(0.5, 0.25, 0.0, 1.0),
        );
        let raw = bytemuck::cast::<RectInstance, [f32; 8]>(inst);
        assert_eq!(raw, [1.0, 2.0, 3.0, 4.0, 0.5, 0.25, 0.0, 1.0]);
    }

    #[test]
    fn rrect_instance_orders_radii_for_the_sdf() {
        let inst = RRectInstance::new(
            Rect::new(0.0, 0.0, 100.0, 40.0),
            Color::WHITE,
            Corners::new(1.0, 2.0, 3.0, 4.0), // tl, tr, br, bl
        );
        // radii = [top_right, bottom_right, top_left, bottom_left]
        assert_eq!(inst.radii, [2.0, 3.0, 1.0, 4.0]);
    }

    #[test]
    fn rrect_instance_clamps_oversized_corners() {
        let inst = RRectInstance::new(
            Rect::new(0.0, 0.0, 100.0, 40.0),
            Color::WHITE,
            Corners::uniform(40.0),
        );
        assert_eq!(inst.radii, [20.0, 20.0, 20.0, 20.0]);
    }

    #[test]
    fn globals_floor_resolution_to_one() {
        assert_eq!(Globals::new(0, 0).resolution, [1.0, 1.0]);
        assert_eq!(Globals::new(800, 600).resolution, [800.0, 600.0]);
    }

    #[test]
    fn ndc_maps_corners_to_the_expected_extremes() {
        let (w, h) = (200.0, 100.0);
        assert_eq!(to_ndc(0.0, 0.0, w, h), [-1.0, 1.0]); // top-left
        assert_eq!(to_ndc(w, h, w, h), [1.0, -1.0]); // bottom-right
        assert_eq!(to_ndc(w / 2.0, h / 2.0, w, h), [0.0, 0.0]); // centre
        assert!(bytes(&Globals::new(1, 1)).len() == 16);
        let _ = Size::new(w, h);
    }
}
