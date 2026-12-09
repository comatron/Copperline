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

use pixels::wgpu;
use std::path::Path;
use std::time::{Duration, Instant};
use zerocopy::IntoBytes as _;

use super::crt_shader::{poll_once, validate_wgsl_source};

const BOKEH_WGSL: &str = include_str!("shaders/backdrop_bokeh.wgsl");
const AURORA_WGSL: &str = include_str!("shaders/backdrop_aurora.wgsl");

/// Offscreen renders per second at most.
const MAX_FPS: f32 = 30.0;

/// Width of the offscreen texture in pixels; the height follows the
/// surface's aspect. A backdrop is soft by nature.
const WIDTH: u32 = 960;

/// The texture's format. sRGB, like the surface, so shaders write linear.
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;

/// Largest custom backdrop shader read from disk.
const MAX_SHADER_BYTES: u64 = 1024 * 1024;

/// Resolve a `scene_backdrop` value to WGSL source: a built-in name, or
/// the path of a shader file, checked on the CPU before any GPU object is
/// built.
pub(super) fn source_for(spec: &str) -> Result<String, String> {
    let spec = spec.trim();
    match spec.to_ascii_lowercase().as_str() {
        "bokeh" => return Ok(BOKEH_WGSL.to_string()),
        "aurora" => return Ok(AURORA_WGSL.to_string()),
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
    Ok(src)
}

/// The pipeline, the offscreen texture and what the blit needs.
struct State {
    pipeline: wgpu::RenderPipeline,
    uniforms: wgpu::Buffer,
    uniform_group: wgpu::BindGroup,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    size: (u32, u32),
    /// Binds the offscreen texture for the scene pass's textured quad.
    blit_group: wgpu::BindGroup,
    last_render: Option<Instant>,
}

pub(super) struct BackdropPass {
    source: Option<String>,
    failed: bool,
    start: Instant,
    state: Option<State>,
}

/// Offscreen size for a surface: [`WIDTH`] across (never wider than the
/// surface), the height keeping the surface's aspect.
fn offscreen_size(surface: (u32, u32)) -> (u32, u32) {
    let w = WIDTH.min(surface.0).max(1);
    let h = ((u64::from(w) * u64::from(surface.1)) / u64::from(surface.0.max(1))).max(1) as u32;
    (w, h)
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
    pub(super) fn set_source(&mut self, source: Option<String>) {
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
        blit_layout: &wgpu::BindGroupLayout,
        sampler: &wgpu::Sampler,
        surface: (u32, u32),
    ) -> Result<State, String> {
        let source = self.source.as_deref().ok_or("no backdrop")?;
        let uniform_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("backdrop_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(16),
                },
                count: None,
            }],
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
        let uniform_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("backdrop_ubg"),
            layout: &uniform_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniforms.as_entire_binding(),
            }],
        });
        let size = offscreen_size(surface);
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
    ) -> Option<&wgpu::BindGroup> {
        if !self.is_active() || surface.0 == 0 || surface.1 == 0 {
            return None;
        }
        let wanted = offscreen_size(surface);
        if self.state.as_ref().is_some_and(|s| s.size != wanted) {
            self.state = None;
        }
        if self.state.is_none() {
            match self.build(device, blit_layout, sampler, surface) {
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
            .is_none_or(|t| now.duration_since(t) >= Duration::from_secs_f32(1.0 / MAX_FPS));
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
            pass.draw(0..3, 0..1);
        }
        let _ = &state.texture;
        Some(&state.blit_group)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(source_for(" Bokeh ").as_deref(), Ok(BOKEH_WGSL));
        assert_eq!(source_for("aurora").as_deref(), Ok(AURORA_WGSL));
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
        assert_eq!(offscreen_size((1920, 1080)), (960, 540));
        assert_eq!(offscreen_size((3840, 2160)), (960, 540));
        assert_eq!(offscreen_size((1000, 1000)), (960, 960));
        // A surface narrower than the cap is not upscaled.
        assert_eq!(offscreen_size((400, 300)), (400, 300));
        assert_eq!(offscreen_size((0, 0)), (1, 1));
    }
}
