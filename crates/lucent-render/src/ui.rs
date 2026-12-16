//! The dock UI drawn over the glass (`ui.wgsl`): one instanced draw of rounded rectangles in submission order.
//! App icons live in one texture array (64 px layers with a full mip chain, premultiplied RGBA8, filled by the
//! app's icon cache); the Start button picture in one 2D texture. The UI is rebuilt from scratch by the app each
//! frame it draws; nothing here keeps per-item state.

/// Edge of one icon layer (px). Icons are resampled to this size and mipmapped on the CPU.
pub const ICON_SIZE: u32 = 64;
/// Mip levels of an icon layer: 64 .. 1.
pub const ICON_MIPS: u32 = 7;
/// Layers in the icon array (the dock's icon cache never holds more).
pub const ICON_LAYERS: u32 = 64;
/// Widget pictures (album art, the image frame): square layers with a full mip chain.
pub const PICTURE_SIZE: u32 = 256;
pub const PICTURE_MIPS: u32 = 9;
pub const PICTURE_LAYERS: u32 = 4;
/// No clipping.
pub const NO_CLIP: [f32; 4] = [-1.0e6, -1.0e6, 1.0e6, 1.0e6];

pub type Rgba = [f32; 4];

/// One rounded rectangle, px in the target. Colours are straight (not premultiplied) sRGB values with alpha.
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Quad {
    pub rect: [f32; 4],
    /// Corner radius, border width, softness (shadow blur; 0 = crisp), opacity.
    pub shape: [f32; 4],
    /// Gradient direction (0 down, 1 right, 2 down-right) and the three stop positions.
    pub stops: [f32; 4],
    pub fill: [Rgba; 3],
    pub edge: [Rgba; 3],
    /// Texture kind (0 none, 1 icon layer, 2 media, 3 picture layer), layer, inset px, unused.
    pub tex: [f32; 4],
    pub uv: [f32; 4],
    /// Clip rect `[left, top, right, bottom]` px in the target (scrolling lists).
    pub clip: [f32; 4],
}

