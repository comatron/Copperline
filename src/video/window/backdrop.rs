// SPDX-License-Identifier: GPL-3.0-or-later

//! The animated backdrop behind a scene (`[display] scene_backdrop`): a
//! small shader running behind a monitor cut out of a PNG, so the room
//! around it is alive.
//!
//! It is deliberately cheap, because the window may be redrawn many times
//! per emulated frame (beam racing presents every strip). The shader
//! renders into a small offscreen texture, at most [`MAX_FPS`] times a
//! second whatever the present rate, and every present only blits that
//! texture across the surface -- one textured quad. The scene image goes
//! over it, so the backdrop shows wherever the artwork is transparent.
//!
//! A backdrop is `"bokeh"` or `"aurora"` (built in), or the path of a
//! `.wgsl` file of your own; `docs/guide/configuration.md` has the
//! contract. Purely a presentation stage, like the scene itself.
//!
//! A custom shader may name a picture with a `// backdrop-image: FILE`
//! line near the top (PNG or JPEG, relative to the shader). The picture
//! reaches the shader as `@group(0) @binding(1) var backdrop_img:
//! texture_2d<f32>` with a filtering sampler at binding 2, and the
//! offscreen texture is then rendered as sharp as the surface (up to
//! [`SHARP_WIDTH`]) instead of the soft [`WIDTH`]. The shader redraws only
//! the few things that move; the rest is a single texture lookup.

use pixels::wgpu;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use zerocopy::IntoBytes as _;

use super::crt_shader::{poll_once, validate_wgsl_source};

const BOKEH_WGSL: &str = include_str!("shaders/backdrop_bokeh.wgsl");
const AURORA_WGSL: &str = include_str!("shaders/backdrop_aurora.wgsl");

/// Offscreen renders per second at most.
const MAX_FPS: f32 = 30.0;

/// The most a shader may ask for with `// backdrop-fps: N`: fast movement
/// (a bouncing ball) looks stepped at 30.
const MAX_FPS_CEILING: f32 = 60.0;

/// Width of the offscreen texture in pixels; the height follows the
/// surface's aspect. A backdrop is soft by nature.
const WIDTH: u32 = 960;

/// Widest offscreen texture for a sharp backdrop (one with a picture, or one
/// marked `// backdrop-sharp`): it follows the surface up to full HD. The
/// stretch to a 4K window is cheap, and a 4K render costs four times as much.
const SHARP_WIDTH: u32 = 1920;

/// Largest picture file read for a backdrop.
const MAX_IMAGE_BYTES: u64 = 64 * 1024 * 1024;

/// How far down a shader the `backdrop-image` line may sit.
const DIRECTIVE_LINES: usize = 40;

/// The texture's format. sRGB, like the surface, so shaders write linear.
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;

/// Largest custom backdrop shader read from disk.
const MAX_SHADER_BYTES: u64 = 1024 * 1024;

/// What a `scene_backdrop` value resolves to: the shader and, optionally,
/// the picture it draws on.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct BackdropSource {
    pub(super) wgsl: String,
    pub(super) image: Option<PathBuf>,
    /// Width of the offscreen texture, at most (the height follows the
    /// surface): the soft [`WIDTH`], or for a sharp backdrop -- one with a
    /// picture, or one marked `// backdrop-sharp` -- up to [`SHARP_WIDTH`],
    /// and never wider than its own picture.
    pub(super) width: u32,
    /// Offscreen renders per second at most: [`MAX_FPS`], or what a
    /// `// backdrop-fps: N` line asks for (up to [`MAX_FPS_CEILING`]).
    pub(super) fps: f32,
}

/// The file named by a `// backdrop-image: FILE` line in the first few
/// lines of a shader, if any.
fn image_directive(src: &str) -> Option<&str> {
    src.lines().take(DIRECTIVE_LINES).find_map(|line| {
        let rest = line.trim().strip_prefix("//")?.trim_start();
        let name = rest.strip_prefix("backdrop-image:")?.trim();
        (!name.is_empty()).then_some(name)
    })
}

