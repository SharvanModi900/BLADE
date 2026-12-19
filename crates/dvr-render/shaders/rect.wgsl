// Sharp axis-aligned rectangle: an instanced unit quad scaled to a screen rect, straight-alpha colour
// emitted premultiplied for a source-over blend (One, OneMinusSrcAlpha).
struct Globals {
    resolution: vec2<f32>,
    _pad: vec2<f32>,
};

@group(0)
@binding(0)
var<uniform> globals: Globals;

struct VsIn {
    @location(0) quad: vec2<f32>,   // per-vertex: 0..1 corner
    @location(1) rect: vec4<f32>,   // per-instance: x, y, w, h (logical px)
    @location(2) color: vec4<f32>,  // per-instance: straight alpha
};

struct FsIn {
    @builtin(position) clip: vec4<f32>,
    @location(0) color: vec4<f32>,
};

@vertex
fn vs(i: VsIn) -> FsIn {
    let screen = i.rect.xy + i.quad * i.rect.zw;
    var out: FsIn;
    out.clip = vec4<f32>(
        (screen.x / globals.resolution.x) * 2.0 - 1.0,
        1.0 - (screen.y / globals.resolution.y) * 2.0,
        0.0,
        1.0,
    );
    out.color = i.color;
    return out;
}

@fragment
fn fs(i: FsIn) -> @location(0) vec4<f32> {
    return vec4<f32>(i.color.rgb * i.color.a, i.color.a);
}
