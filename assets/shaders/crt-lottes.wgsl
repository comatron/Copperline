// SPDX-License-Identifier: GPL-3.0-or-later
//
// "CRTS" CRT-styled scaler, ported to Copperline's window-shader contract.
//
// Original: [CRTS] PUBLIC DOMAIN CRT-STYLED SCALAR by Timothy Lottes,
// "FixingPixelArtFast" (https://www.shadertoy.com/view/MtSfRK), released
// into the public domain under the Unlicense. The Ghostty adaptation by
// Qwerasd (https://github.com/qwerasd205, same licence) was the starting
// point for this port.
//
// What changed for Copperline:
//   * Scanlines follow the EMULATED line count (params.y), not the window
//     pixel height, so one beam line is one dark/bright pair at any
//     window size. The horizontal kernel works in source texels.
//   * The source and the target are sRGB textures, so values arrive
//     linear and leave linear: the original's sRGB decode/encode is gone.
//   * The tube warp and the rounded face outline fade in with the
//     strength knob, so strength 0 returns the untouched sample. Beyond
//     the face the pass paints black, like crt.wgsl does.
//   * The phosphor mask is keyed to the pass's own pixels and its pitch
//     grows with the viewport (one triad per 6 px at 1080p, 12 px at
//     4K) so it still reads on large screens.
//
// Use it by pointing [display] shader at this file, or pick Custom in
// Video Settings -> CRT Shader. Edit the constants below and choose
// Custom again to reload it live.

// --- begin shared contract ---

struct CrtUniforms {
    // Display sub-rect of src_tex in UV space: xy origin, zw size. The
    // status bar sits below the display in the same texture and must
    // never be sampled, so all sampling goes through this rect.
    src_rect: vec4<f32>,
    // xy: viewport size in physical pixels.
    // zw: source display region in texels.
    size: vec4<f32>,
    // x: effect strength, 0 (no-op) to 1 (full).
    // y: scanline count across the display height.
    // z: mask kind. w: curvature.
    params: vec4<f32>,
    // x: vignette, 0 to 1. yzw: reserved, zero.
    params2: vec4<f32>,
};

// All three bindings are FRAGMENT-visibility only: vs_main cannot read
// them, so a custom shader must do all its work in fs_main.
@group(0) @binding(0) var src_tex: texture_2d<f32>;
@group(0) @binding(1) var src_samp: sampler;
@group(0) @binding(2) var<uniform> u: CrtUniforms;

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) idx: u32) -> VOut {
    // Fullscreen triangle: the viewport restricts it to the display rect.
    let tc = vec2<f32>(f32((idx << 1u) & 2u), f32(idx & 2u));
    var out: VOut;
    out.uv = tc;
    out.pos = vec4<f32>(tc * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0), 0.0, 1.0);
    return out;
}

// Sample the display region only.
//
// The clamp is inset by half a texel on every side, not to the edge of
// src_rect: a linear sample taken exactly on the boundary is a 50/50 blend
// with the texel on the far side, which for the bottom edge is the status
// bar's first row. That reaches the picture whenever the display rect is
// magnified (the last fragment row lands past the last texel centre) or a
// preset warps a coordinate off the face. Inset, the worst case is the
// outermost texel's own centre. src_rect.zw / size.zw is one texel in UV.
fn sample_display(uv: vec2<f32>) -> vec4<f32> {
    let half_texel = 0.5 * u.src_rect.zw / max(u.size.zw, vec2<f32>(1.0));
    let lo = u.src_rect.xy + half_texel;
    let hi = u.src_rect.xy + u.src_rect.zw - half_texel;
    let tc = clamp(u.src_rect.xy + uv * u.src_rect.zw, lo, hi);
    return textureSample(src_tex, src_samp, tc);
}

// --- end shared contract ---

const TAU: f32 = 6.283185307179586;

// ---- look ---------------------------------------------------------------

// Tube warp, as the original: pixels are pushed outward by
// (1 + y^2 * WARP / aspect, 1 + x^2 * WARP). 0.0 is flat; the original
// uses 0.02. A bezel with its own curved glass usually wants less.
const WARP: f32 = 0.020;

// Rounded corners of the face, as a fraction of the half-width.
const CORNER_RADIUS: f32 = 0.030;

// Scanline thinness: 0.50 fused lines, 0.70 default, 1.00 too thin.
const THIN: f32 = 0.75;

// Horizontal scan blur: -3.0 pixely, -2.5 default, -2.0 smooth,
// -1.0 too blurry. A 1084 is soft, so lean toward -2.0.
const BLUR: f32 = -2.25;

// Phosphor mask darkness: 0.25 heavy (too dark), 0.50 default,
// 1.00 none.
const MASK_DARK: f32 = 0.65;

// 0 none, 1 aperture grille, 2 grille-lite, 3 shadow mask.
const MASK_KIND: i32 = 3;

// ---- the filter ---------------------------------------------------------

