// backdrop-image: cabin.jpg
//
// "Winter cabin" backdrop for Copperline, photo edition: the picture is the
// room, and this shader only brings the few things that move to life --
// the fire, the candles, the Christmas lights and the snow outside. Every
// pixel does one texture lookup; the animated parts only run inside their
// own small regions.
//
// Needs a Copperline build with backdrop-image support (the first line
// above names the picture, relative to this file).
//
// Original work, no third-party shader code. The picture is not part of this
// licence.
//
// Backdrop contract: binding 0 uniform { t: vec4<f32> } -- x seconds since
// start, y width / height, zw size in pixels; binding 1/2 the picture and a
// sampler; fs_main returns LINEAR rgb.

struct Backdrop {
    t: vec4<f32>,
};

@group(0) @binding(0) var<uniform> u: Backdrop;
@group(0) @binding(1) var backdrop_img: texture_2d<f32>;
@group(0) @binding(2) var backdrop_smp: sampler;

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

// ---------------------------------------------------------------- helpers

const ASPECT: f32 = 1.7777778;          // the picture is 16:9

fn hash21(pin: vec2<f32>) -> f32 {
    var p = fract(pin * vec2<f32>(123.34, 456.21));
    p = p + dot(p, p + vec2<f32>(45.32));
    return fract(p.x * p.y);
}

fn vnoise(p: vec2<f32>) -> f32 {
    let i = floor(p);
    var f = fract(p);
    f = f * f * (3.0 - 2.0 * f);
    return mix(
        mix(hash21(i), hash21(i + vec2<f32>(1.0, 0.0)), f.x),
        mix(hash21(i + vec2<f32>(0.0, 1.0)), hash21(i + vec2<f32>(1.0, 1.0)), f.x),
        f.y);
}

fn luma(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
}

// Soft rectangle: 1 inside, 0 outside, `blur` is the half width of the edge.
fn rect(p: vec2<f32>, lo: vec2<f32>, hi: vec2<f32>, blur: f32) -> f32 {
    let c = 0.5 * (lo + hi);
    let h = 0.5 * (hi - lo);
    let q = abs(p - c) - h;
    let d = max(q.x, q.y);
    return 1.0 - smoothstep(-blur, blur, d);
}

fn pic(i: vec2<f32>) -> vec3<f32> {
    return textureSampleLevel(backdrop_img, backdrop_smp, i, 0.0).rgb;
}

// ---------------------------------------------------------------- snow

// Falling flakes in two layers; the caller masks them to the window glass.
fn flakes(i: vec2<f32>, t: f32) -> f32 {
    var sum = 0.0;
    for (var k = 0; k < 2; k = k + 1) {
        let fk = f32(k);
        let sc = vec2<f32>(60.0, 34.0) * (1.0 + 0.8 * fk);
        let fall = 0.35 + 0.30 * fk;
        let sp = i * sc + vec2<f32>(sin(t * 0.4 + fk * 2.0) * 0.6 + fk * 7.0, -t * fall * 6.0);
        let id = floor(sp);
        let r = hash21(id + vec2<f32>(fk * 11.0));
        // Few, fine flakes (about one cell in ten), each swaying a little
        // to and fro on its own beat while it falls.
        if (r > 0.90) {
            var jit = vec2<f32>(hash21(id + vec2<f32>(3.1)), hash21(id + vec2<f32>(7.7))) * 0.5 + vec2<f32>(0.25);
            jit.x = jit.x + sin(t * (0.8 + r) + r * 40.0) * 0.18;
            let d = length(fract(sp) - jit);
            sum = sum + (1.0 - smoothstep(0.05, 0.26, d)) * (0.80 - 0.15 * fk);
        }
    }
    return sum;
}

// ---------------------------------------------------------------- candles

fn candles(i: vec2<f32>, t: f32) -> vec3<f32> {
    // flame centres in picture coordinates (x right, y down)
    var cs = array<vec2<f32>, 12>(
        vec2<f32>(0.244, 0.347), vec2<f32>(0.372, 0.347),      // mantel
        vec2<f32>(0.074, 0.532), vec2<f32>(0.095, 0.527),      // left sill
        vec2<f32>(0.385, 0.675), vec2<f32>(0.419, 0.688),      // table
        vec2<f32>(0.452, 0.693), vec2<f32>(0.470, 0.704),
        vec2<f32>(0.790, 0.528), vec2<f32>(0.808, 0.521),      // right sill
        vec2<f32>(0.962, 0.670), vec2<f32>(0.605, 0.497));     // tea light, lamp
    var col = vec3<f32>(0.0);
    for (var k = 0u; k < 12u; k = k + 1u) {
        let c = cs[k];
        // A flame's glow is gone beyond a tenth of the picture: most pixels
        // are nowhere near a candle, so skip the exponentials for them.
        let near = abs(i - c);
        if (near.x > 0.11 || near.y > 0.11) {
            continue;
        }
        let fk = f32(k);
        let flick = 0.84 + 0.16 * sin(t * (4.0 + fk * 0.9) + fk * 5.0) * sin(t * (2.1 + fk * 0.5) + fk);
        let sway = 0.0010 * sin(t * (5.0 + fk) + fk * 2.0);
        let fp = i - (c + vec2<f32>(sway, 0.0));
        let flame = exp(-(fp.x * fp.x / 0.000008 + fp.y * fp.y / 0.00009));
        let glow = exp(-length(fp * vec2<f32>(1.0, 1.1)) * 42.0);
        col = col + vec3<f32>(0.70, 0.36, 0.10) * flame * flick * 0.55
                  + vec3<f32>(0.55, 0.22, 0.05) * glow * (flick - 0.84) * 1.4;
    }
    return col;
}

