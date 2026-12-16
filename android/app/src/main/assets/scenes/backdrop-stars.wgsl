// Starfield backdrop for Copperline (Android): an original shader -- many
// tiny stars on black, drifting very gently, in three depth layers.
//
// Backdrop contract: binding 0 uniform { t: vec4<f32> } -- x seconds since
// start, y width / height, zw size in pixels; fs_main returns LINEAR rgb.
// No picture is used (no "backdrop-image" line).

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

fn hash(p: vec2<f32>) -> f32 {
    var q = fract(p * vec2<f32>(123.34, 456.21));
    q = q + dot(q, q + 45.32);
    return fract(q.x * q.y);
}

// Tiny round points, one per grid cell at most; `cell` is the cell size in pixels.
fn layer(px: vec2<f32>, cell: f32, radius: f32, t: f32, seed: f32) -> f32 {
    let g = px / cell;
    let id = floor(g);
    let f = fract(g);
    let h = hash(id + seed);
    if (h < 0.45) {
        return 0.0;
    }
    let pos = vec2<f32>(hash(id + seed + 7.1), hash(id + seed + 13.7)) * 0.7 + 0.15;
    let d = length(f - pos) * cell;
    let tw = 0.7 + 0.3 * sin(t * (0.6 + h * 1.5) + h * 50.0);
    return (1.0 - smoothstep(0.0, radius, d)) * tw * (0.35 + h * 0.65);
}

@fragment
fn fs_main(in: VOut) -> @location(0) vec4<f32> {
    let t = u.t.x;
    let px = in.uv * u.t.zw;
    // pixel-sized stars; the layers drift upwards at different, very slow speeds
    var s = 0.0;
    s = s + layer(px + vec2<f32>(0.0, t * 2.0), 9.0, 1.1, t, 1.0) * 0.5;
    s = s + layer(px + vec2<f32>(0.0, t * 4.0), 15.0, 1.4, t, 5.0) * 0.75;
    s = s + layer(px + vec2<f32>(0.0, t * 7.0), 26.0, 1.9, t, 9.0);
    let tint = mix(vec3<f32>(0.8, 0.88, 1.0), vec3<f32>(1.0, 0.96, 0.88), hash(floor(px / 26.0)));
    return vec4<f32>(tint * s, 1.0);
}