impl Quad {
    /// A crisp, flat-filled rectangle.
    pub fn new(x: f32, y: f32, w: f32, h: f32, fill: Rgba) -> Quad {
        Quad {
            rect: [x, y, w, h],
            shape: [0.0, 0.0, 0.0, 1.0],
            stops: [0.0, 0.0, 0.5, 1.0],
            fill: [fill; 3],
            edge: [[0.0; 4]; 3],
            tex: [0.0; 4],
            uv: [0.0, 0.0, 1.0, 1.0],
            clip: NO_CLIP,
        }
    }
    pub fn radius(mut self, r: f32) -> Quad {
        self.shape[0] = r;
        self
    }
    pub fn border(mut self, width: f32, color: Rgba) -> Quad {
        self.shape[1] = width;
        self.edge = [color; 3];
        self
    }
    /// Border with a 3-stop gradient along the fill's direction and stops.
    pub fn border_ramp(mut self, width: f32, colors: [Rgba; 3]) -> Quad {
        self.shape[1] = width;
        self.edge = colors;
        self
    }
    /// Gaussian-like soft edge of `blur` px (drop shadows).
    pub fn soft(mut self, blur: f32) -> Quad {
        self.shape[2] = blur;
        self
    }
    pub fn opacity(mut self, a: f32) -> Quad {
        self.shape[3] = a;
        self
    }
    /// 3-stop gradient: `dir` 0 down, 1 right, 2 down-right; `at` = the stop positions (0..1).
    pub fn ramp(mut self, dir: f32, at: [f32; 3], colors: [Rgba; 3]) -> Quad {
        self.stops = [dir, at[0], at[1], at[2]];
        self.fill = colors;
        self
    }
    /// A soft radial reflection clipped to this rounded quad. The centre is in
    /// normalized local coordinates; radius is in multiples of the quad height.
    /// Mode 3 is opt-in; ordinary gradients and textured quads are unchanged.
    pub fn radial_sheen(mut self, center: [f32; 2], radius: f32) -> Quad {
        self.stops = [3.0, center[0], center[1], radius.max(0.001)];
        self
    }
    /// Mode 4: a curved-light overlay with a moving face reflection, directional
    /// inner rim and opposing soft shadow. Uses existing instance fields; no texture
    /// or pipeline layout changes. Call on an untextured, borderless quad.
    pub fn liquid_light(mut self, center: [f32; 2], radius: f32, rim: Rgba, shade: Rgba) -> Quad {
        self.stops = [4.0, center[0], center[1], radius.max(0.001)];
        self.fill[1] = rim;
        self.fill[2] = shade;
        self
    }
    /// The icon in array `layer`, drawn over the fill.
    pub fn icon(mut self, layer: u32) -> Quad {
        self.tex = [1.0, layer as f32, 0.0, 0.0];
        self
    }
    /// The icon layer as a mask: its coverage painted in the quad's fill colour (monochrome Lucide icons).
    pub fn mask(mut self, layer: u32) -> Quad {
        self.tex = [1.0, layer as f32, 0.0, 1.0];
        self
    }
    /// The media texture over the rect inset by `inset` px, `uv` = the part of the picture shown.
    pub fn media(mut self, inset: f32, uv: [f32; 4]) -> Quad {
        self.tex = [2.0, 0.0, inset, 0.0];
        self.uv = uv;
        self
    }
    /// Picture `layer` (album art, image frame) over the rect, `uv` = the part shown.
    pub fn picture(mut self, layer: u32, uv: [f32; 4]) -> Quad {
        self.tex = [3.0, layer as f32, 0.0, 0.0];
        self.uv = uv;
        self
    }
    /// Blur a picture quad: sample lod mip levels down.
    pub fn blurred(mut self, lod: f32) -> Quad {
        self.tex[0] = 3.0 + lod.max(0.0);
        self
    }
    pub fn clipped(mut self, clip: [f32; 4]) -> Quad {
        self.clip = clip;
        self
    }
    /// Scale about the rect's centre (pressed buttons, magnified icons).
    pub fn scaled(mut self, k: f32) -> Quad {
        let [x, y, w, h] = self.rect;
        self.rect = [x + w * (1.0 - k) / 2.0, y + h * (1.0 - k) / 2.0, w * k, h * k];
        self.shape[0] *= k;
        self
    }
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Globals {
    size: [f32; 2],
    _pad: [f32; 2],
}

/// Immutable handles shared by windows on the same device and surface format.
#[derive(Clone)]
pub(crate) struct Shared {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    empty: wgpu::Texture,
    empty_view: wgpu::TextureView,
}

pub(crate) struct UiPipeline {
    shared: Shared,
    globals: wgpu::Buffer,
    instances: wgpu::Buffer,
    capacity: usize,
    icons: wgpu::Texture,
    icons_view: wgpu::TextureView,
    media: wgpu::Texture,
    media_view: wgpu::TextureView,
    pictures: wgpu::Texture,
    pictures_view: wgpu::TextureView,
    group: wgpu::BindGroup,
    count: u32,
}

fn tex2d(device: &wgpu::Device, w: u32, h: u32, layers: u32, mips: u32, label: &str) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: layers },
        mip_level_count: mips,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
        texture_binding_view_dimension: None,
    })
}