/// The rate named by a `// backdrop-fps: N` line, if any.
fn fps_directive(src: &str) -> Option<f32> {
    src.lines().take(DIRECTIVE_LINES).find_map(|line| {
        let rest = line.trim().strip_prefix("//")?.trim_start();
        let n: f32 = rest.strip_prefix("backdrop-fps:")?.trim().parse().ok()?;
        n.is_finite().then_some(n.clamp(5.0, MAX_FPS_CEILING))
    })
}

/// Whether a `// backdrop-sharp` line sits in the first few lines of a shader.
fn sharp_directive(src: &str) -> bool {
    src.lines().take(DIRECTIVE_LINES).any(|line| {
        line.trim()
            .strip_prefix("//")
            .is_some_and(|r| r.trim() == "backdrop-sharp")
    })
}

/// Resolve a `scene_backdrop` value to WGSL source (and its picture, if the
/// shader names one): a built-in name, or the path of a shader file, checked
/// on the CPU before any GPU object is built.
pub(super) fn source_for(spec: &str) -> Result<BackdropSource, String> {
    let spec = spec.trim();
    let builtin = |wgsl: &str| BackdropSource {
        wgsl: wgsl.to_string(),
        image: None,
        width: WIDTH,
        fps: MAX_FPS,
    };
    match spec.to_ascii_lowercase().as_str() {
        "bokeh" => return Ok(builtin(BOKEH_WGSL)),
        "aurora" => return Ok(builtin(AURORA_WGSL)),
        _ => {}
    }
    if !spec.to_ascii_lowercase().ends_with(".wgsl") {
        return Err(format!(
            "scene_backdrop must be \"bokeh\", \"aurora\" or the path of a .wgsl file, got {spec:?}"
        ));
    }
    let path = Path::new(spec);
    let meta = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if meta.len() > MAX_SHADER_BYTES {
        return Err(format!(
            "{}: {} bytes is too large for a backdrop shader",
            path.display(),
            meta.len()
        ));
    }
    let src = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    validate_wgsl_source(&src).map_err(|e| format!("backdrop {}: {e}", path.display()))?;
    let image = match image_directive(&src) {
        None => None,
        Some(name) => {
            let img = path.parent().unwrap_or_else(|| Path::new("")).join(name);
            let ext = img
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            if !matches!(ext.as_str(), "png" | "jpg" | "jpeg") {
                return Err(format!(
                    "backdrop {}: backdrop-image must be a .png or .jpg file, got {name:?}",
                    path.display()
                ));
            }
            let m = std::fs::metadata(&img)
                .map_err(|e| format!("backdrop image {}: {e}", img.display()))?;
            if m.len() > MAX_IMAGE_BYTES {
                return Err(format!(
                    "backdrop image {}: {} bytes is too large",
                    img.display(),
                    m.len()
                ));
            }
            Some(img)
        }
    };
    let mut width = WIDTH;
    if image.is_some() || sharp_directive(&src) {
        width = SHARP_WIDTH;
        // A picture is never shown wider than it is: no gain in more pixels.
        if let Some((w, _)) = image
            .as_deref()
            .and_then(|img| image::image_dimensions(img).ok())
        {
            width = width.min(w.max(WIDTH));
        }
    }
    let fps = fps_directive(&src).unwrap_or(MAX_FPS);
    Ok(BackdropSource {
        wgsl: src,
        image,
        width,
        fps,
    })
}

/// The pipeline, the offscreen texture and what the blit needs.
struct State {
    pipeline: wgpu::RenderPipeline,
    uniforms: wgpu::Buffer,
    uniform_group: wgpu::BindGroup,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    size: (u32, u32),
    /// The backdrop's picture, kept alive while its bind group is in use.
    _image: Option<wgpu::Texture>,
    /// Binds the offscreen texture for the scene pass's textured quad.
    blit_group: wgpu::BindGroup,
    last_render: Option<Instant>,
}

