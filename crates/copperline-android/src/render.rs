// SPDX-License-Identifier: GPL-3.0-or-later

//! The picture on the GPU: the machine's frame becomes a texture and one
//! pass draws it to the surface, fitted at 4:3, through the Lottes CRT
//! shader (the same file the desktop build uses) or untouched.

use anyhow::{anyhow, Result};
use ndk::native_window::NativeWindow;
use raw_window_handle::{
    AndroidDisplayHandle, AndroidNdkWindowHandle, RawDisplayHandle, RawWindowHandle,
};
use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

const SCENE_WGSL: &str = include_str!("../../../src/video/window/shaders/scene.wgsl");

/// Which artwork goes around the picture.
#[derive(Clone, Debug, PartialEq)]
pub struct SceneSpec {
    /// The PNG: a monitor or a whole-window bezel. None: backdrop only.
    pub image: Option<PathBuf>,
    /// A backdrop shader (`.wgsl`, picture named by its first lines) shown
    /// behind a monitor.
    pub backdrop: Option<PathBuf>,
}

/// The artwork on the GPU: the image over the picture, and the backdrop
/// behind it.
struct SceneLayer {
    pipeline: wgpu::RenderPipeline,
    bind: wgpu::BindGroup,
    _texture: wgpu::Texture,
    w: u32,
    h: u32,
    hole: (u32, u32, u32, u32),
    /// A whole-window theme: drawn zoomed to cover the surface, the picture in its hole.
    theme: bool,
}

struct BackdropLayer {
    pipeline: wgpu::RenderPipeline,
    bind: wgpu::BindGroup,
    uniforms: wgpu::Buffer,
    start: Instant,
    _image: wgpu::Texture,
}

const LOTTES_WGSL: &str = include_str!("../../../assets/shaders/crt-lottes.wgsl");
const UNIFORM_BYTES: u64 = 64;
/// The machine's frame: BGRA in memory is 0x00RRGGBB in a little-endian u32.
const FRAME_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8UnormSrgb;

struct Frame {
    texture: wgpu::Texture,
    bind: wgpu::BindGroup,
    w: u32,
    h: u32,
}

pub struct Renderer {
    // Declared first so the surface goes before the window it draws on.
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    uniforms: wgpu::Buffer,
    frame: Option<Frame>,
    scene: Option<SceneLayer>,
    backdrop: Option<BackdropLayer>,
    window: NativeWindow,
}

