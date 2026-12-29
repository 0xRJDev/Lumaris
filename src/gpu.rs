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
    /// HDR: bit 0 the window shows linear light (HDR surface), bit 1 the texture holds linear
    /// light, bit 2 a gain map brightens the image
    hdr: u32,
    /// how much of the gain map to apply (0..1)
    weight: f32,
    /// the screen's headroom (peak / SDR white)
    headroom: f32,
    /// HDR window: the value of SDR white
    sdr_white: f32,
    /// FSR 1 sharpening (RCAS) when enlarging: 0 = none, 1 = full
    sharpen: f32,
    pad: f32,
    /// gain map parameters (log2, see crate::hdr::GainMap)
    gain_min: [f32; 4],
    gain_max: [f32; 4],
    gain_gamma: [f32; 4],
    offset_sdr: [f32; 4],
    offset_hdr: [f32; 4],
}

/// SDR white on the HDR window. scRGB 1.0 is 80 nits and SDR white 203 nits (BT.2408): that is
/// how the Vulkan driver describes the window to KWin (wp_color_management: linear, 80 nits at
/// 1.0, reference white 203), and KWin shows the reference white at the SDR brightness.
const SCRGB_SDR_WHITE_DEFAULT: f32 = 203.0 / 80.0;

fn scrgb_sdr_white() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("LUMARIS_SDR_WHITE").ok().and_then(|v| v.parse().ok()).unwrap_or(SCRGB_SDR_WHITE_DEFAULT))
}

const HDR_OUTPUT: u32 = 1;
const HDR_LINEAR_TEXTURE: u32 = 2;
const HDR_GAIN_MAP: u32 = 4;

/// A gain map on the GPU and its parameters
struct Gain {
    _texture: wgpu::Texture,
    view: wgpu::TextureView,
    min: [f32; 4],
    max: [f32; 4],
    gamma: [f32; 4],
    offset_sdr: [f32; 4],
    offset_hdr: [f32; 4],
    capacity: (f32, f32),
}

/// Anime4K's shaders: not made yet, compiling in the background, or ready
enum Anime4kState {
    None,
    Compiling(std::thread::JoinHandle<crate::anime4k::Anime4k>),
    Ready(crate::anime4k::Anime4k),
}

impl Anime4kState {
    /// Waits for the background compilation if it hasn't finished
    fn get(&mut self, device: &wgpu::Device) -> &crate::anime4k::Anime4k {
        let state = std::mem::replace(self, Anime4kState::None);
        *self = Anime4kState::Ready(match state {
            Anime4kState::Ready(a) => a,
            Anime4kState::Compiling(h) => h.join().unwrap_or_else(|_| crate::anime4k::Anime4k::new(device)),
            Anime4kState::None => crate::anime4k::Anime4k::new(device),
        });
        match self {
            Anime4kState::Ready(a) => a,
            _ => unreachable!(),
        }
    }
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
    /// the texture holds linear light (half floats)
    linear: bool,
    gain: Option<Gain>,
    /// Anime4K's 2x version (made when first enlarged): texture and its bind group, or None
    /// when it can't be made
    anime: Option<Option<(wgpu::Texture, wgpu::BindGroup)>>,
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
    /// mipmaps of linear light (half float) textures
    mip_pipeline_f16: wgpu::RenderPipeline,
    /// bound where an image has no gain map
    no_gain: wgpu::TextureView,
    /// the window shows linear light (scRGB, values above 1 are brighter than SDR white)
    hdr: bool,
    /// Lumaris's own HDR tag on the window (None: the driver tags it)
    hdr_tag: Option<Option<crate::hdr_surface::HdrSurface>>,
    background_rgb: [f64; 3],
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
    /// how images are enlarged: 0 bicubic, 1 FSR 1, 2 Anime4K
    upscaler: usize,
    anime4k: Anime4kState,
}