pub(super) struct BackdropPass {
    source: Option<BackdropSource>,
    failed: bool,
    start: Instant,
    state: Option<State>,
}

/// Offscreen size for a surface: [`WIDTH`] across ([`SHARP_WIDTH`] for a
/// backdrop with a picture), never wider than the surface, the height
/// keeping the surface's aspect.
fn offscreen_size(surface: (u32, u32), cap: u32) -> (u32, u32) {
    let w = cap.min(surface.0).max(1);
    let h = ((u64::from(w) * u64::from(surface.1)) / u64::from(surface.0.max(1))).max(1) as u32;
    (w, h)
}

/// Decode a backdrop picture and upload it as an sRGB texture, scaled down
/// to `max_width` (and the device's texture limit) when it is larger.
fn load_image(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    path: &Path,
    max_width: u32,
) -> Result<wgpu::Texture, String> {
    let decoded = image::open(path)
        .map_err(|e| format!("backdrop image {}: {e}", path.display()))?
        .to_rgba8();
    let limit = device.limits().max_texture_dimension_2d;
    let (w, h) = decoded.dimensions();
    let target_w = max_width.min(limit).max(1);
    let rgba = if w > target_w || h > limit {
        let nw = w.min(target_w);
        let nh = ((u64::from(h) * u64::from(nw)) / u64::from(w.max(1))).clamp(1, u64::from(limit))
            as u32;
        image::imageops::resize(&decoded, nw, nh, image::imageops::FilterType::Lanczos3)
    } else {
        decoded
    };
    let (w, h) = rgba.dimensions();
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("backdrop_image"),
        size: wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMAT,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        rgba.as_raw(),
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(4 * w),
            rows_per_image: Some(h),
        },
        wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
    );
    Ok(texture)
}

impl BackdropPass {
    pub(super) fn new() -> Self {
        Self {
            source: None,
            failed: false,
            start: Instant::now(),
            state: None,
        }
    }

    /// Install a backdrop's WGSL (or none). Built on the next draw.
    pub(super) fn set_source(&mut self, source: Option<BackdropSource>) {
        // The same shader again (a scene was switched): keep what is built.
        if self.source == source {
            return;
        }
        self.source = source;
        self.failed = false;
        self.state = None;
    }

    pub(super) fn is_active(&self) -> bool {
        self.source.is_some() && !self.failed
    }