impl Renderer {
    pub fn new(window: NativeWindow, spec: Option<&SceneSpec>) -> Result<Self> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::VULKAN | wgpu::Backends::GL,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let handle = AndroidNdkWindowHandle::new(window.ptr().cast());
        // SAFETY: the window is kept alive in `self` and dropped after the surface.
        let surface = unsafe {
            instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
                raw_display_handle: Some(RawDisplayHandle::Android(AndroidDisplayHandle::new())),
                raw_window_handle: RawWindowHandle::AndroidNdk(handle),
            })
        }?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            compatible_surface: Some(&surface),
            apply_limit_buckets: false,
        }))
        .map_err(|e| anyhow!("no GPU adapter: {e}"))?;
        log::info!("GPU: {:?}", adapter.get_info().name);
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                required_limits: adapter.limits(),
                ..wgpu::DeviceDescriptor::default()
            }))?;

        device.on_uncaptured_error(Arc::new(|e: wgpu::Error| log::error!("GPU: {e}")));
        let (w, h) = (window.width().max(1) as u32, window.height().max(1) as u32);
        let caps = surface.get_capabilities(&adapter);
        let mut config = surface
            .get_default_config(&adapter, w, h)
            .ok_or_else(|| anyhow!("the surface has no usable format"))?;
        if let Some(srgb) = caps.formats.iter().copied().find(|f| f.is_srgb()) {
            config.format = srgb;
        }
        // The newest frame wins when the display is late; one frame in flight.
        config.present_mode = if caps.present_modes.contains(&wgpu::PresentMode::Mailbox) {
            wgpu::PresentMode::Mailbox
        } else {
            wgpu::PresentMode::Fifo
        };
        config.desired_maximum_frame_latency = 1;
        surface.configure(&device, &config);

        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("layout"),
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
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(UNIFORM_BYTES),
                    },
                    count: None,
                },
            ],
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("lottes"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(LOTTES_WGSL)),
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("pipeline_layout"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("picture"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: config.format,
                    blend: Some(wgpu::BlendState::REPLACE),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            multiview_mask: None,
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("uniforms"),
            size: UNIFORM_BYTES,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let scene = spec.and_then(|spec| {
            let image = spec.image.as_ref()?;
            match SceneLayer::new(&device, &queue, &config, image) {
                Ok(layer) => Some(layer),
                Err(e) => {
                    log::error!("scene unavailable: {e:#}");
                    None
                }
            }
        });
        // A backdrop sits behind a monitor, or alone; a whole-window theme has none.
        let backdrop = spec
            .and_then(|spec| spec.backdrop.as_deref())
            .filter(|_| !scene.as_ref().is_some_and(|sc| sc.theme))
            .and_then(
                |path| match BackdropLayer::new(&device, &queue, &config, path) {
                    Ok(b) => Some(b),
                    Err(e) => {
                        log::error!("backdrop unavailable: {e:#}");
                        None
                    }
                },
            );
        Ok(Self {
            scene,
            backdrop,
            surface,
            device,
            queue,
            config,
            pipeline,
            layout,
            sampler,
            uniforms,
            frame: None,
            window,
        })
    }

    fn frame_for(&mut self, w: u32, h: u32) -> &Frame {
        if self.frame.as_ref().is_none_or(|f| f.w != w || f.h != h) {
            let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("machine_frame"),
                size: wgpu::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: FRAME_FORMAT,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("frame_bind"),
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: self.uniforms.as_entire_binding(),
                    },
                ],
            });
            self.frame = Some(Frame {
                texture,
                bind,
                w,
                h,
            });
        }
        self.frame.as_ref().unwrap()
    }

    /// Draw one frame (`w` x `h`, 0x00RRGGBB per pixel). `strength` is the
    /// CRT effect, 0 (the plain picture) to 1.
    pub fn draw(
        &mut self,
        pixels: &[u32],
        w: usize,
        h: usize,
        strength: f32,
        picture: Option<(f32, f32, f32, f32)>,
    ) {
        if w == 0 || h == 0 || pixels.len() < w * h {
            return;
        }
        let (sw, sh) = (
            self.window.width().max(1) as u32,
            self.window.height().max(1) as u32,
        );
        if (sw, sh) != (self.config.width, self.config.height) {
            self.config.width = sw;
            self.config.height = sh;
            self.surface.configure(&self.device, &self.config);
        }
        let (w32, h32) = (w as u32, h as u32);
        self.frame_for(w32, h32);
        // SAFETY: a u32 slice viewed as its bytes.
        let bytes = unsafe { std::slice::from_raw_parts(pixels.as_ptr().cast::<u8>(), w * h * 4) };
        let frame = self.frame.as_ref().unwrap();
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &frame.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            bytes,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w32 * 4),
                rows_per_image: Some(h32),
            },
            wgpu::Extent3d {
                width: w32,
                height: h32,
                depth_or_array_layers: 1,
            },
        );

        // Where the picture goes: the app's rect, else 4:3 centred. With a
        // scene the artwork is scaled so its screen lands on that rect.
        let (fw, fh) = (sw as f32, sh as f32);
        let (px, py, pw, ph) = picture
            .filter(|r| r.2 > 1.0 && r.3 > 1.0)
            .unwrap_or_else(|| {
                let (tw, th) = if fw * 3.0 >= fh * 4.0 {
                    (fh * 4.0 / 3.0, fh)
                } else {
                    (fw, fw * 3.0 / 4.0)
                };
                ((fw - tw) / 2.0, (fh - th) / 2.0, tw, th)
            });
        let (ox, oy, tw, th, art) = match &self.scene {
            // A whole-window theme covers the surface (zoomed, cropped, never
            // repeated); the picture sits in its hole wherever that lands.
            Some(sc) if sc.theme => {
                let scale = (fw / sc.w as f32).max(fh / sc.h as f32);
                let (aw, ah) = (sc.w as f32 * scale, sc.h as f32 * scale);
                let (ax, ay) = ((fw - aw) / 2.0, (fh - ah) / 2.0);
                (
                    ax + sc.hole.0 as f32 * scale,
                    ay + sc.hole.1 as f32 * scale,
                    sc.hole.2 as f32 * scale,
                    sc.hole.3 as f32 * scale,
                    Some((ax, ay, aw, ah)),
                )
            }
            Some(sc) => {
                let scale = pw / sc.hole.2 as f32;
                let fit_x = px - sc.hole.0 as f32 * scale;
                let fit_y = py + (ph - sc.hole.3 as f32 * scale) / 2.0 - sc.hole.1 as f32 * scale;
                (
                    fit_x + sc.hole.0 as f32 * scale,
                    fit_y + sc.hole.1 as f32 * scale,
                    sc.hole.2 as f32 * scale,
                    sc.hole.3 as f32 * scale,
                    Some((fit_x, fit_y, sc.w as f32 * scale, sc.h as f32 * scale)),
                )
            }
            None => (px, py, pw, ph, None),
        };
        // Two woven rows per beam line.
        let lines = (h as f32 / 2.0).max(1.0);
        let uniforms: [f32; 16] = [
            0.0, 0.0, 1.0, 1.0, // src_rect: the whole frame
            tw, th, w as f32, h as f32, // viewport size, source texels
            strength, lines, 0.0, 0.0, // strength, beam lines
            0.0, 0.0, 0.0, 0.0,
        ];
        let mut raw = [0u8; 64];
        for (chunk, v) in raw.chunks_exact_mut(4).zip(uniforms) {
            chunk.copy_from_slice(&v.to_ne_bytes());
        }
        self.queue.write_buffer(&self.uniforms, 0, &raw);
        if let Some(bd) = self.backdrop.as_ref() {
            let t: [f32; 4] = [bd.start.elapsed().as_secs_f32(), fw / fh, fw, fh];
            let mut raw = [0u8; 16];
            for (chunk, v) in raw.chunks_exact_mut(4).zip(t) {
                chunk.copy_from_slice(&v.to_ne_bytes());
            }
            self.queue.write_buffer(&bd.uniforms, 0, &raw);
        }

        let target = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t)
            | wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.surface.configure(&self.device, &self.config);
                return;
            }
            _ => return,
        };
        let view = target
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("frame"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("picture"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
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
            if let Some(bd) = self.backdrop.as_ref() {
                pass.set_pipeline(&bd.pipeline);
                pass.set_bind_group(0, &bd.bind, &[]);
                pass.set_viewport(0.0, 0.0, fw, fh, 0.0, 1.0);
                pass.draw(0..3, 0..1);
            }
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &frame.bind, &[]);
            pass.set_viewport(ox, oy, tw, th, 0.0, 1.0);
            pass.draw(0..3, 0..1);
            if let (Some(sc), Some((ax, ay, aw, ah))) = (&self.scene, art) {
                pass.set_pipeline(&sc.pipeline);
                pass.set_bind_group(0, &sc.bind, &[]);
                pass.set_viewport(ax, ay, aw, ah, 0.0, 1.0);
                pass.draw(0..3, 0..1);
            }
        }
        self.queue.submit(Some(encoder.finish()));
        self.queue.present(target);
    }
}

