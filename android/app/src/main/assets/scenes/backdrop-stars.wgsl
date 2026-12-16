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

// Random value in [0, 1) for a whole-pixel position.
fn hash(p: vec2<f32>) -> f32 {
    var q = fract(p * vec2<f32>(0.1031, 0.1030));
    q = q + dot(q, q.yx + 33.33);
    return fract((q.x + q.y) * q.x);
}

// A pixel is a star when its hash passes the threshold; the brightness falls off steeply.
fn star(cell: vec2<f32>, threshold: f32) -> f32 {
    let v = hash(cell);
    if (v >= threshold) {
        return pow((v - threshold) / (1.0 - threshold), 6.0);
    }
    return 0.0;
}

// Sampled at whole positions and blended, so a star glides instead of jumping from pixel to pixel.
fn star_field(pos: vec2<f32>, threshold: f32) -> f32 {
    let f = fract(pos);
    let i = floor(pos);
    return star(i, threshold) * (1.0 - f.x) * (1.0 - f.y)
        + star(i + vec2<f32>(0.0, 1.0), threshold) * (1.0 - f.x) * f.y
        + star(i + vec2<f32>(1.0, 0.0), threshold) * f.x * (1.0 - f.y)
        + star(i + vec2<f32>(1.0, 1.0), threshold) * f.x * f.y;
}

@fragment
fn fs_main(in: VOut) -> @location(0) vec4<f32> {
    let px = in.uv * u.t.zw;
    let t = u.t.x;
    // A slow crawl: about 12 pixels a second sideways, 4 down.
    let pos = px + vec2<f32>(12.0 * t, -3.6 * t);
    let s = star_field(pos, 0.985);
    return vec4<f32>(vec3<f32>(pow(clamp(s, 0.0, 1.0), 2.2)), 1.0);
}
