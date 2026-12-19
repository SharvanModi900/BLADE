// Rounded rectangle via a per-corner signed-distance field, antialiased with screen-space derivatives.
// Emits premultiplied colour so it composites correctly over other shapes in the same pass.
struct Globals {
    resolution: vec2<f32>,
    _pad: vec2<f32>,
};

@group(0)
@binding(0)
var<uniform> globals: Globals;

struct VsIn {
    @location(0) quad: vec2<f32>,   // per-vertex: 0..1 corner
    @location(1) rect: vec4<f32>,   // per-instance: x, y, w, h
    @location(2) color: vec4<f32>,  // per-instance: straight alpha
    @location(3) radii: vec4<f32>,  // per-instance: top-left, top-right, bottom-right, bottom-left
};

struct FsIn {
    @builtin(position) clip: vec4<f32>,
    @location(0) color: vec4<f32>,
    @location(1) p: vec2<f32>,      // position relative to rect centre, +y up
    @location(2) half: vec2<f32>,   // half extents
    @location(3) radii: vec4<f32>,
};

// Select the radius for the quadrant (px, py) falls in; radii are [tl, tr, br, bl].
fn corner_radius(r: vec4<f32>, px: f32, py: f32) -> f32 {
    if px >= 0.0 {
        if py >= 0.0 {
            return r.y; // top-right
        } else {
            return r.z; // bottom-right
        }
    } else {
        if py >= 0.0 {
            return r.x; // top-left
        } else {
            return r.w; // bottom-left
        }
    }
}

// Distance from p to the boundary of a box of half-size b with a per-corner radius (>= 0 outside, < 0 in).
fn sd_round_box(p: vec2<f32>, b: vec2<f32>, radii: vec4<f32>) -> f32 {
    let r = max(corner_radius(radii, p.x, p.y), 0.0);
    // Move p into the corner's local frame: nearest point on the inner straight region.
    let inner = b - vec2<f32>(r);
    let q = abs(p) - vec2<f32>(max(inner.x, 0.0), max(inner.y, 0.0));
    let outside = length(max(q, vec2<f32>(0.0)));
    let inside = min(max(q.x, q.y), 0.0);
    return outside + inside - r;
}

@vertex
fn vs(i: VsIn) -> FsIn {
    let screen = i.rect.xy + i.quad * i.rect.zw;
    var o: FsIn;
    o.clip = vec4<f32>(
        (screen.x / globals.resolution.x) * 2.0 - 1.0,
        1.0 - (screen.y / globals.resolution.y) * 2.0,
        0.0,
        1.0,
    );
    o.color = i.color;
    let centre = i.rect.xy + i.rect.zw * 0.5;
    o.p = vec2<f32>(screen.x - centre.x, -(screen.y - centre.y)); // flip y so up is positive
    o.half = i.rect.zw * 0.5;
    o.radii = i.radii;
    return o;
}

@fragment
fn fs(i: FsIn) -> @location(0) vec4<f32> {
    let d = sd_round_box(i.p, i.half, i.radii);
    // One-pixel soft edge from the screen-space gradient of the distance field.
    let aa = max(fwidth(d), 1e-4);
    let coverage = 1.0 - smoothstep(-aa, aa, d);
    let a = i.color.a * coverage;
    return vec4<f32>(i.color.rgb * a, a);
}