    fn build(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        blit_layout: &wgpu::BindGroupLayout,
        sampler: &wgpu::Sampler,
        surface: (u32, u32),
    ) -> Result<State, String> {
        let backdrop = self.source.as_ref().ok_or("no backdrop")?;
        let source = backdrop.wgsl.as_str();
        let size = offscreen_size(surface, backdrop.width);
        // The picture, decoded and uploaded before anything else can fail
        // on it. Downscaled to the offscreen width when it is larger, so a
        // 4K picture on a 1080p window is not sampled with aliasing.
        let image = match &backdrop.image {
            Some(path) => Some(load_image(device, queue, path, size.0)?),
            None => None,
        };
        let mut entries = vec![wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: wgpu::BufferSize::new(16),
            },
            count: None,
        }];
        if image.is_some() {
            entries.push(wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            });
            entries.push(wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            });
        }
        let uniform_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("backdrop_bgl"),
            entries: &entries,
        });
        // A custom shader can still fail pipeline validation (wrong
        // bindings, say), so the build runs inside an error scope.
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("backdrop"),
            source: wgpu::ShaderSource::Wgsl(std::borrow::Cow::Borrowed(source)),
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("backdrop_pl"),
            bind_group_layouts: &[Some(&uniform_layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("backdrop"),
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
                    format: FORMAT,
                    blend: Some(wgpu::BlendState::REPLACE),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            multiview_mask: None,
            cache: None,
        });
        if let Some(err) = poll_once(scope.pop()).flatten() {
            return Err(err.to_string());
        }
        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("backdrop_uniforms"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let image_view = image
            .as_ref()
            .map(|t| t.create_view(&wgpu::TextureViewDescriptor::default()));
        let image_sampler = image.as_ref().map(|_| {
            device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("backdrop_image_sampler"),
                address_mode_u: wgpu::AddressMode::ClampToEdge,
                address_mode_v: wgpu::AddressMode::ClampToEdge,
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            })
        });
        let mut group_entries = vec![wgpu::BindGroupEntry {
            binding: 0,
            resource: uniforms.as_entire_binding(),
        }];
        if let (Some(view), Some(sampler)) = (&image_view, &image_sampler) {
            group_entries.push(wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(view),
            });
            group_entries.push(wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::Sampler(sampler),
            });
        }
        let uniform_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("backdrop_ubg"),
            layout: &uniform_layout,
            entries: &group_entries,
        });
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("backdrop_texture"),
            size: wgpu::Extent3d {
                width: size.0,
                height: size.1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let blit_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("backdrop_blit_bg"),
            layout: blit_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(sampler),
                },
            ],
        });
        Ok(State {
            pipeline,
            uniforms,
            uniform_group,
            texture,
            view,
            size,
            _image: image,
            blit_group,
            last_render: None,
        })
    }

    /// Bring the offscreen texture up to date (building it first if need
    /// be) and hand back the bind group that blits it. `None` when there
    /// is no backdrop or it failed to build.
    pub(super) fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        blit_layout: &wgpu::BindGroupLayout,
        sampler: &wgpu::Sampler,
        surface: (u32, u32),
        hidden: Option<(f32, f32, f32, f32)>,
    ) -> Option<&wgpu::BindGroup> {
        if !self.is_active() || surface.0 == 0 || surface.1 == 0 {
            return None;
        }
        let (cap, fps) = self
            .source
            .as_ref()
            .map_or((WIDTH, MAX_FPS), |s| (s.width, s.fps));
        let wanted = offscreen_size(surface, cap);
        if self.state.as_ref().is_some_and(|s| s.size != wanted) {
            self.state = None;
        }
        if self.state.is_none() {
            match self.build(device, queue, blit_layout, sampler, surface) {
                Ok(state) => self.state = Some(state),
                Err(msg) => {
                    log::error!("[display] scene_backdrop: {msg}");
                    self.failed = true;
                    return None;
                }
            }
        }
        let now = Instant::now();
        let elapsed = now.duration_since(self.start).as_secs_f32();
        let state = self.state.as_mut()?;
        let due = state
            .last_render
            .is_none_or(|t| now.duration_since(t) >= Duration::from_secs_f32(0.85 / fps));
        if due {
            state.last_render = Some(now);
            let (w, h) = state.size;
            let t = [elapsed, w as f32 / h as f32, w as f32, h as f32];
            queue.write_buffer(&state.uniforms, 0, t.as_bytes());
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("backdrop_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &state.view,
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
            pass.set_pipeline(&state.pipeline);
            pass.set_bind_group(0, &state.uniform_group, &[]);
            // What a monitor covers is never seen: draw only the four
            // bands around it (left, right, above, below), so the shader
            // does not run for the pixels in the middle.
            let bands = visible_bands(state.size, surface, hidden);
            for (x, y, bw, bh) in bands {
                pass.set_scissor_rect(x, y, bw, bh);
                pass.draw(0..3, 0..1);
            }
        }
        let _ = &state.texture;
        Some(&state.blit_group)
    }
}

