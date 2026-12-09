// SPDX-License-Identifier: GPL-3.0-or-later
//
// Scene bezel layer: one PNG drawn over the picture, straight alpha. The
// viewport is the image's letterboxed rect on the surface, so the quad
// needs no uniforms -- uv runs 0..1 across the image. The texture is an
// sRGB view with a mip chain, so the minified image is filtered in linear
// light and arrives here already decoded; the surface encodes it again.
// The hole in the image (alpha 0) lets the picture drawn underneath
// through.

@group(0) @binding(0) var scene_tex: texture_2d<f32>;
@group(0) @binding(1) var scene_samp: sampler;

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) idx: u32) -> VOut {
    // Fullscreen triangle; the viewport restricts it to the image rect.
    let tc = vec2<f32>(f32((idx << 1u) & 2u), f32(idx & 2u));
    var res: VOut;
    res.uv = tc;
    res.pos = vec4<f32>(tc * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0), 0.0, 1.0);
    return res;
}

@fragment
fn fs_main(in: VOut) -> @location(0) vec4<f32> {
    return textureSample(scene_tex, scene_samp, clamp(in.uv, vec2<f32>(0.0), vec2<f32>(1.0)));
}
