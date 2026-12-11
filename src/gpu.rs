// GPU drawing with wgpu (Vulkan, OpenGL fallback).
use std::sync::Arc;

use winit::window::Window;

use crate::decode::Decoded;

/// Images up to this size (both sides) are pixel art: enlarged with square pixels.
const PIXEL_ART_MAX: u32 = 256;

pub struct Gpu {
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
}

impl Gpu {
    /// Largest texture width or height
    pub fn max_texture_side(&self) -> u32 {
        self.device.limits().max_texture_dimension_2d
    }

    /// Created before the window exists, in parallel with decoding the first image.
    /// Vulkan first; OpenGL only when there is no Vulkan driver (starting both costs ~50 ms).
    pub async fn new() -> Result<Gpu, String> {
        let mut last_error = String::from("no GPU found");
        for backends in [wgpu::Backends::VULKAN, wgpu::Backends::GL] {
            match Self::with_backends(backends).await {
                Ok(g) => return Ok(g),
                Err(e) => last_error = e,
            }
        }
        Err(last_error)
    }

    async fn with_backends(backends: wgpu::Backends) -> Result<Gpu, String> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor { backends, ..wgpu::InstanceDescriptor::new_without_display_handle() });
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: if crate::settings::current().bool("PreferDedicatedGpu") {
                    wgpu::PowerPreference::HighPerformance
                } else {
                    wgpu::PowerPreference::LowPower
                },
                force_fallback_adapter: false,
                compatible_surface: None,
                apply_limit_buckets: false,
            })
            .await
            .map_err(|e| e.to_string())?;
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("lumaris"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default().using_resolution(adapter.limits()),
                memory_hints: wgpu::MemoryHints::MemoryUsage,
                trace: wgpu::Trace::Off,
                experimental_features: wgpu::ExperimentalFeatures::disabled(),
            })
            .await
            .map_err(|e| e.to_string())?;
        Ok(Gpu { instance, adapter, device, queue })
    }
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Uniforms {
    rect: [f32; 4],
    viewport: [f32; 2],
    tex_size: [f32; 2],
    zoom: f32,
    mode: u32,
    lod: f32,
    /// checkerboard square size behind transparent parts (0 = none)
    checker: f32,
    /// rotation (bits 0-1, 90° steps clockwise) and horizontal flip (bit 2)
    orient: u32,
    alpha: f32,
    pad: [f32; 2],
}

/// An image drawn over the main image at a fixed position (menus)
struct Overlay {
    bind_group: wgpu::BindGroup,
    uniforms: wgpu::Buffer,
    rect: [f32; 4],
    size: (u32, u32),
}

struct ImageTexture {
    bind_group: wgpu::BindGroup,
    view: wgpu::TextureView,
    texture: wgpu::Texture,
    mips: u32,
    /// texture size
    tex_w: u32,
    tex_h: u32,
    /// image size it represents
    width: u32,
    height: u32,
    vector: bool,
}

/// The previous image during a transition: texture, rectangle, zoom, orientation, and the window
/// size it was drawn in
type Previous = (ImageTexture, [f32; 4], f64, u32, (f32, f32));

pub struct Renderer {
    gpu: Gpu,
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    pipeline: wgpu::RenderPipeline,
    /// adds both images of a transition up in the `mix` layer
    mix_pipeline: wgpu::RenderPipeline,
    /// layer of a transition that blends both images (window size): texture, bind group, size
    mix: Option<(wgpu::Texture, wgpu::BindGroup, (u32, u32))>,
    mix_uniforms: wgpu::Buffer,
    mip_pipeline: wgpu::RenderPipeline,
    premultiply_pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    mip_layout: wgpu::BindGroupLayout,
    uniforms: wgpu::Buffer,
    linear: wgpu::Sampler,
    nearest: wgpu::Sampler,
    image: Option<ImageTexture>,
    /// the previous image while fading to the new one: texture, position, zoom, orientation
    /// (and the window size it was drawn in)
    previous: Option<Previous>,
    previous_uniforms: wgpu::Buffer,
    last_draw: ([f32; 4], f64, u32),
    overlays: Vec<Overlay>,
    background: wgpu::Color,
    transparent: bool,
    pixel_art: (bool, u32),
    checkerboard: bool,
}

