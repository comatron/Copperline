// SPDX-License-Identifier: GPL-3.0-or-later
//
// "aurora": a dark night with slow northern lights and a few twinkling
// stars. Same contract and the same cheapness as backdrop_bokeh.wgsl;
// see there for the contract.

struct Backdrop {
    t: vec4<f32>,
};

@group(0) @binding(0) var<uniform> u: Backdrop;

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) idx: u32) -> VOut {
    let tc = vec2<f32>(f32((idx << 1u) & 2u), f32(idx & 2u));
    var res: VOut;
    res.uv = tc;
    res.pos = vec4<f32>(tc * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0), 0.0, 1.0);
    return res;
}

fn hash2(p: vec2<f32>) -> f32 {
    return fract(sin(dot(p, vec2<f32>(127.1, 311.7))) * 43758.5453);
}

@fragment
fn fs_main(in: VOut) -> @location(0) vec4<f32> {
    let aspect = u.t.y;
    let t = u.t.x;
    let x = in.uv.x * aspect;
    let y = in.uv.y;

    var col = mix(vec3<f32>(0.002, 0.004, 0.012), vec3<f32>(0.000, 0.001, 0.004), y);

    // Stars: one possible star per cell, most cells empty.
    let cell = floor(vec2<f32>(in.uv.x * 170.0 * aspect * 0.5625, y * 96.0));
    let h = hash2(cell);
    let twinkle = 0.55 + 0.45 * sin(t * (0.8 + h * 2.5) + h * 40.0);
    col += vec3<f32>(0.6, 0.7, 1.0) * step(0.9965, h) * twinkle * 0.5;

    // Three slow curtains.
    var glow = 0.0;
    for (var k = 0; k < 3; k = k + 1) {
        let fk = f32(k);
        let wave = sin(x * (1.3 + fk * 0.7) + t * (0.07 + fk * 0.03) + fk * 2.0) * 0.08
            + sin(x * (3.1 + fk) - t * 0.05) * 0.03;
        let centre = 0.30 + fk * 0.08 + wave;
        let d = y - centre;
        let ray = 0.5 + 0.5 * sin(x * 6.0 + t * 0.1 * (fk + 1.0) + fk);
        glow += exp(-d * d * 180.0 / (0.6 + fk * 0.3)) * ray;
    }
    let tint = mix(vec3<f32>(0.05, 0.90, 0.40), vec3<f32>(0.40, 0.20, 0.90), clamp(y * 2.0 - 0.3, 0.0, 1.0));
    col += tint * glow * 0.10;
    return vec4<f32>(col, 1.0);
}