impl Shared {
    pub(crate) fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("ui.wgsl"), source: wgpu::ShaderSource::Wgsl(include_str!("ui.wgsl").into()) });
        let tex_entry = |binding, view_dimension| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension, multisampled: false },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ui"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
                tex_entry(1, wgpu::TextureViewDimension::D2Array),
                tex_entry(2, wgpu::TextureViewDimension::D2),
                tex_entry(4, wgpu::TextureViewDimension::D2Array),
                wgpu::BindGroupLayoutEntry { binding: 3, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering), count: None },
            ],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("ui"), bind_group_layouts: &[Some(&layout)], ..Default::default() });
        let attributes = wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4, 2 => Float32x4, 3 => Float32x4, 4 => Float32x4, 5 => Float32x4, 6 => Float32x4, 7 => Float32x4, 8 => Float32x4, 9 => Float32x4, 10 => Float32x4, 11 => Float32x4];
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("ui"),
            layout: Some(&pl),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_ui"),
                buffers: &[Some(wgpu::VertexBufferLayout { array_stride: std::mem::size_of::<Quad>() as u64, step_mode: wgpu::VertexStepMode::Instance, attributes: &attributes })],
                compilation_options: Default::default(),
            },
            primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_ui"),
                targets: &[Some(wgpu::ColorTargetState { format, blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING), write_mask: wgpu::ColorWrites::ALL })],
                compilation_options: Default::default(),
            }),
            multiview_mask: None,
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("ui trilinear"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });
        // A 1-layer D2Array keeps the shader bindings valid until the first upload.
        let empty = tex2d(device, 1, 1, 1, 1, "empty image array");
        let empty_view = array_view(&empty);
        Self { pipeline, layout, sampler, empty, empty_view }
    }
}

fn array_view(texture: &wgpu::Texture) -> wgpu::TextureView {
    texture.create_view(&wgpu::TextureViewDescriptor { dimension: Some(wgpu::TextureViewDimension::D2Array), ..Default::default() })
}

