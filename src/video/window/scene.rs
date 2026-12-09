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
//! it. A scene hides the status bar under it.

use pixels::wgpu;
use std::path::Path;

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

/// What the placement needs to know about a loaded scene.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SceneMeta {
    pub(super) w: u32,
    pub(super) h: u32,
    /// The hole's bounding box in image pixels: x, y, width, height.
    pub(super) hole: (u32, u32, u32, u32),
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

/// The hole grown by [`HOLE_BLEED`] on every side, clamped to the image.
fn bled(hole: (u32, u32, u32, u32), w: u32, h: u32) -> (u32, u32, u32, u32) {
    let (x, y, hw, hh) = hole;
    let x0 = x.saturating_sub(HOLE_BLEED);
    let y0 = y.saturating_sub(HOLE_BLEED);
    let x1 = (x + hw + HOLE_BLEED).min(w);
    let y1 = (y + hh + HOLE_BLEED).min(h);
    (x0, y0, x1 - x0, y1 - y0)
}

/// Place an image of `image` pixels on a `surface`: the letterboxed rect
/// the image fills and the hole's rect inside it.
pub(super) fn layout_for(surface: (u32, u32), meta: &SceneMeta) -> Option<SceneLayout> {
    let (sw, sh) = (surface.0 as f32, surface.1 as f32);
    if sw < 1.0 || sh < 1.0 || meta.w == 0 || meta.h == 0 {
        return None;
    }
    let scale = (sw / meta.w as f32).min(sh / meta.h as f32);
    let (fw, fh) = (meta.w as f32 * scale, meta.h as f32 * scale);
    let (fx, fy) = ((sw - fw) * 0.5, (sh - fh) * 0.5);
    let (hx, hy, hw, hh) = bled(meta.hole, meta.w, meta.h);
    Some(SceneLayout {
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
    let hole = find_hole(&px, w, h).ok_or_else(|| {
        format!(
            "{}: no transparent hole found -- a scene needs a see-through screen \
             for the picture to show in",
            path.display()
        )
    })?;
    let mut mips = vec![Mip { w, h, px }];
    while let Some(last) = mips.last() {
        if last.w == 1 && last.h == 1 {
            break;
        }
        let next = next_mip(last);
        mips.push(next);
    }
    Ok(Scene {
        meta: SceneMeta { w, h, hole },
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
            backdrop: BackdropPass::new(),
        }
    }

    /// Install the backdrop shader's WGSL, or none.
    pub(super) fn set_backdrop(&mut self, source: Option<String>) {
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

    /// Where the scene lands on `surface`, or `None` with no scene.
    pub(super) fn layout(&self, surface: (u32, u32)) -> Option<SceneLayout> {
        layout_for(surface, self.meta.as_ref()?)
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

    /// Paint the whole target black, covering whatever the scaling pass
    /// put there: the scene's own margins and everything outside the hole
    /// belong to the scene.
    pub(super) fn clear(&self, encoder: &mut wgpu::CommandEncoder, target: &wgpu::TextureView) {
        let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("scene_clear"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
    }

    /// Fill the surface with the animated backdrop, if there is one: bring
    /// its small offscreen texture up to date when it is due, then draw it
    /// stretched across `surface`. Call after [`Self::clear`] and
    /// [`Self::prepare`].
    pub(super) fn draw_backdrop(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        surface: (u32, u32),
    ) {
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
        let Some(group) =
            backdrop.prepare(device, queue, encoder, bind_group_layout, sampler, surface)
        else {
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
        pass.set_viewport(0.0, 0.0, surface.0 as f32, surface.1 as f32, 0.0, 1.0);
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
        let err = load(&opaque).err().expect("no hole");
        assert!(err.contains("no transparent hole"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
