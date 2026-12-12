//! GPU genie: the window's snapshot (with its mip chain) on a 64 x 64 vertex grid deformed row by row, presented in a
//! short-lived DirectComposition overlay window. The app owns the window and the timing (lucent-core's genie thread
//! paces frames on `DwmFlush`); this module only turns rows into pixels, on the docks' shared device.

use std::sync::OnceLock;
use std::time::Instant;

use crate::Gpu;

/// Opt-in frame timing (LUCENT_PERF=1): the app's perf log, same file, so one run reads as one story.
fn perf(line: &str) {
    if std::env::var_os("LUCENT_PERF").is_none() {
        return;
    }
    static F: OnceLock<Option<std::fs::File>> = OnceLock::new();
    let f = F.get_or_init(|| {
        let dir = std::path::PathBuf::from(std::env::var_os("APPDATA")?).join("lucent-obsidian");
        std::fs::create_dir_all(&dir).ok()?;
        std::fs::OpenOptions::new().create(true).append(true).open(dir.join("perf.log")).ok()
    });
    use std::io::Write;
    if let Some(f) = f {
        let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
        let _ = writeln!(&*f, "{at} {line}");
    }
}

/// Tier the environment picked for the overlay swapchain (tests on a real machine: 1 / 2 frames in flight).
fn frame_latency() -> u32 {
    std::env::var("LUCENT_GENIE_LATENCY").ok().and_then(|v| v.parse::<u32>().ok()).map_or(1, |v| v.clamp(1, 3))
}

/// `AutoVsync` when LUCENT_GENIE_VSYNC=1, else the default no-vsync (paced by DwmFlush).
fn present_mode() -> wgpu::PresentMode {
    if std::env::var_os("LUCENT_GENIE_VSYNC").is_some() { wgpu::PresentMode::AutoVsync } else { wgpu::PresentMode::AutoNoVsync }
}

/// Grid vertices per side.
pub const GRID: usize = 64;

/// One grid row: screen `y`, the walls `l` / `r` (px in the overlay) and the source row `v` (0 top .. 1 bottom).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Row {
    pub y: f32,
    pub l: f32,
    pub r: f32,
    pub v: f32,
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct GenieU {
    size_alpha: [f32; 4],
    rows: [Row; GRID],
}

/// Triangle list over the grid: two triangles per cell.
fn grid_indices() -> Vec<u16> {
    let n = GRID as u16;
    let mut out = Vec::with_capacity((GRID - 1) * (GRID - 1) * 6);
    for j in 0..n - 1 {
        for i in 0..n - 1 {
            let a = j * n + i;
            out.extend_from_slice(&[a, a + 1, a + n, a + 1, a + n + 1, a + n]);
        }
    }
    out
}

/// Pipeline and sampler, built once per device.
pub struct GeniePipeline {
    gpu: Gpu,
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    indices: wgpu::Buffer,
}

/// One overlay: its surface, the snapshot texture and the per-frame uniforms.
pub struct GenieSurface {
    gpu: Gpu,
    pipeline: wgpu::RenderPipeline,
    indices: wgpu::Buffer,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    uniforms: wgpu::Buffer,
    group: wgpu::BindGroup,
}

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8Unorm;