impl UiPipeline {
    pub(crate) fn new(device: &wgpu::Device, queue: &wgpu::Queue, shared: &Shared) -> UiPipeline {
        let globals = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("ui globals"),
            size: std::mem::size_of::<Globals>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let capacity = 64;
        let instances = Self::instance_buffer(device, capacity);
        let media = tex2d(device, 1, 1, 1, 1, "start media");
        queue.write_texture(media.as_image_copy(), &[0; 4], wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4), rows_per_image: None }, wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 });
        let media_view = media.create_view(&wgpu::TextureViewDescriptor::default());
        let group = Self::bind_group(device, &shared.layout, &globals, &shared.empty_view, &media_view, &shared.empty_view, &shared.sampler);
        UiPipeline {
            shared: shared.clone(), globals, instances, capacity, media, media_view, group, count: 0,
            icons: shared.empty.clone(), icons_view: shared.empty_view.clone(),
            pictures: shared.empty.clone(), pictures_view: shared.empty_view.clone(),
        }
    }

    fn rebind(&mut self, device: &wgpu::Device) {
        self.group = Self::bind_group(device, &self.shared.layout, &self.globals, &self.icons_view, &self.media_view, &self.pictures_view, &self.shared.sampler);
    }

    pub(crate) fn release_transient(&mut self, device: &wgpu::Device) {
        if self.capacity > 64 {
            self.capacity = 64;
            self.instances = Self::instance_buffer(device, self.capacity);
            self.count = 0;
        }
    }

    fn instance_buffer(device: &wgpu::Device, capacity: usize) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("ui quads"),
            size: (capacity * std::mem::size_of::<Quad>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    fn bind_group(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, globals: &wgpu::Buffer, icons: &wgpu::TextureView, media: &wgpu::TextureView, pictures: &wgpu::TextureView, sampler: &wgpu::Sampler) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("ui"),
            layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: globals.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(icons) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(media) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::Sampler(sampler) },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(pictures) },
            ],
        })
    }

    /// One icon layer: `mips[k]` = premultiplied RGBA8 rows of `ICON_SIZE >> k` px.
    pub(crate) fn set_icon(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, layer: u32, mips: &[Vec<u8>]) {
        for (level, pixels) in mips.iter().enumerate().take(ICON_MIPS as usize) {
            let edge = (ICON_SIZE >> level).max(1);
            if pixels.len() != (edge * edge * 4) as usize || layer >= ICON_LAYERS {
                return;
            }
            if self.icons.width() == 1 {
                self.icons = tex2d(device, ICON_SIZE, ICON_SIZE, ICON_LAYERS, ICON_MIPS, "dock icons");
                self.icons_view = array_view(&self.icons);
                self.rebind(device);
            }
            queue.write_texture(
                wgpu::TexelCopyTextureInfo { texture: &self.icons, mip_level: level as u32, origin: wgpu::Origin3d { x: 0, y: 0, z: layer }, aspect: wgpu::TextureAspect::All },
                pixels,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(edge * 4), rows_per_image: Some(edge) },
                wgpu::Extent3d { width: edge, height: edge, depth_or_array_layers: 1 },
            );
        }
    }

    /// One picture layer: `mips[k]` = premultiplied RGBA8 rows of `PICTURE_SIZE >> k` px.
    pub(crate) fn set_picture(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, layer: u32, mips: &[Vec<u8>]) {
        for (level, pixels) in mips.iter().enumerate().take(PICTURE_MIPS as usize) {
            let edge = (PICTURE_SIZE >> level).max(1);
            if pixels.len() != (edge * edge * 4) as usize || layer >= PICTURE_LAYERS {
                return;
            }
            if self.pictures.width() == 1 {
                self.pictures = tex2d(device, PICTURE_SIZE, PICTURE_SIZE, PICTURE_LAYERS, PICTURE_MIPS, "widget pictures");
                self.pictures_view = array_view(&self.pictures);
                self.rebind(device);
            }
            queue.write_texture(
                wgpu::TexelCopyTextureInfo { texture: &self.pictures, mip_level: level as u32, origin: wgpu::Origin3d { x: 0, y: 0, z: layer }, aspect: wgpu::TextureAspect::All },
                pixels,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(edge * 4), rows_per_image: Some(edge) },
                wgpu::Extent3d { width: edge, height: edge, depth_or_array_layers: 1 },
            );
        }
    }

    /// The Start button picture (premultiplied RGBA8, `w * h * 4`); reallocated only when its size changes.
    pub(crate) fn set_media(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, w: u32, h: u32, pixels: &[u8]) {
        if w == 0 || h == 0 || pixels.len() != (w * h * 4) as usize {
            return;
        }
        if (self.media.width(), self.media.height()) != (w, h) {
            self.media = tex2d(device, w, h, 1, 1, "start media");
            self.media_view = self.media.create_view(&wgpu::TextureViewDescriptor::default());
            self.rebind(device);
        }
        queue.write_texture(self.media.as_image_copy(), pixels, wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: Some(h) }, wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 });
    }

    pub(crate) fn prepare(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, size: [f32; 2], quads: &[Quad]) {
        queue.write_buffer(&self.globals, 0, bytemuck::bytes_of(&Globals { size, _pad: [0.0; 2] }));
        if quads.len() > self.capacity {
            self.capacity = quads.len().next_power_of_two();
            self.instances = Self::instance_buffer(device, self.capacity);
        }
        if !quads.is_empty() {
            queue.write_buffer(&self.instances, 0, bytemuck::cast_slice(quads));
        }
        self.count = quads.len() as u32;
    }

    /// The quads `range` of the last `prepare`.
    pub(crate) fn draw(&self, pass: &mut wgpu::RenderPass<'_>, range: std::ops::Range<u32>) {
        if range.is_empty() {
            return;
        }
        pass.set_pipeline(&self.shared.pipeline);
        pass.set_bind_group(0, &self.group, &[]);
        pass.set_vertex_buffer(0, self.instances.slice(..(self.count as u64 * std::mem::size_of::<Quad>() as u64)));
        pass.draw(0..4, range);
    }
}

