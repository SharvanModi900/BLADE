// Textured quad: an instance carries a destination rect and a source UV sub-rectangle; the bound image
// texture (group 1) is sampled with a linear/clamp sampler. Colour is emitted premultiplied.
struct Globals {
    resolution: vec2<f32>,
    _pad: vec2<f32>,
};

@group(0)
@binding(0)
var<uniform> globals: Globals;

@group(1)
@binding(0)
var img: texture_2d<f32>;

@group(1)
@binding(1)
var samp: sampler;

struct VsIn {
    @location(0) quad: vec2<f32>,  // per-vertex: 0..1 corner
    @location(1) rect: vec4<f32>,  // per-instance: destination x, y, w, h
    @location(2) uv: vec4<f32>,    // per-instance: u0, v0, du, dv
};

struct FsIn {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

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
    o.uv = i.uv.xy + i.quad * i.uv.zw;
    return o;
}

@fragment
fn fs(i: FsIn) -> @location(0) vec4<f32> {
    let c = textureSample(img, samp, i.uv);
    return vec4<f32>(c.rgb * c.a, c.a);
}
