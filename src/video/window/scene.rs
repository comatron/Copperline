// SPDX-License-Identifier: GPL-3.0-or-later

//! The scene bezel (`[display] bezel = "scene"`, `[display] scene = ...`):
//! a whole room around the picture from one PNG.
//!
//! The image is drawn over the entire window, letterboxed to its own
//! aspect, and its fully transparent hole is where the picture shows.
//! The hole is found from the image's alpha, so an artwork needs no
//! coordinates: a monitor on a desk, an Amiga with its drives, anything
//! with a see-through screen. The picture is drawn first, into the
//! hole's bounding box, and the image goes over it, so the artwork's own
//! bezel, reflections and lighting land on top.
//!
//! Purely a presentation stage, like the CRT and bezel passes:
//! screenshots, frame dumps, recordings and headless runs never include
//! it. A scene covers the display area only; the status bar and the
//! panels under the picture stay where they are.
//!
//! Two kinds of image work. A *theme* has a see-through screen (the whole
//! room, a desk, the monitor on it). A *device* is a bare monitor whose
//! screen area is an opaque placeholder: the screen is found by flood-
//! filling the placeholder's flat colour from the left margin, cut out of
//! the artwork, and the picture is fitted into it at 4:3. A device sits
//! on the animated backdrop; a theme fills the window and needs none.

use pixels::wgpu;
use std::path::{Path, PathBuf};

use super::backdrop::BackdropPass;
use super::stickers::{decode_png, Rgba};

const SCENE_WGSL: &str = include_str!("shaders/scene.wgsl");

/// Largest scene side accepted, in pixels. 8K wide is generous; anything
/// bigger is a mistyped path or a texture the GPU will refuse.
const MAX_SIDE: u32 = 8192;

/// A pixel counts as part of the hole at or below this alpha.
const HOLE_ALPHA: u8 = 3;

/// The picture is drawn this many image pixels past the hole on every
/// side, so the half-transparent antialiased edge of the artwork shows
/// picture through it rather than the black underneath.
const HOLE_BLEED: u32 = 3;

/// One level of the image's mip chain: RGBA8, straight alpha.
pub(super) struct Mip {
    w: u32,
    h: u32,
    px: Vec<u8>,
}

/// The artwork found under a `scene_library` folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Library {
    /// Bare monitors, in name order.
    pub(crate) devices: Vec<PathBuf>,
    /// Whole-window scenes, in name order.
    pub(crate) themes: Vec<PathBuf>,
}

impl Library {
    pub(super) fn list(&self, kind: SceneKind) -> &[PathBuf] {
        match kind {
            SceneKind::Device => &self.devices,
            SceneKind::Theme => &self.themes,
        }
    }
}

/// Pack artwork that is not offered (lower-case file names).
const LEFT_OUT: [&str; 1] = ["commodore c1084s-d2.png"];

/// How deep [`scan_library`] looks.
const SCAN_DEPTH: usize = 8;

/// Find the artwork under `root`. A file counts as a device when it is a
/// `device.png` (or any PNG straight inside the folder) below a folder
/// called `devices`, and as a theme when it is an `overlay_flat_day.png`
/// (or any PNG straight inside the folder) below a folder called `scenes`
/// or `themes`; the folder names match in any case. The pack's generic
/// empty `Bezel` device is left out.
pub(crate) fn scan_library(root: &Path) -> Library {
    let mut lib = Library::default();
    walk(root, 0, None, &mut lib);
    lib.devices
        .sort_by_key(|p| p.to_string_lossy().to_lowercase());
    lib.themes
        .sort_by_key(|p| p.to_string_lossy().to_lowercase());
    // The pack ships each flat scene twice, as `Name.png` and `Name
    // flat.png`; keep the explicit one so the list has no twins.
    drop_unsuffixed_twins(&mut lib.devices);
    drop_unsuffixed_twins(&mut lib.themes);
    lib
}

/// Remove `Name.png` when `Name flat.png` sits beside it.
fn drop_unsuffixed_twins(list: &mut Vec<PathBuf>) {
    let have: std::collections::HashSet<String> = list
        .iter()
        .map(|p| p.to_string_lossy().to_lowercase())
        .collect();
    list.retain(|p| {
        let (Some(dir), Some(stem)) = (p.parent(), p.file_stem()) else {
            return true;
        };
        let twin = dir.join(format!("{} flat.png", stem.to_string_lossy()));
        !have.contains(&twin.to_string_lossy().to_lowercase())
    });
}