/// Does this device draw? One white rectangle on a small off-screen target (`shared`: its BGRA pipeline), read back.
/// None: no answer in time, or the read failed.
pub(crate) fn draws(device: &wgpu::Device, queue: &wgpu::Queue, shared: &Shared) -> Option<bool> {
    const W: u32 = 64; // 256 bytes a row, as a copy to a buffer wants it
    const H: u32 = 8;
    let mut ui = UiPipeline::new(device, queue, shared);
    ui.prepare(device, queue, [W as f32, H as f32], &[Quad::new(0.0, 0.0, W as f32, H as f32, [1.0; 4])]);
    let size = wgpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 };
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("draw check"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Bgra8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    let read = device.create_buffer(&wgpu::BufferDescriptor { label: Some("draw check"), size: (W * H * 4) as u64, usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("draw check"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
            })],
            ..Default::default()
        });
        ui.draw(&mut pass, 0..1);
    }
    encoder.copy_texture_to_buffer(
        target.as_image_copy(),
        wgpu::TexelCopyBufferInfo { buffer: &read, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(W * 4), rows_per_image: None } },
        size,
    );
    let index = queue.submit([encoder.finish()]);
    let (tx, rx) = std::sync::mpsc::channel();
    read.map_async(wgpu::MapMode::Read, .., move |r| {
        let _ = tx.send(r.is_ok());
    });
    device.poll(wgpu::PollType::Wait { submission_index: index, timeout: Some(std::time::Duration::from_secs(2)) }).ok()?;
    if !rx.try_recv().ok()? {
        return None;
    }
    let drawn = read.get_mapped_range(..).ok()?.iter().any(|&b| b != 0);
    read.unmap();
    Some(drawn)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a Windows DX12 adapter"]
    fn every_adapter_of_this_pc_passes_the_draw_check() {
        let instance = crate::instance();
        let adapters = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::DX12));
        assert!(!adapters.is_empty());
        for adapter in adapters {
            let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).unwrap();
            let shared = Shared::new(&device, wgpu::TextureFormat::Bgra8Unorm);
            let at = std::time::Instant::now();
            let drawn = draws(&device, &queue, &shared);
            println!("{}: {drawn:?} in {:?}", adapter.get_info().name, at.elapsed());
            assert_eq!(drawn, Some(true), "{}", adapter.get_info().name);
        }
    }

    #[test]
    #[ignore = "requires a Windows DX12 adapter"]
    fn image_arrays_allocate_independently_on_the_first_valid_upload() {
        let instance = crate::instance();
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).unwrap();
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).unwrap();
        let mut ui = UiPipeline::new(&device, &queue, &Shared::new(&device, wgpu::TextureFormat::Bgra8Unorm));
        let placeholder = ui.icons.clone();
        assert_eq!(ui.pictures, placeholder);

        let icons = [vec![255; (ICON_SIZE * ICON_SIZE * 4) as usize]];
        ui.set_icon(&device, &queue, ICON_LAYERS, &icons);
        ui.set_icon(&device, &queue, 0, &[vec![255; 4]]);
        assert_eq!(ui.icons, placeholder);

        ui.set_icon(&device, &queue, ICON_LAYERS - 1, &icons);
        let icon_array = ui.icons.clone();
        assert_eq!(icon_array.depth_or_array_layers(), ICON_LAYERS);
        assert_eq!(icon_array.mip_level_count(), ICON_MIPS);
        assert_eq!(ui.pictures, placeholder);

        let pictures = [vec![255; (PICTURE_SIZE * PICTURE_SIZE * 4) as usize]];
        ui.set_picture(&device, &queue, PICTURE_LAYERS - 1, &pictures);
        assert_eq!(ui.pictures.depth_or_array_layers(), PICTURE_LAYERS);
        assert_eq!(ui.pictures.mip_level_count(), PICTURE_MIPS);
        ui.set_icon(&device, &queue, 0, &icons);
        assert_eq!(ui.icons, icon_array);

        queue.submit([]);
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    }

    #[test]
    fn the_ui_shader_validates_and_matches_the_instance_layout() {
        let src = include_str!("ui.wgsl");
        let module = naga::front::wgsl::parse_str(src).unwrap_or_else(|e| panic!("{}", e.emit_to_string(src)));
        naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::empty()).validate(&module).expect("valid WGSL");
        // 12 vec4 attributes.
        assert_eq!(std::mem::size_of::<Quad>(), 12 * 16);
    }

    #[test]
    fn scaling_keeps_the_centre() {
        let q = Quad::new(10.0, 20.0, 40.0, 30.0, [1.0; 4]).radius(8.0).scaled(0.5);
        assert_eq!(q.rect, [20.0, 27.5, 20.0, 15.0]);
        assert_eq!(q.shape[0], 4.0);
    }
}
