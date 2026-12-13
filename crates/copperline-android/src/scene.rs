// SPDX-License-Identifier: GPL-3.0-or-later

//! Scene artwork for the Android picture: a monitor or a whole-window
//! bezel, decoded from a PNG with its screen found. The detection is the
//! desktop frontend's (`src/video/window/scene.rs`), copied here because
//! that module is tied to the desktop window.

use std::path::Path;

const MAX_SIDE: u32 = 8192;
const HOLE_ALPHA: u8 = 3;
const HOLE_BLEED: u32 = 3;

/// One level of the image's mip chain: RGBA8, straight alpha.
pub struct Mip {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
}

/// A decoded scene.
pub struct Scene {
    pub w: u32,
    pub h: u32,
    /// Where the picture goes, in image pixels, bleed included.
    pub hole: (u32, u32, u32, u32),
    /// A monitor on a backdrop (true) or a whole-window theme (false).
    pub device: bool,
    pub mips: Vec<Mip>,
}

/// Bounding box of the transparent hole in an RGBA image, or `None` when
/// there is none worth the name. A row or column belongs to the hole when
/// it holds at least a quarter of the most transparent row's or column's
/// pixels, so a stray transparent speck or a soft outer corner cannot
/// stretch the box.
fn find_hole(px: &[u8], w: u32, h: u32) -> Option<(u32, u32, u32, u32)> {
    let (w, h) = (w as usize, h as usize);
    if w == 0 || h == 0 || px.len() < w * h * 4 {
        return None;
    }
    let mut rows = vec![0u32; h];
    let mut cols = vec![0u32; w];
    for y in 0..h {
        for x in 0..w {
            if px[(y * w + x) * 4 + 3] <= HOLE_ALPHA {
                rows[y] += 1;
                cols[x] += 1;
            }
        }
    }
    let span = |counts: &[u32]| -> Option<(usize, usize)> {
        let max = *counts.iter().max()?;
        if max < 16 {
            return None;
        }
        let min = (max / 4).max(1);
        let first = counts.iter().position(|&c| c >= min)?;
        let last = counts.iter().rposition(|&c| c >= min)?;
        Some((first, last))
    };
    let (y0, y1) = span(&rows)?;
    let (x0, x1) = span(&cols)?;
    Some((
        x0 as u32,
        y0 as u32,
        (x1 - x0 + 1) as u32,
        (y1 - y0 + 1) as u32,
    ))
}

/// A rectangle in image pixels: x, y, width, height.
type PxRect = (u32, u32, u32, u32);

/// A device image's screen: the cut-out (the flat placeholder area) and
/// the picture rect, the 4:3 fit inside it.
///
/// The placeholder is flood-filled from the left margin at mid height
/// (clear of the placeholder's centred text) with a small colour
/// tolerance; its bounding box is the screen. Dark glass bleeds into the
/// frame, so a fill that is not a plausible screen -- too small or too
/// big, the wrong shape, or mostly holes -- is replaced by a centred 4:3
/// box a little under three quarters of the width, near the top.
fn device_screen(px: &[u8], w: u32, h: u32) -> (PxRect, PxRect) {
    let cut = flood_screen(px, w, h).unwrap_or_else(|| {
        let rw = (w as f32 * 0.73) as u32;
        let rh = (rw * 3 / 4).min(h);
        ((w - rw) / 2, (h as f32 * 0.08) as u32, rw, rh)
    });
    (cut, picture_in(cut))
}

/// The picture rect for a screen cut-out. A cut-out within a tenth of 4:3
/// is filled edge to edge (a stretch too small to see), which leaves no
/// slit of the backdrop between the picture and the monitor's frame; a
/// stranger shape keeps the 4:3 fit.
fn picture_in(cut: (u32, u32, u32, u32)) -> (u32, u32, u32, u32) {
    let (_, _, w, h) = cut;
    let ratio = w as f32 / h.max(1) as f32;
    if (ratio / (4.0 / 3.0) - 1.0).abs() <= 0.10 {
        cut
    } else {
        fit_4_3(cut)
    }
}

/// The largest 4:3 rect inside `r`, centred.
fn fit_4_3(r: (u32, u32, u32, u32)) -> (u32, u32, u32, u32) {
    let (x, y, w, h) = r;
    if w * 3 > h * 4 {
        let nw = h * 4 / 3;
        (x + (w - nw) / 2, y, nw, h)
    } else {
        let nh = w * 3 / 4;
        (x, y + (h - nh) / 2, w, nh)
    }
}

/// The screen's bounding box, found with the loosest colour tolerance
/// that still gives a plausible screen. A dark tube hardly differs from
/// the dark frame around it, so the loose fill leaks out into the frame;
/// a tighter one stays inside the glass.
fn flood_screen(px: &[u8], w: u32, h: u32) -> Option<(u32, u32, u32, u32)> {
    [10, 6, 3, 2]
        .into_iter()
        .find_map(|tolerance| flood_screen_with(px, w, h, tolerance))
}