impl SceneLayer {
    fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        config: &wgpu::SurfaceConfiguration,
        image: &std::path::Path,
    ) -> Result<Self> {
        let scene = crate::scene::load(image).map_err(|e| anyhow!(e))?;
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("scene_texture"),
            size: wgpu::Extent3d {
                width: scene.w,
                height: scene.h,
                depth_or_array_layers: 1,
            },
            mip_level_count: scene.mips.len() as u32,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        for (level, mip) in scene.mips.iter().enumerate() {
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
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene_layout"),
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
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("scene_bind"),
            layout: &layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(SCENE_WGSL)),
        });
        let pipeline = fullscreen_pipeline(
            device,
            &module,
            &layout,
            config.format,
            Some(wgpu::BlendState::ALPHA_BLENDING),
            "scene",
        );
        Ok(Self {
            pipeline,
            bind,
            _texture: texture,
            w: scene.w,
            h: scene.h,
            hole: scene.hole,
            theme: !scene.device,
        })
    }
}

impl BackdropLayer {
    fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        config: &wgpu::SurfaceConfiguration,
        path: &std::path::Path,
    ) -> Result<Self> {
        let src = std::fs::read_to_string(path)?;
        let name = src.lines().take(40).find_map(|l| {
            l.trim()
                .strip_prefix("//")?
                .trim_start()
                .strip_prefix("backdrop-image:")
                .map(|n| n.trim().to_string())
        });
        let mut rgba = match name {
            Some(name) => {
                let img_path = path
                    .parent()
                    .unwrap_or_else(|| std::path::Path::new(""))
                    .join(name);
                image::open(&img_path)?.to_rgba8()
            }
            // A procedural backdrop names no picture: a white texel stands in.
            None => image::RgbaImage::from_pixel(1, 1, image::Rgba([255, 255, 255, 255])),
        };
        let limit = device.limits().max_texture_dimension_2d;
        let (iw, ih) = rgba.dimensions();
        if iw > limit || ih > limit {
            let k = (limit as f32 / iw.max(ih) as f32).min(1.0);
            rgba = image::imageops::resize(
                &rgba,
                ((iw as f32 * k) as u32).max(1),
                ((ih as f32 * k) as u32).max(1),
                image::imageops::FilterType::Triangle,
            );
        }
        let (iw, ih) = rgba.dimensions();
        let image = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("backdrop_image"),
            size: wgpu::Extent3d {
                width: iw,
                height: ih,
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
                texture: &image,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            rgba.as_raw(),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(iw * 4),
                rows_per_image: Some(ih),
            },
            wgpu::Extent3d {
                width: iw,
                height: ih,
                depth_or_array_layers: 1,
            },
        );
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("backdrop_uniforms"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("backdrop_layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT | wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(16),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let view = image.create_view(&wgpu::TextureViewDescriptor::default());
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("backdrop_bind"),
            layout: &layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: uniforms.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("backdrop"),
            source: wgpu::ShaderSource::Wgsl(Cow::Owned(src)),
        });
        let pipeline = fullscreen_pipeline(
            device,
            &module,
            &layout,
            config.format,
            Some(wgpu::BlendState::REPLACE),
            "backdrop",
        );
        Ok(Self {
            pipeline,
            bind,
            uniforms,
            start: Instant::now(),
            _image: image,
        })
    }
}

fn fullscreen_pipeline(
    device: &wgpu::Device,
    module: &wgpu::ShaderModule,
    layout: &wgpu::BindGroupLayout,
    format: wgpu::TextureFormat,
    blend: Option<wgpu::BlendState>,
    label: &str,
) -> wgpu::RenderPipeline {
    let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some(label),
        bind_group_layouts: &[Some(layout)],
        immediate_size: 0,
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(&pl),
        vertex: wgpu::VertexState {
            module,
            entry_point: Some("vs_main"),
            buffers: &[],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some("fs_main"),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend,
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        multiview_mask: None,
        cache: None,
    })
}