/// Split a library name into the machine and its look: `Amiga 500 curved`
/// is (`Amiga 500`, `Curved`); a name without a trailing `curved`/`flat`
/// has no look.
pub(crate) fn split_variant(name: &str) -> (String, Option<String>) {
    let lower = name.to_lowercase();
    for (suffix, label) in [(" curved", "Curved"), (" flat", "Flat")] {
        if lower.ends_with(suffix) {
            let cut = name.len() - suffix.len();
            return (name[..cut].trim_end().to_string(), Some(label.to_string()));
        }
    }
    (name.to_string(), None)
}

fn walk(dir: &Path, depth: usize, within: Option<SceneKind>, lib: &mut Library) {
    if depth > SCAN_DEPTH {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let here = dir
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let direct = match here.as_str() {
        "devices" => Some(SceneKind::Device),
        "scenes" | "themes" => Some(SceneKind::Theme),
        _ => None,
    };
    let within = direct.or(within);
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if path.is_dir() {
            if name != "bezel" {
                walk(&path, depth + 1, within, lib);
            }
            continue;
        }
        if !name.ends_with(".png") || LEFT_OUT.contains(&name.as_str()) {
            continue;
        }
        match within {
            Some(SceneKind::Device) if name == "device.png" || direct.is_some() => {
                lib.devices.push(path);
            }
            Some(SceneKind::Theme) if name == "overlay_flat_day.png" || direct.is_some() => {
                lib.themes.push(path);
            }
            _ => {}
        }
    }
}

/// What to call a library entry on screen: the folder that holds its
/// `assets` folder (`Commodore_C1084`), else the file's own name.
pub(crate) fn display_name(path: &Path) -> String {
    let assets = path.parent().filter(|p| {
        p.file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("assets"))
    });
    let named = assets.and_then(Path::parent).and_then(Path::file_name);
    named
        .or_else(|| path.file_stem())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Which kind of artwork a scene is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SceneKind {
    /// The image has its own see-through screen: a room or desk filling
    /// the window.
    Theme,
    /// A bare monitor: the screen was cut out of an opaque placeholder.
    Device,
}

/// What the placement needs to know about a loaded scene.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SceneMeta {
    pub(super) w: u32,
    pub(super) h: u32,
    /// Where the picture goes, in image pixels: x, y, width, height.
    pub(super) hole: (u32, u32, u32, u32),
    pub(super) kind: SceneKind,
    /// The part of the image that is certainly opaque and so hides
    /// whatever is drawn behind it (a monitor's body, a little inside its
    /// outline), in image pixels. The backdrop skips it.
    pub(super) solid: (u32, u32, u32, u32),
    /// One past the last image row that shows anything (alpha of half or
    /// more): where a monitor's foot ends, below which the image is empty.
    pub(super) foot: u32,
}

/// A decoded scene: its placement facts and the mip chain waiting for the
/// GPU.
pub(super) struct Scene {
    meta: SceneMeta,
    mips: Vec<Mip>,
}

/// Where the scene lands on a surface, in physical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct SceneLayout {
    /// The whole image, letterboxed.
    pub(super) fit: (f32, f32, f32, f32),
    /// Where the picture goes: the hole, bleed included.
    pub(super) hole: (f32, f32, f32, f32),
    /// The opaque body of the image: nothing behind it shows.
    pub(super) solid: (f32, f32, f32, f32),
}

/// The opaque core of an image: the box of the rows and columns that are
/// mostly fully opaque, pulled in by a few percent so a rounded corner or
/// a soft shadow edge stays outside it. `None` when nothing is solid.
pub(super) fn find_solid(px: &[u8], w: u32, h: u32) -> Option<(u32, u32, u32, u32)> {
    let (w, h) = (w as usize, h as usize);
    if w == 0 || h == 0 || px.len() < w * h * 4 {
        return None;
    }
    let mut rows = vec![0u32; h];
    let mut cols = vec![0u32; w];
    for y in 0..h {
        for x in 0..w {
            if px[(y * w + x) * 4 + 3] >= 250 {
                rows[y] += 1;
                cols[x] += 1;
            }
        }
    }
    let span = |counts: &[u32]| -> Option<(usize, usize)> {
        let min = counts.iter().copied().max().filter(|&m| m > 0)? / 2;
        let first = counts.iter().position(|&c| c >= min.max(1))?;
        let last = counts.iter().rposition(|&c| c >= min.max(1))?;
        Some((first, last))
    };
    let (y0, y1) = span(&rows)?;
    let (x0, x1) = span(&cols)?;
    let (bw, bh) = (x1 - x0 + 1, y1 - y0 + 1);
    let (mx, my) = (bw * 6 / 100, bh * 6 / 100);
    if bw <= 2 * mx || bh <= 2 * my {
        return None;
    }
    Some((
        (x0 + mx) as u32,
        (y0 + my) as u32,
        (bw - 2 * mx) as u32,
        (bh - 2 * my) as u32,
    ))
}