impl Renderer {
    pub fn new(gpu: Gpu, window: Arc<Window>) -> Result<Renderer, String> {
        let surface = gpu.instance.create_surface(window.clone()).map_err(|e| e.to_string())?;
        let caps = surface.get_capabilities(&gpu.adapter);
        if caps.formats.is_empty() {
            return Err("the GPU cannot draw to this window".into());
        }
        // filter in the image's own (gamma) space, like other image viewers: no sRGB conversion
        let format = caps.formats.iter().copied().find(|f| !f.is_srgb()).unwrap_or(caps.formats[0]);
        // see-through window: needs a compositor that takes premultiplied alpha from Vulkan/GL
        if std::env::var_os("LUMARIS_DEBUG_TIMING").is_some() {
            eprintln!(
                "lumaris: {:?} {:?}, alpha modes {:?}",
                gpu.adapter.get_info().backend,
                gpu.adapter.get_info().name,
                caps.alpha_modes
            );
        }
        let transparent = caps.alpha_modes.contains(&wgpu::CompositeAlphaMode::PreMultiplied);
        let alpha_mode = if transparent { wgpu::CompositeAlphaMode::PreMultiplied } else { caps.alpha_modes[0] };
        let size = window.inner_size();
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: wgpu::PresentMode::AutoVsync,
            desired_maximum_frame_latency: 2,
            alpha_mode,
            view_formats: vec![],
            color_space: wgpu::SurfaceColorSpace::Auto,
        };
        surface.configure(&gpu.device, &config);