impl Renderer {
    pub fn new(gpu: Gpu, window: Arc<Window>) -> Result<Renderer, String> {
        let surface = gpu.instance.create_surface(window.clone()).map_err(|e| e.to_string())?;
        let caps = surface.get_capabilities(&gpu.adapter);
        if caps.formats.is_empty() {
            return Err("the GPU cannot draw to this window".into());
        }
        let format = sdr_format(&caps);
        // see-through window: needs a compositor that takes premultiplied alpha from Vulkan/GL
        if std::env::var_os("LUMARIS_DEBUG_TIMING").is_some() {
            eprintln!(
                "lumaris: {:?} {:?}, format {format:?} of {:?}, alpha modes {:?}",
                gpu.adapter.get_info().backend,
                gpu.adapter.get_info().name,
                caps.formats,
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
                tex_entry(4),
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
        let mip_pipeline_f16 = make_pipeline(
            device,
            &mip_layout,
            wgpu::include_wgsl!("mip.wgsl"),
            "vs_full",
            "fs_mip",
            wgpu::TextureFormat::Rgba16Float,
            None,
        );
        let no_gain = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("no gain map"),
                size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&Default::default());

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
            mip_pipeline_f16,
            no_gain,
            hdr: false,
            hdr_tag: None,
            background_rgb: [0.0; 3],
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
            upscaler: 2,
            anime4k: Anime4kState::None,
        })
    }

    /// Sharp square pixels when enlarging images up to `max` pixels wide and high
    pub fn set_pixel_art(&mut self, enabled: bool, max: u32) {
        self.pixel_art = (enabled, max);
    }

    /// How images are enlarged: 0 bicubic, 1 FSR 1, 2 Anime4K
    pub fn set_upscaler(&mut self, upscaler: usize) {
        self.upscaler = upscaler;
        // its shaders take ~150 ms to compile: done in the background, before the first zoom
        if upscaler == 2 && matches!(self.anime4k, Anime4kState::None) {
            let device = self.gpu.device.clone();
            self.anime4k = Anime4kState::Compiling(std::thread::spawn(move || crate::anime4k::Anime4k::new(&device)));
        }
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
        self.background_rgb = rgb;
        self.background = wgpu::Color { r: rgb[0] * a, g: rgb[1] * a, b: rgb[2] * a, a };
    }

    /// The background as the window shows it (linear light on an HDR surface)
    fn clear_colour(&self) -> wgpu::Color {
        if !self.hdr {
            return self.background;
        }
        let a = self.background.a;
        let [r, g, b] = self.background_rgb.map(|c| srgb_to_linear(c) * a * scrgb_sdr_white() as f64);
        wgpu::Color { r, g, b, a }
    }

    /// Switches the window between SDR and HDR (linear light, 16 bit float). true: it changed;
    /// show the image again to upload its HDR data.
    pub fn set_hdr(&mut self, on: bool) -> bool {
        let caps = self.surface.get_capabilities(&self.gpu.adapter);
        let hdr_ok = caps.format_capabilities.iter().any(|f| {
            f.format == wgpu::TextureFormat::Rgba16Float && f.color_spaces.contains(wgpu::SurfaceColorSpaces::EXTENDED_SRGB_LINEAR)
        });
        let srgb16 = caps
            .format_capabilities
            .iter()
            .any(|f| f.format == wgpu::TextureFormat::Rgba16Float && f.color_spaces.contains(wgpu::SurfaceColorSpaces::SRGB));
        if on && srgb16 && self.hdr_tag.is_none() {
            self.hdr_tag = Some(crate::hdr_surface::HdrSurface::new(&self.window));
        }
        let peak = crate::hdr::headroom() * 203.0;
        let tagged = on && srgb16 && self.hdr_tag.as_mut().and_then(|t| t.as_mut()).is_some_and(|t| t.set(true, peak));
        let on = on && (tagged || hdr_ok);
        if !tagged && let Some(Some(t)) = self.hdr_tag.as_mut() {
            t.set(false, 0.0);
        }
        if on == self.hdr {
            return false;
        }
        self.hdr = on;
        let (format, color_space) = if tagged {
            // untagged by the driver; Lumaris describes the pixels itself (hdr_surface.rs)
            (wgpu::TextureFormat::Rgba16Float, wgpu::SurfaceColorSpace::Srgb)
        } else if on {
            (wgpu::TextureFormat::Rgba16Float, wgpu::SurfaceColorSpace::ExtendedSrgbLinear)
        } else {
            (sdr_format(&caps), wgpu::SurfaceColorSpace::Auto)
        };
        self.config.format = format;
        self.config.color_space = color_space;
        self.surface.configure(&self.gpu.device, &self.config);
        let device = &self.gpu.device;
        self.pipeline = make_pipeline(
            device,
            &self.layout,
            wgpu::include_wgsl!("shader.wgsl"),
            "vs_main",
            "fs_main",
            format,
            Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
        );
        let add = wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::One,
            operation: wgpu::BlendOperation::Add,
        };
        self.mix_pipeline = make_pipeline(
            device,
            &self.layout,
            wgpu::include_wgsl!("shader.wgsl"),
            "vs_main",
            "fs_main",
            format,
            Some(wgpu::BlendState { color: add, alpha: add }),
        );
        self.mix = None;
        self.window.request_redraw();
        true
    }

    /// What the window shows (tests): off (SDR window), sdr, gain (gain map), linear
    pub fn hdr_state(&self) -> &'static str {
        match &self.image {
            _ if !self.hdr => "off",
            Some(i) if i.linear => "linear",
            Some(i) if i.gain.is_some() => "gain",
            _ => "sdr",
        }
    }

    fn bind_group(&self, uniforms: &wgpu::Buffer, view: &wgpu::TextureView, gain: Option<&wgpu::TextureView>) -> wgpu::BindGroup {
        self.gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniforms.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.linear) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::Sampler(&self.nearest) },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(gain.unwrap_or(&self.no_gain)) },
            ],
        })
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
        let max = self.gpu.device.limits().max_texture_dimension_2d;
        match (&img.hdr, self.hdr) {
            (Some(crate::hdr::Hdr::Linear { width, height, rgba }), true) if *width <= max && *height <= max => {
                self.upload_linear(*width, *height, rgba, (img.width, img.height));
            }
            (Some(crate::hdr::Hdr::GainMap(g)), true) => {
                self.upload(img.pixel_width, img.pixel_height, &img.rgba, (img.width, img.height), img.vector.is_some());
                let gain = self.upload_gain(g);
                if let Some(mut i) = self.image.take() {
                    i.bind_group = self.bind_group(&self.uniforms, &i.view, gain.as_ref().map(|g| &g.view));
                    i.gain = gain;
                    self.image = Some(i);
                }
            }
            _ => self.upload(img.pixel_width, img.pixel_height, &img.rgba, (img.width, img.height), img.vector.is_some()),
        }
    }

    fn upload_gain(&self, g: &crate::hdr::GainMap) -> Option<Gain> {
        let max = self.gpu.device.limits().max_texture_dimension_2d;
        if g.width > max || g.height > max {
            return None;
        }
        let size = wgpu::Extent3d { width: g.width, height: g.height, depth_or_array_layers: 1 };
        let texture = self.gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gain map"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        self.gpu.queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            &g.rgba,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4 * g.width), rows_per_image: Some(g.height) },
            size,
        );
        let v = |a: [f32; 3]| [a[0], a[1], a[2], 0.0];
        Some(Gain {
            view: texture.create_view(&Default::default()),
            _texture: texture,
            min: v(g.min),
            max: v(g.max),
            gamma: v(g.gamma),
            offset_sdr: v(g.offset_sdr),
            offset_hdr: v(g.offset_hdr),
            capacity: (g.capacity_min, g.capacity_max),
        })
    }

    /// Linear light image: premultiplied RGBA half floats
    fn upload_linear(&mut self, w: u32, h: u32, pixels: &[u16], logical: (u32, u32)) {
        let device = &self.gpu.device;
        let mips = 32 - w.max(h).leading_zeros();
        let size = wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 };
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("hdr image"),
            size,
            mip_level_count: mips,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba16Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        self.gpu.queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            bytemuck::cast_slice(pixels),
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(8 * w), rows_per_image: Some(h) },
            size,
        );
        self.generate_mips(&texture, mips);
        let view = texture.create_view(&Default::default());
        let bind_group = self.bind_group(&self.uniforms, &view, None);
        self.image = Some(ImageTexture {
            bind_group,
            view,
            texture,
            mips,
            tex_w: w,
            tex_h: h,
            width: logical.0,
            height: logical.1,
            vector: false,
            linear: true,
            gain: None,
            anime: None,
        });
    }

    /// Like set_image, but keeps the current image for a transition (render with `transition`).
    pub fn set_image_keeping_previous(&mut self, img: &Decoded) {
        if let Some(old) = self.image.take() {
            let bind_group = self.bind_group(&self.previous_uniforms, &old.view, old.gain.as_ref().map(|g| &g.view));
            let (rect, zoom, orient) = self.last_draw;
            let window = (self.config.width as f32, self.config.height as f32);
            self.previous = Some((ImageTexture { bind_group, anime: None, ..old }, rect, zoom, orient, window));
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
        if img.linear || rgba.len() != (img.tex_w * img.tex_h * 4) as usize {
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
        let bind_group = self.bind_group(&self.uniforms, &view, None);
        self.image = Some(ImageTexture {
            bind_group,
            view,
            texture,
            mips,
            tex_w: w,
            tex_h: h,
            width: logical.0,
            height: logical.1,
            vector,
            linear: false,
            gain: None,
            anime: None,
        });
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
            pass.set_pipeline(if texture.format() == wgpu::TextureFormat::Rgba16Float {
                &self.mip_pipeline_f16
            } else {
                &self.mip_pipeline
            });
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
                let bind_group = self.bind_group(&uniforms, &view, None);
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
        self.make_anime4k(&mut encoder, zoom);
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
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(self.clear_colour()), store: wgpu::StoreOp::Store },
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
                    // the layer already holds what the window shows
                    hdr: if self.hdr { HDR_OUTPUT | HDR_LINEAR_TEXTURE } else { 0 },
                    ..bytemuck::Zeroable::zeroed()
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
                    hdr: if self.hdr { HDR_OUTPUT } else { 0 },
                    sdr_white: scrgb_sdr_white(),
                    ..bytemuck::Zeroable::zeroed()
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
            let (u, bind_group) = self.uniforms_for(prev, r, pzoom * t.previous.scale as f64, *porient, t.previous.alpha);
            self.gpu.queue.write_buffer(&self.previous_uniforms, 0, bytemuck::bytes_of(&u));
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, bind_group, &[]);
            pass.draw(0..6, 0..1);
        }
        if let Some(img) = &self.image
            && t.current.alpha > 0.0
            && self.clip(pass, t.clip)
        {
            let r = t.current.apply(rect, window);
            let (u, bind_group) = self.uniforms_for(img, r, zoom * t.current.scale as f64, orient, t.current.alpha);
            self.gpu.queue.write_buffer(&self.uniforms, 0, bytemuck::bytes_of(&u));
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, bind_group, &[]);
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
            let bind_group = self.bind_group(&self.mix_uniforms, &view, None);
            self.mix = Some((texture, bind_group, size));
        }
        &self.mix.as_ref().unwrap().0
    }

    /// Whether `img` drawn at `zoom` (relative to the image size) gets enlarged
    fn enlarged(&self, img: &ImageTexture, zoom: f64) -> bool {
        zoom * img.width as f64 / img.tex_w as f64 > 1.0 + 1e-6
    }

    fn pixel_art(&self, img: &ImageTexture) -> bool {
        self.pixel_art.0 && !img.vector && img.width.max(img.height) <= self.pixel_art.1
    }

    /// Runs Anime4K on the current image the first time it is enlarged with it
    fn make_anime4k(&mut self, encoder: &mut wgpu::CommandEncoder, zoom: f64) {
        let Some(img) = &self.image else { return };
        if self.upscaler != 2 || img.anime.is_some() || !self.enlarged(img, zoom) || self.pixel_art(img) {
            return;
        }
        let max = self.gpu.device.limits().max_texture_dimension_2d;
        let fits = !img.linear
            && (img.tex_w as u64 * img.tex_h as u64) <= crate::anime4k::MAX_PIXELS
            && img.tex_w * 2 <= max
            && img.tex_h * 2 <= max;
        let anime = if fits {
            let device = &self.gpu.device;
            let a = self.anime4k.get(device);
            let texture = a.run(device, encoder, &img.view, img.tex_w, img.tex_h);
            let view = texture.create_view(&Default::default());
            let bind_group = self.bind_group(&self.uniforms, &view, img.gain.as_ref().map(|g| &g.view));
            Some((texture, bind_group))
        } else {
            None
        };
        if let Some(img) = &mut self.image {
            img.anime = Some(anime);
        }
    }

    fn uniforms_for<'a>(
        &self,
        img: &'a ImageTexture,
        rect: [f32; 4],
        zoom: f64,
        orient: u32,
        alpha: f32,
    ) -> (Uniforms, &'a wgpu::BindGroup) {
        let pixel_art = self.pixel_art(img);
        let anime = match &img.anime {
            Some(Some((t, b))) if self.upscaler == 2 && self.enlarged(img, zoom) && !pixel_art => Some((t.width(), t.height(), b)),
            _ => None,
        };
        let (tex_w, tex_h, bind_group) = anime.unwrap_or((img.tex_w, img.tex_h, &img.bind_group));
        // zoom relative to the texture pixels
        let zoom = zoom * img.width as f64 / tex_w as f64;
        let aligned = rect[0].fract() == 0.0 && rect[1].fract() == 0.0;
        let (mode, lod) = if (zoom - 1.0).abs() < 1e-6 && aligned {
            (3, 0.0)
        } else if zoom > 1.0 {
            (
                if pixel_art {
                    2
                } else if self.upscaler == 0 {
                    1
                } else {
                    5
                },
                0.0,
            )
        } else {
            // only Anime4K's 2x version is drawn smaller (it has no mipmaps)
            (0, if anime.is_some() { 0.0 } else { ((-zoom.log2()) - 0.25).max(0.0) as f32 })
        };
        let u = Uniforms {
            rect,
            viewport: [self.config.width as f32, self.config.height as f32],
            tex_size: [tex_w as f32, tex_h as f32],
            zoom: zoom as f32,
            mode,
            lod,
            checker: if self.checkerboard { (8.0 * self.window.scale_factor()).round() as f32 } else { 0.0 },
            orient,
            alpha,
            // Anime4K's result is sharp already
            sharpen: if anime.is_some() { 0.0 } else { 1.0 },
            ..self.hdr_uniforms(img)
        };
        (u, bind_group)
    }

    /// The HDR part of an image's uniforms
    fn hdr_uniforms(&self, img: &ImageTexture) -> Uniforms {
        let mut u: Uniforms = bytemuck::Zeroable::zeroed();
        if !self.hdr {
            return u;
        }
        let headroom = crate::hdr::headroom();
        u.hdr = HDR_OUTPUT;
        u.headroom = headroom;
        u.sdr_white = scrgb_sdr_white();
        if img.linear {
            u.hdr |= HDR_LINEAR_TEXTURE;
        } else if let Some(g) = &img.gain {
            u.hdr |= HDR_GAIN_MAP;
            let (lo, hi) = g.capacity;
            u.weight = ((headroom.max(1.0).log2() - lo) / (hi - lo)).clamp(0.0, 1.0);
            (u.gain_min, u.gain_max, u.gain_gamma, u.offset_sdr, u.offset_hdr) = (g.min, g.max, g.gamma, g.offset_sdr, g.offset_hdr);
        }
        u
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

/// The window format without HDR: 8 bits per channel first (10-bit formats have only 4 steps of
/// alpha: 80% would become 67%); no sRGB conversion (filtering in the image's own gamma space)
fn sdr_format(caps: &wgpu::SurfaceCapabilities) -> wgpu::TextureFormat {
    let eight_bit = |f: &wgpu::TextureFormat| matches!(f, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm);
    let mut formats = caps.formats.iter().copied();
    formats.clone().find(eight_bit).or_else(|| formats.find(|f| !f.is_srgb())).unwrap_or(caps.formats[0])
}

fn srgb_to_linear(c: f64) -> f64 {
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

#[cfg(test)]
mod gpu_tests {
    use super::*;

    fn gpu() -> Gpu {
        pollster::block_on(Gpu::new()).expect("a GPU")
    }

    fn compiles(device: &wgpu::Device, desc: wgpu::ShaderModuleDescriptor) {
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let _ = device.create_shader_module(desc);
        if let Some(e) = pollster::block_on(scope.pop()) {
            panic!("{e}");
        }
    }

    /// The shaders pass validation (they are otherwise only checked when the app starts).
    #[test]
    #[ignore = "needs a GPU"]
    fn shaders() {
        let g = gpu();
        compiles(&g.device, wgpu::include_wgsl!("shader.wgsl"));
        let anime4k = crate::anime4k::source();
        compiles(&g.device, wgpu::ShaderModuleDescriptor { label: None, source: wgpu::ShaderSource::Wgsl(anime4k.into()) });
    }

    /// Runs Anime4K on $LUMARIS_A4K_DIR/in.png and writes out.png there.
    #[test]
    #[ignore = "needs a GPU and LUMARIS_A4K_DIR"]
    fn anime4k_png() {
        let dir = std::path::PathBuf::from(std::env::var("LUMARIS_A4K_DIR").expect("LUMARIS_A4K_DIR"));
        let img = image::open(dir.join("in.png")).unwrap().to_rgba8();
        let (w, h) = img.dimensions();
        let g = gpu();
        let device = &g.device;
        let size = wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 };
        let src = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        g.queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &src, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            img.as_raw(),
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4 * w), rows_per_image: Some(h) },
            size,
        );
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let t0 = std::time::Instant::now();
        let a = crate::anime4k::Anime4k::new(device);
        eprintln!("anime4k setup: {:.0} ms", t0.elapsed().as_secs_f64() * 1000.0);
        let mut encoder = device.create_command_encoder(&Default::default());
        let out = a.run(device, &mut encoder, &src.create_view(&Default::default()), w, h);
        let (ow, oh) = (w * 2, h * 2);
        let row = (4 * ow).div_ceil(256) * 256;
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: (row * oh) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            out.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(oh) },
            },
            wgpu::Extent3d { width: ow, height: oh, depth_or_array_layers: 1 },
        );
        let t = std::time::Instant::now();
        g.queue.submit([encoder.finish()]);
        buffer.slice(..).map_async(wgpu::MapMode::Read, |r| r.unwrap());
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        eprintln!("anime4k {w}x{h}: {:.1} ms (GPU time)", t.elapsed().as_secs_f64() * 1000.0);
        if let Some(e) = pollster::block_on(scope.pop()) {
            panic!("{e}");
        }
        let data = buffer.slice(..).get_mapped_range().unwrap();
        let mut px = Vec::with_capacity((ow * oh * 4) as usize);
        for y in 0..oh as usize {
            px.extend_from_slice(&data[y * row as usize..][..(ow * 4) as usize]);
        }
        image::RgbaImage::from_raw(ow, oh, px).unwrap().save(dir.join("out.png")).unwrap();
    }

    /// Draws $LUMARIS_A4K_DIR/in.png 4x enlarged with bicubic and with FSR 1 (bicubic.png,
    /// fsr.png), through the real image shader.
    #[test]
    #[ignore = "needs a GPU and LUMARIS_A4K_DIR"]
    fn fsr_png() {
        let dir = std::path::PathBuf::from(std::env::var("LUMARIS_A4K_DIR").expect("LUMARIS_A4K_DIR"));
        let img = image::open(dir.join("in.png")).unwrap().to_rgba8();
        let (w, h) = img.dimensions();
        let (ow, oh) = (w * 4, h * 4);
        let g = gpu();
        let device = &g.device;
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let texture = |w, h, usage, label| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage,
                view_formats: &[],
            })
        };
        let src = texture(w, h, wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST, "src");
        g.queue.write_texture(
            src.as_image_copy(),
            img.as_raw(),
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4 * w), rows_per_image: Some(h) },
            src.size(),
        );
        let gain = texture(1, 1, wgpu::TextureUsages::TEXTURE_BINDING, "gain");
        let module = device.create_shader_module(wgpu::include_wgsl!("shader.wgsl"));
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: None,
            layout: None,
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::TextureFormat::Rgba8Unorm.into())],
            }),
            multiview_mask: None,
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        for (name, mode) in [("bicubic", 1), ("fsr", 5)] {
            let u = Uniforms {
                rect: [0.0, 0.0, ow as f32, oh as f32],
                viewport: [ow as f32, oh as f32],
                tex_size: [w as f32, h as f32],
                zoom: 4.0,
                mode,
                alpha: 1.0,
                sharpen: 1.0,
                ..bytemuck::Zeroable::zeroed()
            };
            let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: std::mem::size_of::<Uniforms>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            g.queue.write_buffer(&uniforms, 0, bytemuck::bytes_of(&u));
            let view = src.create_view(&Default::default());
            let gain_view = gain.create_view(&Default::default());
            let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &pipeline.get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: uniforms.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&view) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&sampler) },
                    wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::Sampler(&sampler) },
                    wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(&gain_view) },
                ],
            });
            let out = texture(ow, oh, wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC, "out");
            let out_view = out.create_view(&Default::default());
            let mut encoder = device.create_command_encoder(&Default::default());
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: None,
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &out_view,
                        resolve_target: None,
                        depth_slice: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                    })],
                    ..Default::default()
                });
                pass.set_pipeline(&pipeline);
                pass.set_bind_group(0, &bind_group, &[]);
                pass.draw(0..6, 0..1);
            }
            let row = (4 * ow).div_ceil(256) * 256;
            let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: (row * oh) as u64,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            encoder.copy_texture_to_buffer(
                out.as_image_copy(),
                wgpu::TexelCopyBufferInfo {
                    buffer: &buffer,
                    layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(oh) },
                },
                out.size(),
            );
            g.queue.submit([encoder.finish()]);
            buffer.slice(..).map_async(wgpu::MapMode::Read, |r| r.unwrap());
            device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
            let data = buffer.slice(..).get_mapped_range().unwrap();
            let mut px = Vec::with_capacity((ow * oh * 4) as usize);
            for y in 0..oh as usize {
                px.extend_from_slice(&data[y * row as usize..][..(ow * 4) as usize]);
            }
            image::RgbaImage::from_raw(ow, oh, px).unwrap().save(dir.join(format!("{name}.png"))).unwrap();
        }
        if let Some(e) = pollster::block_on(scope.pop()) {
            panic!("{e}");
        }
    }
}
