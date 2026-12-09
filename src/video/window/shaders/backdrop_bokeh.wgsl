// SPDX-License-Identifier: GPL-3.0-or-later
//
// "bokeh": a warm, dim room with soft lights drifting slowly upward, like
// fairy lights out of focus. Cheap by design: 28 discs, no textures, and
// the pass renders at a few hundred pixels across a few times a second
// (see backdrop.rs), so it costs the picture nothing.
//
// A backdrop shader's contract (a custom one declares exactly this):
//   * binding 0: uniform { t: vec4<f32> } -- x seconds since start,
//     y width / height, zw size in pixels.
//   * vs_main / fs_main; uv runs 0..1, y down; fs_main returns LINEAR rgb.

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

fn hash(n: f32) -> f32 {
    return fract(sin(n * 127.1) * 43758.5453);
}

@fragment
fn fs_main(in: VOut) -> @location(0) vec4<f32> {
    let aspect = u.t.y;
    let t = u.t.x;
    let p = vec2<f32>(in.uv.x * aspect, in.uv.y);

    // A warm dark room, a little lighter toward the floor.
    var col = mix(vec3<f32>(0.012, 0.006, 0.005), vec3<f32>(0.040, 0.018, 0.010), in.uv.y);

    for (var i = 0; i < 28; i = i + 1) {
        let f = f32(i);
        let r = 0.035 + 0.085 * hash(f * 1.3);
        // Each light rises at its own slow pace and sways a little.
        let rise = 0.004 + 0.010 * hash(f * 4.1);
        let y = 1.15 - fract(hash(f * 2.3) + t * rise) * 1.3;
        let x = (hash(f) + sin(t * 0.05 * (1.0 + hash(f * 6.7)) + f) * 0.04) * aspect;
        let d = length(p - vec2<f32>(x, y));
        let pulse = 0.65 + 0.35 * sin(t * 0.35 + f * 1.7);
        let tint = mix(vec3<f32>(1.0, 0.55, 0.16), vec3<f32>(1.0, 0.22, 0.30), hash(f * 9.1));
        // A soft disc with a faint brighter rim, the look of a defocused bulb.
        let disc = smoothstep(r, r * 0.55, d) * 0.10;
        let rim = smoothstep(r * 0.80, r * 0.97, d) * smoothstep(r * 1.03, r * 0.97, d) * 0.05;
        col += tint * (disc + rim) * pulse;
    }
    return vec4<f32>(col, 1.0);
}
