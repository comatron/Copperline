// Starfield backdrop for Copperline (Android): an original shader -- tiny
// stars on black that crawl slowly across the screen.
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

// Random value in [0, 1) for a grid cell.
fn hash(p: vec2<f32>) -> f32 {
    var q = fract(p * vec2<f32>(0.1031, 0.1030));
    q = q + dot(q, q.yx + 33.33);
    return fract((q.x + q.y) * q.x);
}

// One layer of sharp round stars, at most one per cell. `cell` and `radius` are in pixels;
// `keep` is the share of cells without a star.
fn layer(px: vec2<f32>, cell: f32, radius: f32, keep: f32, seed: f32) -> f32 {
    let g = px / cell;
    let id = floor(g);
    let h = hash(id + seed);
    if (h < keep) {
        return 0.0;
    }
    let spot = vec2<f32>(hash(id + seed + 7.1), hash(id + seed + 13.7));
    let margin = radius / cell + 0.02;
    let centre = mix(vec2<f32>(margin), vec2<f32>(1.0 - margin), spot);
    let d = length((fract(g) - centre) * cell);
    // a hard disc with a one-pixel soft edge, no halo
    let shade = 0.55 + 0.45 * fract(h * 17.0);
    return clamp(radius + 0.5 - d, 0.0, 1.0) * shade;
}

@fragment
fn fs_main(in: VOut) -> @location(0) vec4<f32> {
    let px = in.uv * u.t.zw;
    let t = u.t.x;
    // Three sizes, the bigger ones a little faster (they are "closer").
    var s = layer(px + vec2<f32>(18.0, -5.0) * t, 9.0, 0.8, 0.94, 1.0);
    s = s + layer(px + vec2<f32>(26.0, -8.0) * t, 34.0, 1.5, 0.82, 5.0);
    s = s + layer(px + vec2<f32>(36.0, -11.0) * t, 90.0, 2.4, 0.72, 9.0);
    return vec4<f32>(vec3<f32>(pow(clamp(s, 0.0, 1.0), 2.2)), 1.0);
}