// ---------------------------------------------------------------- scene

@fragment
fn fs_main(in: VOut) -> @location(0) vec4<f32> {
    let aspect = u.t.y;
    let t = u.t.x;

    // cover-fit the 16:9 picture to any screen shape
    var s = in.uv - vec2<f32>(0.5);
    if (aspect > ASPECT) {
        s.y = s.y * (ASPECT / aspect);
    } else {
        s.x = s.x * (aspect / ASPECT);
    }
    let i = s + vec2<f32>(0.5);

    // ---- fire: wobble the picture's flames, never its stones
    var uv = i;
    let fire_box = rect(i, vec2<f32>(0.262, 0.500), vec2<f32>(0.356, 0.655), 0.012);
    if (fire_box > 0.0) {
        let n1 = vnoise(vec2<f32>(i.x * 55.0, i.y * 20.0 - t * 4.5));
        let n2 = vnoise(vec2<f32>(i.x * 90.0 + 9.0, i.y * 34.0 - t * 7.5));
        // flames sway more towards their tips
        let tip = clamp((0.64 - i.y) / 0.14, 0.0, 1.0);
        uv = i + vec2<f32>((n1 - 0.5) * 0.0065, (n2 - 0.5) * 0.0045) * tip * fire_box;
    }
    var col = pic(uv);

    if (fire_box > 0.0) {
        // brighten and dim the bright parts of the flames
        let hot = smoothstep(0.35, 0.8, luma(col)) * fire_box;
        let flick = 0.85 + 0.30 * vnoise(vec2<f32>(t * 9.0, 3.0)) + 0.12 * sin(t * 23.0);
        col = col * (1.0 + (flick - 1.0) * 0.6 * hot);
    }

    // ---- the fire's light on the room
    let fd = length((i - vec2<f32>(0.3075, 0.60)) * vec2<f32>(1.0, 1.15));
    if (fd < 0.75) {
        let fl = 0.80 + 0.20 * sin(t * 9.0) * sin(t * 5.3 + 1.0) + 0.06 * sin(t * 23.0);
        col = col + col * vec3<f32>(0.9, 0.35, 0.10) * exp(-fd * 6.0) * (fl - 0.8) * 0.9;
    }

    // ---- snow outside, only over the bluish window glass
    let in_window = max(rect(i, vec2<f32>(0.000, 0.22), vec2<f32>(0.122, 0.565), 0.004),
                    max(rect(i, vec2<f32>(0.410, 0.275), vec2<f32>(0.500, 0.550), 0.004),
                        rect(i, vec2<f32>(0.700, 0.200), vec2<f32>(1.000, 0.590), 0.004)));
    if (in_window > 0.0) {
        let glass = smoothstep(0.012, 0.06, col.b - col.r) * in_window;
        if (glass > 0.0) {
            col = col + vec3<f32>(0.80, 0.84, 0.90) * flakes(i, t) * glass;
        }
    }

    // ---- twinkling lights: tree, mantel garland, ceiling string
    let lights_zone = max(rect(i, vec2<f32>(0.560, 0.14), vec2<f32>(0.760, 0.72), 0.01),
                      max(rect(i, vec2<f32>(0.215, 0.325), vec2<f32>(0.430, 0.385), 0.006),
                          rect(i, vec2<f32>(0.440, 0.10), vec2<f32>(0.760, 0.30), 0.01)));
    if (lights_zone > 0.0) {
        let spark = smoothstep(0.30, 0.65, luma(col));
        if (spark > 0.0) {
            let cell = floor(i * vec2<f32>(120.0, 80.0));
            let r = hash21(cell);
            let tw = 0.82 + 0.36 * (0.5 + 0.5 * sin(t * (0.5 + 1.2 * r) + r * 70.0));
            col = col * (1.0 + (tw - 1.0) * spark * lights_zone);
        }
    }

    // ---- candles
    col = col + candles(i, t);

    return vec4<f32>(max(col, vec3<f32>(0.0)), 1.0);
}