/// The parts of an offscreen texture of `size` pixels that must be drawn
/// when `hidden` (a rect in `surface` pixels) is covered by something
/// opaque: up to four bands around it, or the whole texture without one.
/// Rects are x, y, width, height in texture pixels, none empty.
fn visible_bands(
    size: (u32, u32),
    surface: (u32, u32),
    hidden: Option<(f32, f32, f32, f32)>,
) -> Vec<(u32, u32, u32, u32)> {
    let whole = vec![(0, 0, size.0, size.1)];
    let Some((hx, hy, hw, hh)) = hidden else {
        return whole;
    };
    if surface.0 == 0 || surface.1 == 0 || hw <= 0.0 || hh <= 0.0 {
        return whole;
    }
    let (kx, ky) = (
        size.0 as f32 / surface.0 as f32,
        size.1 as f32 / surface.1 as f32,
    );
    // Round the covered box inwards: a pixel half covered is still drawn.
    let x0 = ((hx * kx).ceil().max(0.0) as u32).min(size.0);
    let y0 = ((hy * ky).ceil().max(0.0) as u32).min(size.1);
    let x1 = (((hx + hw) * kx).floor().max(0.0) as u32).min(size.0);
    let y1 = (((hy + hh) * ky).floor().max(0.0) as u32).min(size.1);
    if x1 <= x0 || y1 <= y0 {
        return whole;
    }
    let mut bands = Vec::new();
    if x0 > 0 {
        bands.push((0, 0, x0, size.1));
    }
    if x1 < size.0 {
        bands.push((x1, 0, size.0 - x1, size.1));
    }
    if y0 > 0 {
        bands.push((x0, 0, x1 - x0, y0));
    }
    if y1 < size.1 {
        bands.push((x0, y1, x1 - x0, size.1 - y1));
    }
    bands
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_covered_middle_leaves_four_bands() {
        let bands = visible_bands((1000, 500), (1000, 500), Some((200.0, 50.0, 600.0, 400.0)));
        assert_eq!(
            bands,
            [
                (0, 0, 200, 500),
                (800, 0, 200, 500),
                (200, 0, 600, 50),
                (200, 450, 600, 50)
            ]
        );
        // No cover, or a cover outside the surface: the whole texture.
        assert_eq!(
            visible_bands((1000, 500), (1000, 500), None),
            [(0, 0, 1000, 500)]
        );
        assert_eq!(
            visible_bands((1000, 500), (1000, 500), Some((2000.0, 0.0, 10.0, 10.0))),
            [(0, 0, 1000, 500)]
        );
        // A smaller texture scales the cover with it.
        assert_eq!(
            visible_bands((500, 250), (1000, 500), Some((0.0, 0.0, 1000.0, 400.0))),
            [(0, 200, 500, 50)]
        );
    }

    #[test]
    fn the_builtin_backdrops_validate() {
        for (name, src) in [("bokeh", BOKEH_WGSL), ("aurora", AURORA_WGSL)] {
            if let Err(e) = validate_wgsl_source(src) {
                panic!("backdrop {name} failed validation:\n{e}");
            }
        }
    }

    #[test]
    fn builtin_names_resolve_and_junk_does_not() {
        assert_eq!(
            source_for(" Bokeh ").map(|b| b.wgsl).as_deref(),
            Ok(BOKEH_WGSL)
        );
        assert_eq!(
            source_for("aurora").map(|b| b.wgsl).as_deref(),
            Ok(AURORA_WGSL)
        );
        let err = source_for("fireworks").expect_err("unknown name");
        assert!(err.contains("bokeh") && err.contains(".wgsl"), "{err}");
        let err = source_for("/no/such/dir/backdrop.wgsl").expect_err("missing file");
        assert!(err.contains("backdrop.wgsl"), "{err}");
    }

    #[test]
    fn a_custom_backdrop_file_is_validated() {
        let dir = std::env::temp_dir().join(format!("copperline-backdrop-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let good = dir.join("good.wgsl");
        std::fs::write(&good, BOKEH_WGSL).expect("write");
        assert!(source_for(good.to_str().expect("utf8")).is_ok());
        let bad = dir.join("bad.wgsl");
        std::fs::write(&bad, "fn nope() {}").expect("write");
        assert!(source_for(bad.to_str().expect("utf8")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_offscreen_follows_the_surface_aspect_and_never_exceeds_it() {
        assert_eq!(offscreen_size((1920, 1080), WIDTH), (960, 540));
        assert_eq!(offscreen_size((3840, 2160), WIDTH), (960, 540));
        assert_eq!(offscreen_size((1000, 1000), WIDTH), (960, 960));
        // A surface narrower than the cap is not upscaled.
        assert_eq!(offscreen_size((400, 300), WIDTH), (400, 300));
        assert_eq!(offscreen_size((0, 0), WIDTH), (1, 1));
    }

    #[test]
    fn a_backdrop_with_a_picture_renders_as_sharp_as_the_surface() {
        assert_eq!(offscreen_size((1920, 1080), SHARP_WIDTH), (1920, 1080));
        assert_eq!(offscreen_size((1600, 900), SHARP_WIDTH), (1600, 900));
        assert_eq!(offscreen_size((3840, 2160), SHARP_WIDTH), (1920, 1080));
        // Wider than 4K is capped, keeping the aspect.
        assert_eq!(offscreen_size((7680, 4320), SHARP_WIDTH), (1920, 1080));
    }

    #[test]
    fn the_fps_directive_is_read_and_capped() {
        assert_eq!(fps_directive("// backdrop-fps: 60\nfn a() {}"), Some(60.0));
        assert_eq!(fps_directive("// backdrop-fps: 240\n"), Some(60.0));
        assert_eq!(fps_directive("// backdrop-fps: 1\n"), Some(5.0));
        assert_eq!(fps_directive("// backdrop-fps: fast\n"), None);
        assert_eq!(fps_directive("fn a() {}\n"), None);
    }

    #[test]
    fn the_sharp_directive_is_found_near_the_top_only() {
        assert!(sharp_directive("// backdrop-sharp\nfn a() {}"));
        assert!(!sharp_directive("fn a() {}\n// backdrop-sharp-ish"));
        let late = format!("{}// backdrop-sharp\n", "\n".repeat(60));
        assert!(!sharp_directive(&late));
    }

    #[test]
    fn the_image_directive_is_found_near_the_top_only() {
        assert_eq!(
            image_directive("// backdrop-image: room.png\nfn a() {}"),
            Some("room.png")
        );
        assert_eq!(
            image_directive("//backdrop-image:  my room.jpg  \n"),
            Some("my room.jpg")
        );
        assert_eq!(
            image_directive("// licence\n// more\n// backdrop-image: x.png"),
            Some("x.png")
        );
        assert_eq!(image_directive("// backdrop-image:\n"), None);
        assert_eq!(image_directive("fn a() {} // backdrop-image: x.png"), None);
        let late = format!("{}// backdrop-image: x.png\n", "\n".repeat(60));
        assert_eq!(image_directive(&late), None);
    }

    #[test]
    fn a_backdrop_picture_must_exist_and_be_a_png_or_jpeg() {
        let dir =
            std::env::temp_dir().join(format!("copperline-backdrop-img-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let with = |name: &str| format!("// backdrop-image: {name}\n{BOKEH_WGSL}");
        let shader = dir.join("pic.wgsl");
        std::fs::write(&shader, with("room.png")).expect("write");
        let err = source_for(shader.to_str().expect("utf8")).expect_err("picture missing");
        assert!(err.contains("room.png"), "{err}");
        std::fs::write(dir.join("room.png"), b"not really a png").expect("write");
        let ok = source_for(shader.to_str().expect("utf8")).expect("picture present");
        assert_eq!(ok.image, Some(dir.join("room.png")));
        std::fs::write(&shader, with("room.gif")).expect("write");
        let err = source_for(shader.to_str().expect("utf8")).expect_err("wrong type");
        assert!(err.contains(".png or .jpg"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