        let device = &gpu.device;
        let tex_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let sampler_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("image"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                tex_entry(1),
                sampler_entry(2),
                sampler_entry(3),
            ],
        });
        let mip_layout = device
            .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("mip"), entries: &[tex_entry(0), sampler_entry(1)] });

        let pipeline = make_pipeline(
            device,
            &layout,
            wgpu::include_wgsl!("shader.wgsl"),
            "vs_main",
            "fs_main",
            format,
            Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
        );
        // transitions: both images added up in a layer of their own (weights add up to 1)
        let add = wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::One,
            operation: wgpu::BlendOperation::Add,
        };
        let mix_pipeline = make_pipeline(
            device,
            &layout,
            wgpu::include_wgsl!("shader.wgsl"),
            "vs_main",
            "fs_main",
            format,
            Some(wgpu::BlendState { color: add, alpha: add }),
        );
        let mip_pipeline =
            make_pipeline(device, &mip_layout, wgpu::include_wgsl!("mip.wgsl"), "vs_full", "fs_mip", wgpu::TextureFormat::Rgba8Unorm, None);

        let premultiply_pipeline = make_pipeline(
            device,
            &mip_layout,
            wgpu::include_wgsl!("mip.wgsl"),
            "vs_full",
            "fs_premultiply",
            wgpu::TextureFormat::Rgba8Unorm,
            None,
        );

        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("uniforms"),
            size: std::mem::size_of::<Uniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let sampler = |filter| {
            device.create_sampler(&wgpu::SamplerDescriptor {
                address_mode_u: wgpu::AddressMode::ClampToEdge,
                address_mode_v: wgpu::AddressMode::ClampToEdge,
                mag_filter: filter,
                min_filter: filter,
                mipmap_filter: if filter == wgpu::FilterMode::Linear {
                    wgpu::MipmapFilterMode::Linear
                } else {
                    wgpu::MipmapFilterMode::Nearest
                },
                ..Default::default()
            })
        };
        let previous_uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("previous uniforms"),
            size: std::mem::size_of::<Uniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mix_uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("mix uniforms"),
            size: std::mem::size_of::<Uniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let linear = sampler(wgpu::FilterMode::Linear);
        let nearest = sampler(wgpu::FilterMode::Nearest);

        Ok(Renderer {
            gpu,
            window,
            surface,
            config,
            pipeline,
            mix_pipeline,
            mix: None,
            mix_uniforms,
            mip_pipeline,
            premultiply_pipeline,
            layout,
            mip_layout,
            uniforms,
            linear,
            nearest,
            image: None,
            previous: None,
            previous_uniforms,
            last_draw: ([0.0; 4], 1.0, 0),
            overlays: Vec::new(),
            background: wgpu::Color::BLACK,
            transparent,
            pixel_art: (true, PIXEL_ART_MAX),
            checkerboard: false,
        })
    }

    /// Sharp square pixels when enlarging images up to `max` pixels wide and high
    pub fn set_pixel_art(&mut self, enabled: bool, max: u32) {
        self.pixel_art = (enabled, max);
    }

    /// Checkerboard behind transparent image parts
    pub fn set_checkerboard(&mut self, on: bool) {
        self.checkerboard = on;
    }

    /// true when the window can be see-through
    pub fn transparent(&self) -> bool {
        self.transparent
    }

    /// Background colour (0..1) and how much it covers the desktop (0 = see-through, 1 = solid).
    /// Without transparency support the background is solid.
    pub fn set_background(&mut self, rgb: [f64; 3], opacity: f64) {
        let a = if self.transparent { opacity.clamp(0.0, 1.0) } else { 1.0 };
        self.background = wgpu::Color { r: rgb[0] * a, g: rgb[1] * a, b: rgb[2] * a, a };
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 || (width == self.config.width && height == self.config.height) {
            return;
        }
        self.config.width = width;
        self.config.height = height;
        self.surface.configure(&self.gpu.device, &self.config);
    }

    /// Uploads the image and builds its mipmaps on the GPU.
    pub fn set_image(&mut self, img: &Decoded) {
        self.upload(img.pixel_width, img.pixel_height, &img.rgba, (img.width, img.height), img.vector.is_some());
    }

    /// Like set_image, but keeps the current image for a transition (render with `transition`).
    pub fn set_image_keeping_previous(&mut self, img: &Decoded) {
        if let Some(old) = self.image.take() {
            let bind_group = self.gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("previous"),
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: self.previous_uniforms.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&old.view) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.linear) },
                    wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::Sampler(&self.nearest) },
                ],
            });
            let (rect, zoom, orient) = self.last_draw;
            let window = (self.config.width as f32, self.config.height as f32);
            self.previous = Some((ImageTexture { bind_group, ..old }, rect, zoom, orient, window));
        }
        self.set_image(img);
    }

    pub fn end_transition(&mut self) {
        self.previous = None;
        self.mix = None;
    }

    /// Next frame of an animation (same size as the current image).
    pub fn update_pixels(&mut self, rgba: &[u8]) {
        let Some(img) = &self.image else { return };
        if rgba.len() != (img.tex_w * img.tex_h * 4) as usize {
            return;
        }
        self.write_pixels(&img.texture, img.tex_w, img.tex_h, rgba);
        self.generate_mips(&img.texture, img.mips);
    }

    /// `pixels`: width x height RGBA8; `logical`: the image size it represents (differs for
    /// vector images rendered at another scale).
    fn upload(&mut self, width: u32, height: u32, pixels: &[u8], logical: (u32, u32), vector: bool) {
        let max = self.gpu.device.limits().max_texture_dimension_2d;
        let scaled;
        let (w, h, pixels) = if width > max || height > max {
            // larger than the GPU supports: reduce once on the CPU
            let src = image::RgbaImage::from_raw(width, height, pixels.to_vec()).expect("image size");
            let s = (max as f64 / width.max(height) as f64).min(1.0);
            let (nw, nh) = (((width as f64 * s) as u32).max(1), ((height as f64 * s) as u32).max(1));
            scaled = image::imageops::resize(&src, nw, nh, image::imageops::FilterType::Triangle);
            (nw, nh, scaled.as_raw().as_slice())
        } else {
            (width, height, pixels)
        };
        let device = &self.gpu.device;
        let mips = 32 - w.max(h).leading_zeros();
        let size = wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 };
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("image"),
            size,
            mip_level_count: mips,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        self.write_pixels(&texture, w, h, pixels);
        self.generate_mips(&texture, mips);
        let view = texture.create_view(&Default::default());
        let bind_group = self.gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("image"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: self.uniforms.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.linear) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::Sampler(&self.nearest) },
            ],
        });
        self.image =
            Some(ImageTexture { bind_group, view, texture, mips, tex_w: w, tex_h: h, width: logical.0, height: logical.1, vector });
    }

    /// Re-rendered vector image (same logical size, other pixel size).
    pub fn replace_vector_pixels(&mut self, img: &Decoded) {
        if self.image.as_ref().is_some_and(|i| i.vector && i.width == img.width && i.height == img.height) {
            self.set_image(img);
        }
    }

    /// Pixel size of the current image texture
    pub fn texture_size(&self) -> Option<(u32, u32)> {
        self.image.as_ref().map(|i| (i.tex_w, i.tex_h))
    }

    /// Writes straight alpha RGBA pixels to level 0 of an image texture as premultiplied alpha
    /// (through a texture of the same size, converted on the GPU).
    fn write_pixels(&self, texture: &wgpu::Texture, w: u32, h: u32, pixels: &[u8]) {
        let device = &self.gpu.device;
        let size = wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 };
        let upload = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("upload"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        self.gpu.queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &upload, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            pixels,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4 * w), rows_per_image: Some(h) },
            size,
        );
        let src = upload.create_view(&Default::default());
        let dst = texture.create_view(&wgpu::TextureViewDescriptor { base_mip_level: 0, mip_level_count: Some(1), ..Default::default() });
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.mip_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&src) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.nearest) },
            ],
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &dst,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&self.premultiply_pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.draw(0..3, 0..1);
        }
        self.gpu.queue.submit([encoder.finish()]);
    }

    fn generate_mips(&self, texture: &wgpu::Texture, mips: u32) {
        let device = &self.gpu.device;
        let mut encoder = device.create_command_encoder(&Default::default());
        for level in 1..mips {
            let view =
                |l| texture.create_view(&wgpu::TextureViewDescriptor { base_mip_level: l, mip_level_count: Some(1), ..Default::default() });
            let (src, dst) = (view(level - 1), view(level));
            let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &self.mip_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&src) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.linear) },
                ],
            });
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &dst,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&self.mip_pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.draw(0..3, 0..1);
        }
        self.gpu.queue.submit([encoder.finish()]);
    }

    /// Images drawn on top: premultiplied RGBA (pixels, width, height, x, y). Empty: none.
    pub fn set_overlays(&mut self, layers: &[(&[u8], u32, u32, i32, i32)]) {
        let device = &self.gpu.device;
        self.overlays = layers
            .iter()
            .map(|&(pixels, w, h, x, y)| {
                let size = wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 };
                let texture = device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("overlay"),
                    size,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                });
                self.gpu.queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    pixels,
                    wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4 * w), rows_per_image: Some(h) },
                    size,
                );
                let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("overlay uniforms"),
                    size: std::mem::size_of::<Uniforms>() as u64,
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                let view = texture.create_view(&Default::default());
                let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("overlay"),
                    layout: &self.layout,
                    entries: &[
                        wgpu::BindGroupEntry { binding: 0, resource: uniforms.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&view) },
                        wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.linear) },
                        wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::Sampler(&self.nearest) },
                    ],
                });
                Overlay { bind_group, uniforms, rect: [x as f32, y as f32, (x + w as i32) as f32, (y + h as i32) as f32], size: (w, h) }
            })
            .collect();
    }

    pub fn clear_image(&mut self) {
        self.image = None;
    }

    /// Draws one frame. `rect`: image rectangle in window pixels, `zoom`: display zoom.
    /// `transition`: how the previous and the new image are drawn during a slideshow
    /// transition, None: no transition (the new image only)
    pub fn render(&mut self, rect: [f32; 4], zoom: f64, orient: u32, transition: Option<crate::transition::Frame>) {
        self.last_draw = (rect, zoom, orient);
        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(f) | wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.surface.configure(&self.gpu.device, &self.config);
                self.window.request_redraw();
                return;
            }
            _ => return,
        };
        let target = frame.texture.create_view(&Default::default());
        let mut encoder = self.gpu.device.create_command_encoder(&Default::default());
        let window = (self.config.width as f32, self.config.height as f32);
        let t = transition.filter(|_| self.previous.is_some());
        // fade and zoom: both images are blended in a layer of their own first, so transparent
        // parts of the new image don't show the old one at full strength
        let mixed = t.is_some_and(|t| t.mix);
        if mixed {
            let view = self.mix_layer().create_view(&Default::default());
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("mix"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })],
                ..Default::default()
            });
            self.draw_images(&mut pass, &self.mix_pipeline, rect, zoom, orient, t, window);
        }
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(self.background), store: wgpu::StoreOp::Store },
                })],
                ..Default::default()
            });
            if let (true, Some((_, bind_group, size))) = (mixed, &self.mix) {
                let u = Uniforms {
                    rect: [0.0, 0.0, size.0 as f32, size.1 as f32],
                    viewport: [window.0, window.1],
                    tex_size: [size.0 as f32, size.1 as f32],
                    zoom: 1.0,
                    mode: 4,
                    lod: 0.0,
                    checker: 0.0,
                    orient: 0,
                    alpha: 1.0,
                    pad: [0.0; 2],
                };
                self.gpu.queue.write_buffer(&self.mix_uniforms, 0, bytemuck::bytes_of(&u));
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, bind_group, &[]);
                pass.draw(0..6, 0..1);
            } else {
                self.draw_images(&mut pass, &self.pipeline, rect, zoom, orient, t, window);
            }
            for o in &self.overlays {
                let u = Uniforms {
                    rect: o.rect,
                    viewport: [self.config.width as f32, self.config.height as f32],
                    tex_size: [o.size.0 as f32, o.size.1 as f32],
                    zoom: 1.0,
                    mode: 4,
                    lod: 0.0,
                    checker: 0.0,
                    orient: 0,
                    alpha: 1.0,
                    pad: [0.0; 2],
                };
                self.gpu.queue.write_buffer(&o.uniforms, 0, bytemuck::bytes_of(&u));
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, &o.bind_group, &[]);
                pass.draw(0..6, 0..1);
            }
        }
        self.gpu.queue.submit([encoder.finish()]);
        self.window.pre_present_notify();
        self.gpu.queue.present(frame);
    }
}

