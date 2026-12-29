// Anime4K (MIT, bloc97): neural networks for drawings and anime. Restore removes blur and
// compression softness, then Upscale enlarges 2x with clean lines (Anime4K's "mode A", with
// its largest CNNs, UL). Runs once per image on the GPU when it is first enlarged; the 2x
// result is then drawn like any image. The shader and the pass table are generated from
// Anime4K's mpv shaders, see tools/anime4k_wgsl.py.
//
// The image is processed in tiles with a border (wider than the networks can see), so the
// GPU memory it takes doesn't grow with the image.

#[path = "anime4k_passes.rs"]
mod passes;
use passes::PASSES;

/// Largest image it runs on: about 30 ms per megapixel on a fast GPU, once per image
pub const MAX_PIXELS: u64 = 16_000_000;
const TILE: u32 = 512;
/// How far the networks see around a pixel (16 layers of 3x3, plus the bilinear base)
const BORDER: u32 = 20;

const F16: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
const OUT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// The shader, stored compressed (the network weights are 0.5 MB as text, 130 KB packed)
pub fn source() -> String {
    let packed = include_bytes!("anime4k.wgsl.z");
    let text = miniz_oxide::inflate::decompress_to_vec_zlib(packed).expect("anime4k.wgsl.z is zlib data");
    String::from_utf8(text).expect("anime4k.wgsl.z is UTF-8")
}

pub struct Anime4k {
    passes: Vec<wgpu::RenderPipeline>,
    tile_copy: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
}

impl Anime4k {
    pub fn new(device: &wgpu::Device) -> Anime4k {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("anime4k"),
            source: wgpu::ShaderSource::Wgsl(source().into()),
        });
        let pipeline = |entry: &str, format: wgpu::TextureFormat| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(entry),
                layout: None,
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vs"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    targets: &[Some(format.into())],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let passes = PASSES.iter().map(|p| pipeline(p.entry, if p.output == "out" { OUT } else { F16 })).collect();
        let tile_copy = pipeline("tile_copy", F16);
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            ..Default::default()
        });
        Anime4k { passes, tile_copy, sampler }
    }

    /// The image (`src`, w x h, premultiplied RGBA) at twice the size, as RGBA8.
    pub fn run(&self, device: &wgpu::Device, encoder: &mut wgpu::CommandEncoder, src: &wgpu::TextureView, w: u32, h: u32) -> wgpu::Texture {
        let texture = |label, w, h, format, usage| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
        };
        let result = texture(
            "anime4k result",
            w * 2,
            h * 2,
            OUT,
            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
        );
        // the textures of one tile, reused for every tile
        let (tw, th) = (TILE.min(w) + 2 * BORDER, TILE.min(h) + 2 * BORDER);
        let layer = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING;
        let mut views: std::collections::HashMap<&str, wgpu::TextureView> = std::collections::HashMap::new();
        views.insert("src", texture("anime4k tile", tw, th, F16, layer).create_view(&Default::default()));
        let out = texture("anime4k tile out", tw * 2, th * 2, OUT, layer | wgpu::TextureUsages::COPY_SRC);
        for p in PASSES {
            if p.output != "out" && !views.contains_key(p.output) {
                views.insert(p.output, texture("anime4k layer", tw, th, F16, layer).create_view(&Default::default()));
            }
        }
        views.insert("out", out.create_view(&Default::default()));

        let bind_groups: Vec<wgpu::BindGroup> = PASSES
            .iter()
            .zip(&self.passes)
            .map(|(p, pipeline)| {
                let mut entries: Vec<wgpu::BindGroupEntry> = p
                    .inputs
                    .iter()
                    .enumerate()
                    .map(|(i, name)| wgpu::BindGroupEntry { binding: i as u32, resource: wgpu::BindingResource::TextureView(&views[name]) })
                    .collect();
                if p.double {
                    entries.push(wgpu::BindGroupEntry { binding: 16, resource: wgpu::BindingResource::Sampler(&self.sampler) });
                }
                device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: None,
                    layout: &pipeline.get_bind_group_layout(0),
                    entries: &entries,
                })
            })
            .collect();
        let draw = |encoder: &mut wgpu::CommandEncoder,
                    pipeline: &wgpu::RenderPipeline,
                    bind_group: &wgpu::BindGroup,
                    target: &wgpu::TextureView| {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("anime4k"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })],
                ..Default::default()
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, bind_group, &[]);
            pass.draw(0..3, 0..1);
        };

        for y in (0..h).step_by(TILE as usize) {
            for x in (0..w).step_by(TILE as usize) {
                let origin = [x as i32 - BORDER as i32, y as i32 - BORDER as i32, 0, 0];
                let uniform = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("anime4k tile"),
                    size: 16,
                    usage: wgpu::BufferUsages::UNIFORM,
                    mapped_at_creation: true,
                });
                uniform.slice(..).get_mapped_range_mut().expect("mapped at creation").copy_from_slice(bytemuck::cast_slice(&origin));
                uniform.unmap();
                let copy = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: None,
                    layout: &self.tile_copy.get_bind_group_layout(0),
                    entries: &[
                        wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(src) },
                        wgpu::BindGroupEntry { binding: 17, resource: uniform.as_entire_binding() },
                    ],
                });
                draw(encoder, &self.tile_copy, &copy, &views["src"]);
                for ((p, pipeline), bind_group) in PASSES.iter().zip(&self.passes).zip(&bind_groups) {
                    draw(encoder, pipeline, bind_group, &views[p.output]);
                }
                let (cw, ch) = (TILE.min(w - x) * 2, TILE.min(h - y) * 2);
                encoder.copy_texture_to_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &out,
                        mip_level: 0,
                        origin: wgpu::Origin3d { x: BORDER * 2, y: BORDER * 2, z: 0 },
                        aspect: wgpu::TextureAspect::All,
                    },
                    wgpu::TexelCopyTextureInfo {
                        texture: &result,
                        mip_level: 0,
                        origin: wgpu::Origin3d { x: x * 2, y: y * 2, z: 0 },
                        aspect: wgpu::TextureAspect::All,
                    },
                    wgpu::Extent3d { width: cw, height: ch, depth_or_array_layers: 1 },
                );
            }
        }
        result
    }
}