fn flood_screen_with(px: &[u8], w: u32, h: u32, tolerance: i32) -> Option<(u32, u32, u32, u32)> {
    let tol = tolerance;
    let (wz, hz) = (w as usize, h as usize);
    if wz < 32 || hz < 32 || px.len() < wz * hz * 4 {
        return None;
    }
    let (sx, sy) = (wz * 12 / 100, hz * 45 / 100);
    let at = |x: usize, y: usize| &px[(y * wz + x) * 4..(y * wz + x) * 4 + 4];
    let seed = [at(sx, sy)[0], at(sx, sy)[1], at(sx, sy)[2]];
    if at(sx, sy)[3] < 200 {
        return None;
    }
    let close = |p: &[u8]| {
        p[3] >= 200 && (0..3).all(|c| (i32::from(p[c]) - i32::from(seed[c])).abs() <= tol)
    };
    let mut seen = vec![false; wz * hz];
    let mut stack = vec![(sx, sy)];
    seen[sy * wz + sx] = true;
    let (mut x0, mut y0, mut x1, mut y1) = (sx, sy, sx, sy);
    let mut count = 0usize;
    while let Some((x, y)) = stack.pop() {
        count += 1;
        x0 = x0.min(x);
        x1 = x1.max(x);
        y0 = y0.min(y);
        y1 = y1.max(y);
        let mut visit = |nx: usize, ny: usize| {
            let i = ny * wz + nx;
            if !seen[i] && close(at(nx, ny)) {
                seen[i] = true;
                stack.push((nx, ny));
            }
        };
        if x > 0 {
            visit(x - 1, y);
        }
        if x + 1 < wz {
            visit(x + 1, y);
        }
        if y > 0 {
            visit(x, y - 1);
        }
        if y + 1 < hz {
            visit(x, y + 1);
        }
    }
    let (bw, bh) = (x1 - x0 + 1, y1 - y0 + 1);
    let fill = count as f32 / (bw * bh) as f32;
    let share = (bw * bh) as f32 / (wz * hz) as f32;
    let aspect = bw as f32 / bh as f32;
    let plausible = fill >= 0.5 && (0.25..=0.9).contains(&share) && (1.15..=1.45).contains(&aspect);
    plausible.then_some((x0 as u32, y0 as u32, bw as u32, bh as u32))
}

/// Clear `r` of an RGBA image to fully transparent.
fn punch(px: &mut [u8], w: u32, r: (u32, u32, u32, u32)) {
    let (x, y, rw, rh) = r;
    for row in y..y + rh {
        let start = (row * w + x) as usize * 4;
        px[start..start + rw as usize * 4].fill(0);
    }
}

/// The hole grown by [`HOLE_BLEED`] on every side, clamped to the image.
fn bled(hole: (u32, u32, u32, u32), w: u32, h: u32) -> (u32, u32, u32, u32) {
    let (x, y, hw, hh) = hole;
    let x0 = x.saturating_sub(HOLE_BLEED);
    let y0 = y.saturating_sub(HOLE_BLEED);
    let x1 = (x + hw + HOLE_BLEED).min(w);
    let y1 = (y + hh + HOLE_BLEED).min(h);
    (x0, y0, x1 - x0, y1 - y0)
}

/// Halve an image, averaging colour weighted by alpha so the visible
/// pixels at a transparent edge do not darken toward whatever colour the
/// invisible ones carry.
fn next_mip(src: &Mip) -> Mip {
    let nw = (src.w / 2).max(1);
    let nh = (src.h / 2).max(1);
    let mut px = Vec::with_capacity((nw * nh * 4) as usize);
    for dy in 0..nh {
        let y0 = (dy * 2).min(src.h - 1);
        let y1 = (y0 + 1).min(src.h - 1);
        for dx in 0..nw {
            let x0 = (dx * 2).min(src.w - 1);
            let x1 = (x0 + 1).min(src.w - 1);
            let mut rgb = [0u32; 3];
            let mut plain = [0u32; 3];
            let mut alpha = 0u32;
            for (x, y) in [(x0, y0), (x1, y0), (x0, y1), (x1, y1)] {
                let i = ((y * src.w + x) * 4) as usize;
                let a = u32::from(src.px[i + 3]);
                for c in 0..3 {
                    let v = u32::from(src.px[i + c]);
                    rgb[c] += v * a;
                    plain[c] += v;
                }
                alpha += a;
            }
            for c in 0..3 {
                let v = rgb[c].checked_div(alpha).unwrap_or(plain[c] / 4);
                px.push(v as u8);
            }
            px.push((alpha / 4) as u8);
        }
    }
    Mip { w: nw, h: nh, px }
}

/// Decode a scene PNG, find its screen and build the mip chain.
pub fn load(path: &Path) -> Result<Scene, String> {
    let img = image::open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .to_rgba8();
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
        return Err(format!("{}: {w}x{h} is not usable", path.display()));
    }
    let mut px = img.into_raw();
    // A theme's hole is inside the picture. A monitor's transparent pixels
    // are its outline, which reach the image border: that is no hole.
    let interior =
        find_hole(&px, w, h).filter(|&(x, y, hw, hh)| x > 0 && y > 0 && x + hw < w && y + hh < h);
    let (hole, device) = match interior {
        Some(hole) => (hole, false),
        None => {
            let (cut, picture) = device_screen(&px, w, h);
            punch(&mut px, w, cut);
            (picture, true)
        }
    };
    let hole = bled(hole, w, h);
    let mut mips = vec![Mip { w, h, px }];
    while let Some(last) = mips.last() {
        if last.w == 1 && last.h == 1 {
            break;
        }
        let next = next_mip(last);
        mips.push(next);
    }
    Ok(Scene {
        w,
        h,
        hole,
        device,
        mips,
    })
}