impl Renderer {
    /// The previous image (during a transition), then the current one
    #[allow(clippy::too_many_arguments)]
    fn draw_images(
        &self,
        pass: &mut wgpu::RenderPass,
        pipeline: &wgpu::RenderPipeline,
        rect: [f32; 4],
        zoom: f64,
        orient: u32,
        transition: Option<crate::transition::Frame>,
        window: (f32, f32),
    ) {
        let t = transition.unwrap_or(crate::transition::Frame::NONE);
        if let (Some((prev, prect, pzoom, porient, pwindow)), Some(_)) = (&self.previous, transition)
            && t.previous.alpha > 0.0
            && self.clip(pass, t.previous_clip)
        {
            // the window may have changed size for the new image (around its centre): the old
            // image stays where it was on the screen
            let (dx, dy) = (((window.0 - pwindow.0) / 2.0).round(), ((window.1 - pwindow.1) / 2.0).round());
            let r = t.previous.apply([prect[0] + dx, prect[1] + dy, prect[2] + dx, prect[3] + dy], window);
            let u = self.uniforms_for(prev, r, pzoom * t.previous.scale as f64, *porient, t.previous.alpha);
            self.gpu.queue.write_buffer(&self.previous_uniforms, 0, bytemuck::bytes_of(&u));
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &prev.bind_group, &[]);
            pass.draw(0..6, 0..1);
        }
        if let Some(img) = &self.image
            && t.current.alpha > 0.0
            && self.clip(pass, t.clip)
        {
            let r = t.current.apply(rect, window);
            let u = self.uniforms_for(img, r, zoom * t.current.scale as f64, orient, t.current.alpha);
            self.gpu.queue.write_buffer(&self.uniforms, 0, bytemuck::bytes_of(&u));
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &img.bind_group, &[]);
            pass.draw(0..6, 0..1);
        }
        pass.set_scissor_rect(0, 0, self.config.width, self.config.height);
    }

    /// Limits drawing to `clip` (x, y, w, h), or the whole window. false: nothing to draw.
    fn clip(&self, pass: &mut wgpu::RenderPass, clip: Option<[u32; 4]>) -> bool {
        let (ww, wh) = (self.config.width, self.config.height);
        let [x, y, w, h] = clip.unwrap_or([0, 0, ww, wh]);
        let (x, y) = (x.min(ww), y.min(wh));
        let (w, h) = (w.min(ww - x), h.min(wh - y));
        if w == 0 || h == 0 {
            return false;
        }
        pass.set_scissor_rect(x, y, w, h);
        true
    }

    /// The transition layer, made (again) at the window size
    fn mix_layer(&mut self) -> &wgpu::Texture {
        let size = (self.config.width, self.config.height);
        if self.mix.as_ref().is_none_or(|m| m.2 != size) {
            let device = &self.gpu.device;
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("mix"),
                size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: self.config.format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            let view = texture.create_view(&Default::default());
            let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("mix"),
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: self.mix_uniforms.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&view) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.linear) },
                    wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::Sampler(&self.nearest) },
                ],
            });
            self.mix = Some((texture, bind_group, size));
        }
        &self.mix.as_ref().unwrap().0
    }

    fn uniforms_for(&self, img: &ImageTexture, rect: [f32; 4], zoom: f64, orient: u32, alpha: f32) -> Uniforms {
        let pixel_art = self.pixel_art.0 && !img.vector && img.width.max(img.height) <= self.pixel_art.1;
        // zoom relative to the texture pixels
        let zoom = zoom * img.width as f64 / img.tex_w as f64;
        let aligned = rect[0].fract() == 0.0 && rect[1].fract() == 0.0;
        let (mode, lod) = if (zoom - 1.0).abs() < 1e-6 && aligned {
            (3, 0.0)
        } else if zoom > 1.0 {
            (if pixel_art { 2 } else { 1 }, 0.0)
        } else {
            (0, ((-zoom.log2()) - 0.25).max(0.0) as f32)
        };
        Uniforms {
            rect,
            viewport: [self.config.width as f32, self.config.height as f32],
            tex_size: [img.tex_w as f32, img.tex_h as f32],
            zoom: zoom as f32,
            mode,
            lod,
            checker: if self.checkerboard { (8.0 * self.window.scale_factor()).round() as f32 } else { 0.0 },
            orient,
            alpha,
            pad: [0.0; 2],
        }
    }
}

fn make_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    shader: wgpu::ShaderModuleDescriptor,
    vs: &str,
    fs: &str,
    format: wgpu::TextureFormat,
    blend: Option<wgpu::BlendState>,
) -> wgpu::RenderPipeline {
    let module = device.create_shader_module(shader);
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[Some(layout)],
        immediate_size: 0,
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: None,
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState { module: &module, entry_point: Some(vs), compilation_options: Default::default(), buffers: &[] },
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some(fs),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState { format, blend, write_mask: wgpu::ColorWrites::ALL })],
        }),
        multiview_mask: None,
        cache: None,
    })
}
