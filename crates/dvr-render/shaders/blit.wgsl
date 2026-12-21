// Intermediate-target blit: the persistent render target (group 1) is copied 1:1 onto the swapchain image.
//
// The vertex input is the shared unit quad (0..1 corners), so the same quad buffer the shape pipelines use
// drives the blit. Destination mapping is the identity over the viewport — one quad, no instances. Blending is
// deliberately off (the pipeline declares no blend state) so the target's pixels reach the surface unchanged:
// a partial update and a full redraw of the same content must present identically.
struct Globals {
    resolution: vec2<f32>,
    _pad: vec2<f32>,
};

@group(0)
@binding(0)
var<uniform> globals: Globals;

@group(1)
@binding(0)
var src: texture_2d<f32>;

@group(1)
@binding(1)
var samp: sampler;

struct FsIn {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs(@location(0) quad: vec2<f32>) -> FsIn {
    var o: FsIn;
    o.clip = vec4<f32>(
        (quad.x / globals.resolution.x) * 2.0 - 1.0,
        1.0 - (quad.y / globals.resolution.y) * 2.0,
        0.0,
        1.0,
    );
    // Half-pixel inset keeps the sample inside the texel it targets.
    o.uv = (quad * globals.resolution + vec2<f32>(0.5, 0.5)) / globals.resolution;
    return o;
}

@fragment
fn fs(i: FsIn) -> @location(0) vec4<f32> {
    return textureSample(src, samp, i.uv);
}
