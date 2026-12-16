// Starfield backdrop for Copperline (Android): an original shader -- slow
// stars drifting upwards in three depth layers over a blue night gradient.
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

// One layer of stars: a grid of cells, at most one star in each.
fn layer(p: vec2<f32>, density: f32, size: f32, t: f32, seed: f32) -> f32 {
    let g = p * density;
    let id = floor(g);
    let f = fract(g) - 0.5;
    let h = hash(id + seed);
    if (h < 0.55) {
        return 0.0;
    }
    let off = vec2<f32>(hash(id + seed + 7.1), hash(id + seed + 13.7)) - 0.5;
    let d = length(f - off * 0.7);
    let tw = 0.65 + 0.35 * sin(t * (1.0 + h * 3.0) + h * 40.0);
    return (1.0 - smoothstep(0.0, size, d)) * tw * (0.5 + h * 0.5);
}

@fragment
fn fs_main(in: VOut) -> @location(0) vec4<f32> {
    let aspect = u.t.y;
    let t = u.t.x;
    let uv = in.uv;
    let p = vec2<f32>((uv.x - 0.5) * aspect, uv.y - 0.5);

    // night sky: deep blue at the top, a little lighter near the horizon
    let sky = mix(vec3<f32>(0.004, 0.010, 0.040), vec3<f32>(0.020, 0.050, 0.140), pow(uv.y, 1.6));

    var stars = 0.0;
    stars = stars + layer(p * 1.0 + vec2<f32>(0.0, t * 0.012), 14.0, 0.10, t, 1.0) * 0.55;
    stars = stars + layer(p * 1.0 + vec2<f32>(0.0, t * 0.025), 9.0, 0.14, t, 5.0) * 0.8;
    stars = stars + layer(p * 1.0 + vec2<f32>(0.0, t * 0.045), 5.0, 0.20, t, 9.0) * 1.0;
    let tint = mix(vec3<f32>(0.75, 0.85, 1.0), vec3<f32>(1.0, 0.95, 0.85), hash(floor(p * 5.0)));
    let col = sky + tint * stars * 0.9;
    return vec4<f32>(col, 1.0);
}