/// Bounding box of the transparent hole in an RGBA image, or `None` when
/// there is none worth the name. A row or column belongs to the hole when
/// it holds at least a quarter of the most transparent row's or column's
/// pixels, so a stray transparent speck or a soft outer corner cannot
/// stretch the box.
pub(super) fn find_hole(px: &[u8], w: u32, h: u32) -> Option<(u32, u32, u32, u32)> {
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
pub(super) type PxRect = (u32, u32, u32, u32);

/// A device image's screen: the cut-out (the flat placeholder area) and
/// the picture rect, the 4:3 fit inside it.
///
/// The placeholder is flood-filled from the left margin at mid height
/// (clear of the placeholder's centred text) with a small colour
/// tolerance; its bounding box is the screen. Dark glass bleeds into the
/// frame, so a fill that is not a plausible screen -- too small or too
/// big, the wrong shape, or mostly holes -- is replaced by a centred 4:3
/// box a little under three quarters of the width, near the top.
pub(super) fn device_screen(px: &[u8], w: u32, h: u32) -> (PxRect, PxRect) {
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

/// [`layout_for`] on a sub-rectangle of the surface (x, y, width,
/// height): the display area above the panels.
pub(super) fn layout_in(rect: (f32, f32, f32, f32), meta: &SceneMeta) -> Option<SceneLayout> {
    let mut l = layout_for((rect.2 as u32, rect.3 as u32), meta)?;
    l.fit.0 += rect.0;
    l.fit.1 += rect.1;
    l.hole.0 += rect.0;
    l.hole.1 += rect.1;
    l.solid.0 += rect.0;
    l.solid.1 += rect.1;
    Some(l)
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

/// The box a monitor is scaled to fit, as fractions of the display area:
/// left, top, width, height. Measured from the reference picture: the monitor
/// fills at most 61.8% of the width and 83.7% of the height, centred, its
/// bottom edge on the bottom of the window.
const DEVICE_BOX: (f32, f32, f32, f32) = (0.1911, 0.1628, 0.6182, 0.8372);

/// Place an image of `image` pixels on a `surface`: the letterboxed rect
/// the image fills and the hole's rect inside it.
pub(super) fn layout_for(surface: (u32, u32), meta: &SceneMeta) -> Option<SceneLayout> {
    let (sw, sh) = (surface.0 as f32, surface.1 as f32);
    if sw < 1.0 || sh < 1.0 || meta.w == 0 || meta.h == 0 {
        return None;
    }
    // A whole-window bezel fills the window. A monitor does not: it sits in
    // a box (DEVICE_BOX), centred, with its foot on the box's bottom edge, so
    // it leaves the backdrop room around it.
    let (bx, by, bw, bh) = if meta.kind == SceneKind::Device {
        (
            sw * DEVICE_BOX.0,
            sh * DEVICE_BOX.1,
            sw * DEVICE_BOX.2,
            sh * DEVICE_BOX.3,
        )
    } else {
        (0.0, 0.0, sw, sh)
    };
    let scale = (bw / meta.w as f32).min(bh / meta.h as f32);
    let (fw, fh) = (meta.w as f32 * scale, meta.h as f32 * scale);
    // A device stands on the very bottom of the window: its lowest opaque
    // row, not the image's edge (which may carry empty margin), rests on
    // the box's bottom edge.
    let foot_margin = if meta.foot == 0 {
        0.0
    } else {
        meta.h.saturating_sub(meta.foot) as f32 * scale
    };
    let (fx, fy) = if meta.kind == SceneKind::Device {
        (bx + (bw - fw) * 0.5, by + bh - fh + foot_margin)
    } else {
        ((sw - fw) * 0.5, (sh - fh) * 0.5)
    };
    let (hx, hy, hw, hh) = bled(meta.hole, meta.w, meta.h);
    let (sx, sy, sw2, sh2) = meta.solid;
    Some(SceneLayout {
        solid: (
            fx + sx as f32 * scale,
            fy + sy as f32 * scale,
            sw2 as f32 * scale,
            sh2 as f32 * scale,
        ),
        fit: (fx, fy, fw, fh),
        hole: (
            fx + hx as f32 * scale,
            fy + hy as f32 * scale,
            hw as f32 * scale,
            hh as f32 * scale,
        ),
    })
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

/// Decode a scene PNG, find its hole and build the mip chain.
pub(super) fn load(path: &Path) -> Result<Scene, String> {
    let Rgba { w, h, px } = decode_png(path)?;
    if w > MAX_SIDE || h > MAX_SIDE {
        return Err(format!(
            "{}: {w}x{h} is larger than the {MAX_SIDE} pixel limit",
            path.display()
        ));
    }
    let mut px = px;
    // A theme's hole is inside the picture. A monitor's transparent pixels
    // are its outline (corners, a strip along an edge), which reach the
    // image border: that is no hole.
    let interior =
        find_hole(&px, w, h).filter(|&(x, y, hw, hh)| x > 0 && y > 0 && x + hw < w && y + hh < h);
    let (hole, kind) = match interior {
        Some(hole) => (hole, SceneKind::Theme),
        None => {
            let (cut, picture) = device_screen(&px, w, h);
            punch(&mut px, w, cut);
            (picture, SceneKind::Device)
        }
    };
    // Only a monitor has a backdrop behind it, and only its body hides it.
    let solid = if kind == SceneKind::Device {
        find_solid(&px, w, h).unwrap_or((0, 0, 0, 0))
    } else {
        (0, 0, w, h)
    };
    let foot = (0..h)
        .rev()
        .find(|&y| (0..w).any(|x| px[(y * w + x) as usize * 4 + 3] >= 128))
        .map_or(h, |y| y + 1);
    let mut mips = vec![Mip { w, h, px }];
    while let Some(last) = mips.last() {
        if last.w == 1 && last.h == 1 {
            break;
        }
        let next = next_mip(last);
        mips.push(next);
    }
    Ok(Scene {
        meta: SceneMeta {
            w,
            h,
            hole,
            kind,
            solid,
            foot,
        },
        mips,
    })
}

/// The scene draw: clears the surface, then (after the picture) lays the
/// image over it. Builds its GPU objects lazily, like the sticker pass,
/// when a device is in hand.
pub(super) struct ScenePass {
    bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    target_format: wgpu::TextureFormat,
    pipeline: Option<wgpu::RenderPipeline>,
    meta: Option<SceneMeta>,
    pending: Option<Vec<Mip>>,
    texture: Option<wgpu::Texture>,
    bind_group: Option<wgpu::BindGroup>,
    /// A 1x1 black texture's bind group, for filling the display area.
    black: Option<wgpu::BindGroup>,
    /// The animated layer behind the artwork, if one is configured.
    backdrop: BackdropPass,
}

impl ScenePass {
    pub(super) fn new(device: &wgpu::Device, target_format: wgpu::TextureFormat) -> Self {
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("scene_sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });
        Self {
            bind_group_layout,
            sampler,
            target_format,
            pipeline: None,
            meta: None,
            pending: None,
            texture: None,
            bind_group: None,
            black: None,
            backdrop: BackdropPass::new(),
        }
    }

    /// Install the backdrop shader's WGSL, or none.
    pub(super) fn set_backdrop(&mut self, source: Option<super::backdrop::BackdropSource>) {
        self.backdrop.set_source(source);
    }

    /// Install a loaded scene (or none). The texture and bind group are
    /// built on the next draw.
    pub(super) fn set_scene(&mut self, scene: Option<Scene>) {
        self.texture = None;
        self.bind_group = None;
        match scene {
            Some(scene) => {
                self.meta = Some(scene.meta);
                self.pending = Some(scene.mips);
            }
            None => {
                self.meta = None;
                self.pending = None;
            }
        }
    }

    /// Where the scene lands in `rect` (the display area: x, y, width,
    /// height), or `None` with no scene.
    pub(super) fn layout(&self, rect: (f32, f32, f32, f32)) -> Option<SceneLayout> {
        layout_in(rect, self.meta.as_ref()?)
    }

    /// The loaded scene's kind.
    pub(super) fn kind(&self) -> Option<SceneKind> {
        self.meta.map(|m| m.kind)
    }

    /// Build the pipeline and upload the texture if they are not there yet.
    pub(super) fn prepare(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        if self.pipeline.is_none() {
            let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("scene"),
                source: wgpu::ShaderSource::Wgsl(std::borrow::Cow::Borrowed(SCENE_WGSL)),
            });
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("scene_pl"),
                bind_group_layouts: &[Some(&self.bind_group_layout)],
                immediate_size: 0,
            });
            self.pipeline = Some(
                device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: Some("scene"),
                    layout: Some(&layout),
                    vertex: wgpu::VertexState {
                        module: &shader,
                        entry_point: Some("vs_main"),
                        buffers: &[],
                        compilation_options: wgpu::PipelineCompilationOptions::default(),
                    },
                    primitive: wgpu::PrimitiveState {
                        topology: wgpu::PrimitiveTopology::TriangleList,
                        ..Default::default()
                    },
                    depth_stencil: None,
                    multisample: wgpu::MultisampleState::default(),
                    fragment: Some(wgpu::FragmentState {
                        module: &shader,
                        entry_point: Some("fs_main"),
                        targets: &[Some(wgpu::ColorTargetState {
                            format: self.target_format,
                            blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                            write_mask: wgpu::ColorWrites::ALL,
                        })],
                        compilation_options: wgpu::PipelineCompilationOptions::default(),
                    }),
                    multiview_mask: None,
                    cache: None,
                }),
            );
        }
        if self.black.is_none() {
            let black = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("scene_black"),
                size: wgpu::Extent3d {
                    width: 1,
                    height: 1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8UnormSrgb,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &black,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                &[0, 0, 0, 255],
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(4),
                    rows_per_image: Some(1),
                },
                wgpu::Extent3d {
                    width: 1,
                    height: 1,
                    depth_or_array_layers: 1,
                },
            );
            let view = black.create_view(&wgpu::TextureViewDescriptor::default());
            self.black = Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("scene_black_bg"),
                layout: &self.bind_group_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                ],
            }));
        }
        if self.texture.is_none() {
            let (Some(meta), Some(mips)) = (self.meta, self.pending.take()) else {
                return;
            };
            // sRGB, like the surface: the PNG's bytes are sRGB, the mip
            // chain filters them in linear light and the blend happens
            // there too.
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("scene_texture"),
                size: wgpu::Extent3d {
                    width: meta.w,
                    height: meta.h,
                    depth_or_array_layers: 1,
                },
                mip_level_count: mips.len() as u32,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8UnormSrgb,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            for (level, mip) in mips.iter().enumerate() {
                queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &texture,
                        mip_level: level as u32,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    &mip.px,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(mip.w * 4),
                        rows_per_image: Some(mip.h),
                    },
                    wgpu::Extent3d {
                        width: mip.w,
                        height: mip.h,
                        depth_or_array_layers: 1,
                    },
                );
            }
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            self.bind_group = Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("scene_bg"),
                layout: &self.bind_group_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                ],
            }));
            self.texture = Some(texture);
        }
    }

    /// Paint the display area black, covering whatever the scaling pass
    /// put there: the scene's own margins and everything outside the hole
    /// belong to the scene. The panels under the display are left alone.
    /// Call after [`Self::prepare`].
    pub(super) fn fill_black(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        rect: (f32, f32, f32, f32),
    ) {
        let (Some(pipeline), Some(black)) = (&self.pipeline, &self.black) else {
            return;
        };
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("scene_fill"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, black, &[]);
        pass.set_viewport(rect.0, rect.1, rect.2, rect.3, 0.0, 1.0);
        pass.draw(0..3, 0..1);
    }

    /// Fill the surface with the animated backdrop, if there is one: bring
    /// its small offscreen texture up to date when it is due, then draw it
    /// stretched across `rect`. Only a device scene has one. Call after
    /// [`Self::fill_black`].
    pub(super) fn draw_backdrop(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        rect: (f32, f32, f32, f32),
    ) {
        // A theme fills the window itself: no backdrop to draw or update.
        if self.kind() != Some(SceneKind::Device) {
            return;
        }
        let surface = (rect.2 as u32, rect.3 as u32);
        let Self {
            bind_group_layout,
            sampler,
            pipeline,
            backdrop,
            ..
        } = self;
        let Some(pipeline) = pipeline.as_ref() else {
            return;
        };
        // What the monitor's body covers is not drawn behind it.
        let hidden = self
            .meta
            .as_ref()
            .and_then(|m| layout_for(surface, m))
            .map(|l| l.solid)
            .filter(|r| r.2 > 0.0 && r.3 > 0.0);
        let Some(group) = backdrop.prepare(
            device,
            queue,
            encoder,
            bind_group_layout,
            sampler,
            surface,
            hidden,
        ) else {
            return;
        };
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("scene_backdrop_pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, group, &[]);
        pass.set_viewport(rect.0, rect.1, rect.2, rect.3, 0.0, 1.0);
        pass.draw(0..3, 0..1);
    }

    /// Draw the image over `fit`, the rect [`Self::layout`] gave. Call
    /// [`Self::prepare`] first.
    pub(super) fn draw(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        fit: (f32, f32, f32, f32),
    ) {
        let (x, y, w, h) = fit;
        let (Some(pipeline), Some(bind_group)) = (&self.pipeline, &self.bind_group) else {
            return;
        };
        if w < 1.0 || h < 1.0 {
            return;
        }
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("scene_pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, bind_group, &[]);
        pass.set_viewport(x, y, w, h, 0.0, 1.0);
        pass.draw(0..3, 0..1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An RGBA image of `w x h` filled with `fill`, with a transparent
    /// rectangle punched at `(x, y, hw, hh)`.
    fn image_with_hole(w: u32, h: u32, fill: [u8; 4], hole: (u32, u32, u32, u32)) -> Vec<u8> {
        let mut px = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let inside =
                    x >= hole.0 && x < hole.0 + hole.2 && y >= hole.1 && y < hole.1 + hole.3;
                px.extend_from_slice(if inside { &[0, 0, 0, 0] } else { &fill });
            }
        }
        px
    }

    #[test]
    fn the_scene_shader_validates() {
        super::super::crt_shader::validate_wgsl_source(SCENE_WGSL).expect("scene.wgsl validates");
    }

    #[test]
    fn a_hole_is_found_exactly() {
        let px = image_with_hole(200, 120, [90, 80, 70, 255], (40, 20, 100, 70));
        assert_eq!(find_hole(&px, 200, 120), Some((40, 20, 100, 70)));
    }

    #[test]
    fn a_stray_speck_does_not_stretch_the_hole() {
        let mut px = image_with_hole(200, 120, [90, 80, 70, 255], (40, 20, 100, 70));
        // One transparent pixel far from the hole.
        px[(110 * 200 + 190) * 4 + 3] = 0;
        assert_eq!(find_hole(&px, 200, 120), Some((40, 20, 100, 70)));
    }

    #[test]
    fn an_opaque_image_has_no_hole() {
        let px = image_with_hole(64, 64, [1, 2, 3, 255], (0, 0, 0, 0));
        assert_eq!(find_hole(&px, 64, 64), None);
    }

    #[test]
    fn a_wide_surface_letterboxes_the_scene_and_maps_the_hole() {
        let meta = SceneMeta {
            w: 400,
            h: 200,
            hole: (100, 50, 200, 100),
            kind: SceneKind::Theme,
            solid: (0, 0, 0, 0),
            foot: 0,
        };
        // 1000x400 surface: scale 2, image 800x400, centred at x = 100.
        let l = layout_for((1000, 400), &meta).expect("layout");
        assert_eq!(l.fit, (100.0, 0.0, 800.0, 400.0));
        // The hole grows by the bleed on every side, then scales by 2.
        let b = HOLE_BLEED as f32;
        assert_eq!(
            l.hole,
            (
                100.0 + (100.0 - b) * 2.0,
                (50.0 - b) * 2.0,
                (200.0 + 2.0 * b) * 2.0,
                (100.0 + 2.0 * b) * 2.0
            )
        );
    }

    #[test]
    fn a_monitor_sits_in_its_box_with_its_foot_on_the_bottom_edge() {
        let meta = SceneMeta {
            w: 3050,
            h: 2640,
            hole: (600, 300, 1800, 1350),
            kind: SceneKind::Device,
            solid: (0, 0, 3050, 2640),
            foot: 0,
        };
        let l = layout_for((2559, 1438), &meta).expect("layout");
        let (bx, by, bw, bh) = (
            2559.0 * DEVICE_BOX.0,
            1438.0 * DEVICE_BOX.1,
            2559.0 * DEVICE_BOX.2,
            1438.0 * DEVICE_BOX.3,
        );
        let (fx, fy, fw, fh) = l.fit;
        // Inside the box, never larger than it, aspect kept.
        assert!(fx >= bx - 0.5 && fx + fw <= bx + bw + 0.5);
        assert!(fy >= by - 0.5 && fy + fh <= by + bh + 0.5);
        assert!((fw / fh - 3050.0 / 2640.0).abs() < 1e-3);
        // Centred across, resting on the bottom edge.
        assert!(((fx + fw / 2.0) - (bx + bw / 2.0)).abs() < 0.5);
        assert!(((fy + fh) - (by + bh)).abs() < 0.5);
    }

    #[test]
    fn the_bleed_stops_at_the_image_edge() {
        let (x, y, w, h) = bled((0, 0, 50, 50), 50, 50);
        assert_eq!((x, y, w, h), (0, 0, 50, 50));
    }

    #[test]
    fn a_degenerate_surface_has_no_layout() {
        let meta = SceneMeta {
            w: 10,
            h: 10,
            hole: (2, 2, 4, 4),
            kind: SceneKind::Theme,
            solid: (0, 0, 0, 0),
            foot: 0,
        };
        assert_eq!(layout_for((0, 100), &meta), None);
    }

    #[test]
    fn mips_weight_colour_by_alpha() {
        // Two opaque red pixels and two invisible blue ones in one block:
        // the visible colour must stay red, at half the alpha.
        let src = Mip {
            w: 2,
            h: 2,
            px: vec![255, 0, 0, 255, 255, 0, 0, 255, 0, 0, 255, 0, 0, 0, 255, 0],
        };
        let m = next_mip(&src);
        assert_eq!((m.w, m.h), (1, 1));
        assert_eq!(m.px, vec![255, 0, 0, 127]);
    }

    #[test]
    fn a_scene_png_loads_and_builds_its_chain() {
        let dir = std::env::temp_dir().join(format!("copperline-scene-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("scene.png");
        let px = image_with_hole(64, 32, [200, 190, 180, 255], (16, 8, 32, 16));
        {
            let file = std::fs::File::create(&path).expect("create");
            let mut enc = png::Encoder::new(std::io::BufWriter::new(file), 64, 32);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc.write_header().expect("header");
            writer.write_image_data(&px).expect("data");
        }
        let scene = load(&path).expect("loads");
        assert_eq!(scene.meta.hole, (16, 8, 32, 16));
        // 64x32 down to 1x1: 64, 32, 16, 8, 4, 2, 1 along the long side.
        assert_eq!(scene.mips.len(), 7);
        assert_eq!((scene.mips[6].w, scene.mips[6].h), (1, 1));

        let opaque = dir.join("opaque.png");
        {
            let file = std::fs::File::create(&opaque).expect("create");
            let mut enc = png::Encoder::new(std::io::BufWriter::new(file), 8, 8);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc.write_header().expect("header");
            writer.write_image_data(&[255u8; 8 * 8 * 4]).expect("data");
        }
        // No hole of its own: a bare device, its screen cut out.
        let bare = load(&opaque).expect("loads as a device");
        assert_eq!(bare.meta.kind, SceneKind::Device);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A monitor-like opaque image: light frame, a flat grey screen with a
    /// darker text block in its middle, so the fill must route around it.
    fn device_image(w: u32, h: u32, screen: (u32, u32, u32, u32)) -> Vec<u8> {
        let mut px = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let inside = x >= screen.0
                    && x < screen.0 + screen.2
                    && y >= screen.1
                    && y < screen.1 + screen.3;
                let text = inside
                    && x > screen.0 + screen.2 / 3
                    && x < screen.0 + screen.2 * 2 / 3
                    && y > screen.1 + screen.3 / 3
                    && y < screen.1 + screen.3 * 2 / 3;
                let c: [u8; 4] = if text {
                    [250, 250, 250, 255]
                } else if inside {
                    [140, 135, 128, 255]
                } else {
                    [222, 218, 205, 255]
                };
                px.extend_from_slice(&c);
            }
        }
        px
    }

    #[test]
    fn a_device_screen_is_found_around_its_text() {
        // 600x500 image, screen 40..560 x 30..420 (aspect 1.33).
        let px = device_image(600, 500, (40, 30, 520, 390));
        let (cut, picture) = device_screen(&px, 600, 500);
        assert_eq!(cut, (40, 30, 520, 390));
        // Already 4:3: the picture fills it.
        assert_eq!(picture, (40, 30, 520, 390));
    }

    #[test]
    fn a_device_with_no_clear_screen_gets_the_fallback_box() {
        let px = vec![200u8; 400 * 300 * 4];
        let (cut, picture) = device_screen(&px, 400, 300);
        // A fill of the whole image is no screen: centred 73 % box.
        assert_eq!(cut.0, (400 - 292) / 2);
        assert_eq!(cut.2, 292);
        assert!(picture.0 >= cut.0 && picture.0 + picture.2 <= cut.0 + cut.2);
    }

    #[test]
    fn the_picture_is_fitted_at_four_to_three() {
        assert_eq!(fit_4_3((0, 0, 800, 800)), (0, 100, 800, 600));
        assert_eq!(fit_4_3((10, 20, 1600, 600)), (410, 20, 800, 600));
    }

    #[test]
    fn punching_clears_only_the_rect() {
        let mut px = vec![9u8; 8 * 8 * 4];
        punch(&mut px, 8, (2, 2, 3, 3));
        assert_eq!(px[(2 * 8 + 2) * 4 + 3], 0);
        assert_eq!(px[(4 * 8 + 4) * 4 + 3], 0);
        assert_eq!(px[(5 * 8 + 5) * 4 + 3], 9);
        assert_eq!(px[(2 * 8 + 1) * 4 + 3], 9);
    }

    #[test]
    fn the_library_sorts_devices_and_themes_and_skips_the_generic_bezel() {
        let root = std::env::temp_dir().join(format!("copperline-lib-{}", std::process::id()));
        let touch = |rel: &str| {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().expect("parent")).expect("dirs");
            std::fs::write(&p, b"x").expect("write");
        };
        touch("Devices/Commodore_C1084/assets/device.png");
        touch("Devices/Commodore_C1084/assets/device-led.png");
        touch("devices/Bezel/assets/device.png");
        touch("Devices/Amiga_A/assets/device.png");
        touch("Themes/Room_B/assets/overlay_flat_day.png");
        touch("Themes/Room_B/assets/bg.png");
        touch("scenes/Room_A/assets/overlay_flat_day.png");
        touch("Other/stray/device.png");
        let lib = scan_library(&root);
        let names = |v: &[PathBuf]| v.iter().map(|p| display_name(p)).collect::<Vec<_>>();
        assert_eq!(names(&lib.devices), ["Amiga_A", "Commodore_C1084"]);
        assert_eq!(names(&lib.themes), ["Room_A", "Room_B"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn flat_twins_are_dropped_and_looks_are_split_off() {
        let root = std::env::temp_dir().join(format!("copperline-twin-{}", std::process::id()));
        let touch = |rel: &str| {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().expect("parent")).expect("dirs");
            std::fs::write(&p, b"x").expect("write");
        };
        touch("scenes/Amiga 500.png");
        touch("scenes/Amiga 500 flat.png");
        touch("scenes/Amiga 500 curved.png");
        touch("scenes/Wall Neon Smoke.png");
        let lib = scan_library(&root);
        let names = |v: &[PathBuf]| v.iter().map(|p| display_name(p)).collect::<Vec<_>>();
        assert_eq!(
            names(&lib.themes),
            ["Amiga 500 curved", "Amiga 500 flat", "Wall Neon Smoke"]
        );
        assert_eq!(
            split_variant("Amiga 500 Plus curved"),
            ("Amiga 500 Plus".to_string(), Some("Curved".to_string()))
        );
        assert_eq!(
            split_variant("Wall Neon Smoke"),
            ("Wall Neon Smoke".to_string(), None)
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_dark_screen_is_told_from_a_dark_frame() {
        // Glass 21, frame 26: the loose tolerance leaks into the frame and
        // is rejected, the tight one finds the glass.
        let (w, h) = (400usize, 300usize);
        let mut px = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let glass = (40..360).contains(&x) && (30..270).contains(&y);
                let v = if glass { 21 } else { 26 };
                px[(y * w + x) * 4..][..4].copy_from_slice(&[v, v, v, 255]);
            }
        }
        let (cut, picture) = device_screen(&px, w as u32, h as u32);
        assert_eq!(cut, (40, 30, 320, 240));
        assert_eq!(picture, cut, "4:3 glass is filled edge to edge");
    }
}