impl GeniePipeline {
    pub fn new(gpu: &Gpu) -> GeniePipeline {
        let device = &gpu.device;
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("genie.wgsl"), source: wgpu::ShaderSource::Wgsl(include_str!("genie.wgsl").into()) });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("genie"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry { binding: 1, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering), count: None },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
            ],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("genie"), bind_group_layouts: &[Some(&layout)], ..Default::default() });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("genie"),
            layout: Some(&pl),
            vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs_genie"), buffers: &[], compilation_options: Default::default() },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_genie"),
                targets: &[Some(wgpu::ColorTargetState { format: FORMAT, blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING), write_mask: wgpu::ColorWrites::ALL })],
                compilation_options: Default::default(),
            }),
            multiview_mask: None,
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("genie trilinear"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });
        let data = grid_indices();
        let indices = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("genie grid"),
            size: (data.len() * 2) as u64,
            usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        gpu.queue.write_buffer(&indices, 0, bytemuck::cast_slice(&data));
        GeniePipeline { gpu: gpu.clone(), pipeline, layout, sampler, indices }
    }

    /// A surface on `hwnd` (a `WS_EX_NOREDIRECTIONBITMAP` window, `width` x `height` px) showing `levels`: the
    /// snapshot's BGRA mip chain, level 0 first, each `(w, h, pixels)` top-down and half the previous one.
    pub fn surface(&self, hwnd: isize, width: u32, height: u32, levels: &[(u32, u32, &[u8])]) -> Result<GenieSurface, String> {
        let gpu = &self.gpu;
        let raw = std::num::NonZeroIsize::new(hwnd).ok_or("no window")?;
        let handle = wgpu::rwh::RawWindowHandle::Win32(wgpu::rwh::Win32WindowHandle::new(raw));
        // SAFETY: the caller keeps `hwnd` alive until the returned surface is dropped (it destroys the window after).
        let surface = unsafe { gpu.instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle { raw_display_handle: Some(wgpu::rwh::RawDisplayHandle::Windows(wgpu::rwh::WindowsDisplayHandle::new())), raw_window_handle: handle }) }.map_err(|e| format!("genie surface: {e}"))?;
        let caps = surface.get_capabilities(&gpu.adapter);
        if !caps.formats.contains(&FORMAT) || !caps.alpha_modes.contains(&wgpu::CompositeAlphaMode::PreMultiplied) {
            return Err("genie: no BGRA premultiplied surface".into());
        }
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: FORMAT,
            width: width.max(1),
            height: height.max(1),
            // Paced by DwmFlush on the genie thread: a vsynced present would wait a second refresh.
            present_mode: present_mode(),
            desired_maximum_frame_latency: frame_latency(),
            alpha_mode: wgpu::CompositeAlphaMode::PreMultiplied,
            view_formats: vec![],
            color_space: wgpu::SurfaceColorSpace::Auto,
        };
        surface.configure(&gpu.device, &config);

        let (w0, h0, _) = *levels.first().ok_or("genie: empty snapshot")?;
        let tex = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("genie snapshot"),
            size: wgpu::Extent3d { width: w0, height: h0, depth_or_array_layers: 1 },
            mip_level_count: levels.len() as u32,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        for (level, &(w, h, px)) in levels.iter().enumerate() {
            // Each level must be the size wgpu derives for it (floor halving, as the snapshot's own mips).
            if (w, h) != ((w0 >> level).max(1), (h0 >> level).max(1)) || px.len() != (w * h * 4) as usize {
                return Err(format!("genie: mip {level} is {w}x{h}"));
            }
            gpu.queue.write_texture(
                wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: level as u32, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                px,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: Some(h) },
                wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            );
        }
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        let uniforms = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("genie uniforms"),
            size: std::mem::size_of::<GenieU>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("genie"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                wgpu::BindGroupEntry { binding: 2, resource: uniforms.as_entire_binding() },
            ],
        });
        Ok(GenieSurface { gpu: gpu.clone(), pipeline: self.pipeline.clone(), indices: self.indices.clone(), surface, config, uniforms, group })
    }
}

impl GenieSurface {
    /// Draw the grid placed by `rows` at `alpha` and present. False when the surface could not take a frame
    /// (window still hidden, lost). `wait`: block until the GPU finished it (the first frame, before the real
    /// window is hidden under it).
    pub fn draw(&self, rows: &[Row; GRID], alpha: f32, wait: bool) -> bool {
        let started = Instant::now();
        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(f) | wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.surface.configure(&self.gpu.device, &self.config);
                return false;
            }
            _ => return false,
        };
        let u = GenieU { size_alpha: [self.config.width as f32, self.config.height as f32, alpha.clamp(0.0, 1.0), 0.0], rows: *rows };
        self.gpu.queue.write_buffer(&self.uniforms, 0, bytemuck::bytes_of(&u));
        let view = frame.texture.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self.gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("genie") });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("genie"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.group, &[]);
            pass.set_index_buffer(self.indices.slice(..), wgpu::IndexFormat::Uint16);
            pass.draw_indexed(0..((GRID - 1) * (GRID - 1) * 6) as u32, 0, 0..1);
        }
        let submitted = started.elapsed().as_secs_f32() * 1e3;
        self.gpu.queue.submit([encoder.finish()]);
        let before_present = started.elapsed().as_secs_f32() * 1e3;
        self.gpu.queue.present(frame);
        let presented = started.elapsed().as_secs_f32() * 1e3;
        if wait {
            let _ = self.gpu.device.poll(wgpu::PollType::wait_indefinitely());
        }
        perf(&format!("genie gpu acquire={submitted:.2}ms submit={:.2}ms present={:.2}ms wait={}", before_present - submitted, presented - before_present, wait));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_genie_shader_validates_and_matches_its_uniforms() {
        let src = include_str!("genie.wgsl");
        let module = naga::front::wgsl::parse_str(src).unwrap_or_else(|e| panic!("{}", e.emit_to_string(src)));
        naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::empty()).validate(&module).expect("valid WGSL");
        let span = module.types.iter().find(|(_, t)| t.name.as_deref() == Some("GenieU")).map(|(_, t)| match t.inner {
            naga::TypeInner::Struct { span, .. } => span as usize,
            _ => 0,
        });
        assert_eq!(span, Some(std::mem::size_of::<GenieU>()));
    }

    #[test]
    fn the_grid_covers_every_cell_with_two_triangles() {
        let idx = grid_indices();
        assert_eq!(idx.len(), 63 * 63 * 6);
        assert_eq!(*idx.iter().max().unwrap() as usize, GRID * GRID - 1);
        // First cell: (0,0) (1,0) (0,1) and (1,0) (1,1) (0,1).
        assert_eq!(&idx[..6], &[0, 1, 64, 1, 65, 64]);
    }
}