fn mask_at(px: vec2<f32>) -> vec3<f32> {
    if (MASK_KIND == 0) {
        return vec3<f32>(1.0);
    }
    // One triad grows with the viewport so the mask survives 1440p/4K.
    let scale = max(1.0, floor(u.size.y / 1080.0 + 0.5));
    let m = floor(px / scale);
    var res = vec3<f32>(MASK_DARK);
    if (MASK_KIND == 3) {
        // Staggered shadow mask: period 6 px, shifted 3 px per row.
        let k = ((i32(m.x) + i32(m.y) * 3) % 6 + 6) % 6;
        if (k < 2) {
            res.r = 1.0;
        } else if (k < 4) {
            res.g = 1.0;
        } else {
            res.b = 1.0;
        }
        return res;
    }
    let k = ((i32(m.x) % 3) + 3) % 3;
    if (MASK_KIND == 1) {
        if (k == 0) {
            res.r = 1.0;
        } else if (k == 1) {
            res.g = 1.0;
        } else {
            res.b = 1.0;
        }
        return res;
    }
    // Grille-lite: the dark channel is the one that is lit in a grille.
    res = vec3<f32>(1.0);
    if (k == 0) {
        res.r = MASK_DARK;
    } else if (k == 1) {
        res.g = MASK_DARK;
    } else {
        res.b = MASK_DARK;
    }
    return res;
}

@fragment
fn fs_main(in: VOut) -> @location(0) vec4<f32> {
    let uv = clamp(in.uv, vec2<f32>(0.0), vec2<f32>(1.0));
    let base = sample_display(uv);
    let strength = clamp(u.params.x, 0.0, 1.0);

    let lines = max(u.params.y, 1.0);
    let tex_w = max(u.size.z, 1.0);
    let aspect_wh = max(u.size.x, 1.0) / max(u.size.y, 1.0);

    // Tube warp in the {-1..1} frame, faded in with strength.
    var p = uv * 2.0 - vec2<f32>(1.0);
    let warp = vec2<f32>(WARP / aspect_wh, WARP) * strength;
    p = p * vec2<f32>(1.0 + p.y * p.y * warp.x, 1.0 + p.x * p.x * warp.y);

    // Position in input space: x in source texels, y in beam lines.
    let pos = (p * 0.5 + vec2<f32>(0.5)) * vec2<f32>(tex_w, lines);

    // Snap to the centre of the first scanline and of one of four pixels.
    let y0 = floor(pos.y - 0.5) + 0.5;
    let x0 = floor(pos.x - 1.5) + 0.5;
    let ya = y0 / lines;
    let yb = (y0 + 1.0) / lines;
    let a0 = sample_display(vec2<f32>((x0 + 0.0) / tex_w, ya)).rgb;
    let a1 = sample_display(vec2<f32>((x0 + 1.0) / tex_w, ya)).rgb;
    let a2 = sample_display(vec2<f32>((x0 + 2.0) / tex_w, ya)).rgb;
    let a3 = sample_display(vec2<f32>((x0 + 3.0) / tex_w, ya)).rgb;
    let b0 = sample_display(vec2<f32>((x0 + 0.0) / tex_w, yb)).rgb;
    let b1 = sample_display(vec2<f32>((x0 + 1.0) / tex_w, yb)).rgb;
    let b2 = sample_display(vec2<f32>((x0 + 2.0) / tex_w, yb)).rgb;
    let b3 = sample_display(vec2<f32>((x0 + 3.0) / tex_w, yb)).rgb;

    // Vertical filter: scanline intensity is a raised cosine window.
    let off = pos.y - y0;
    let scan_a = cos(min(0.5, off * THIN) * TAU) * 0.5 + 0.5;
    let scan_b = cos(min(0.5, -off * THIN + THIN) * TAU) * 0.5 + 0.5;

    // Horizontal kernel: a Gaussian over four texels.
    let o0 = pos.x - x0;
    let o1 = o0 - 1.0;
    let o2 = o0 - 2.0;
    let o3 = o0 - 3.0;
    let w0 = exp2(BLUR * o0 * o0);
    let w1 = exp2(BLUR * o1 * o1);
    let w2 = exp2(BLUR * o2 * o2);
    let w3 = exp2(BLUR * o3 * o3);
    let wt = 1.0 / (w0 + w1 + w2 + w3);

    var color = (a0 * w0 + a1 * w1 + a2 * w2 + a3 * w3) * (scan_a * wt)
        + (b0 * w0 + b1 * w1 + b2 * w2 + b3 * w3) * (scan_b * wt);

    // Phosphor mask, keyed to this pass's own pixels.
    color = color * mask_at(uv * u.size.xy);

    // Tonal control: a curve on the peak channel that restores the
    // brightness the scanlines and the mask took, keeping the hue.
    var mask_eff = MASK_DARK;
    if (MASK_KIND == 0) {
        mask_eff = 1.0;
    } else if (MASK_KIND == 2) {
        mask_eff = 0.5 + MASK_DARK * 0.5;
    }
    let mid_in = 0.18;
    let mid_out = 0.18 / ((1.5 - THIN) * (0.5 * mask_eff + 0.5));
    let tone_x = (mid_out - mid_in) / ((1.0 - mid_in) * mid_out);
    let tone_y = (mid_in - mid_in * mid_out) / (mid_out - mid_in * mid_out);
    var peak = max(1.0 / (256.0 * 65536.0), max(color.r, max(color.g, color.b)));
    let ratio = color / peak;
    peak = peak / (peak * tone_x + tone_y);
    let lit = ratio * peak;

    // Face outline: a rounded rectangle in the warped frame, black beyond.
    // The radius fades with strength, so strength 0 has nothing to clip.
    let half = vec2<f32>(1.0, u.size.y / max(u.size.x, 1.0));
    let rc = CORNER_RADIUS * strength;
    let q = abs(p * half) - half + vec2<f32>(rc);
    let d = length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - rc;
    let aa = max(fwidth(d), 1e-6);
    let face = 1.0 - clamp(d / aa + 0.5, 0.0, 1.0);

    // Mixing back toward the untouched sample keeps strength 0 a no-op.
    return vec4<f32>(mix(base.rgb, lit, strength) * face, 1.0);
}
