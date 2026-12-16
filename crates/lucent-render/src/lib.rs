//! wgpu side of the native dock: a DirectComposition swapchain (per-pixel premultiplied alpha), the DXGI
//! frame upload, the multi-pass WGSL liquid glass (`glass.wgsl`, a port of LiquidGlassCanvas.tsx), the dock UI
//! quads (`ui`) and text (`text`) on top of it.
//!
//! Nothing here runs on its own: the app calls `upload` when DXGI publishes a frame and `render` when it
//! wants a frame on screen. The blur chain only re-runs for a new frame or new optics (`blur_key`); a cursor
//! move re-runs the composite pass alone (limited to the capsule's viewport), and an idle desktop submits
//! nothing at all.

pub mod frost;
pub mod genie;
pub mod text;
pub mod ui;

pub use frost::{Frost, bright_diffusion, frost_preset};
pub use text::{DISPLAY, FONTS, Text, TextDraw, TextStyle, set_font};
pub use ui::{ICON_LAYERS, ICON_MIPS, ICON_SIZE, NO_CLIP, PICTURE_LAYERS, PICTURE_MIPS, PICTURE_SIZE, Quad, Rgba};

/// Uniform slot stride for the blur passes (the minimum dynamic-offset alignment wgpu guarantees).
const SLOT: u64 = 256;
/// 6 levels down + 5 up + 2 Gaussian passes.
const MAX_PASSES: u64 = 13;
/// Glass shapes drawn in one frame: the capsule and the open cards over it (a flyout, a menu).
const MAX_GLASS: usize = 3;

/// The glass hover state (port of `GlassHover` in src/lib/magnify.ts), all in CSS px.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Hover {
    /// 0..1 envelope.
    pub active: f32,
    /// Spring-smoothed cursor X from the pill's left edge.
    pub x: f32,
    /// Velocity of `x`, px/s (leans the droplet).
    pub vel: f32,
    /// −1 at the screen-edge rim .. +1 at the screen-centre rim.
    pub y: f32,
    /// Droplet sigma.
    pub radius: f32,
    /// The music: the tallest crest along the capsule (0 = none).
    pub wave: f32,
    /// Where those bulges are, radians (advances with the music).
    pub phase: f32,
}

/// Everything the composite pass needs besides the hover.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    pub frost: Frost,
    /// Corner radius, CSS px.
    pub radius: f32,
    /// Transparent canvas around the pill on every side, CSS px (droplet, stretch, shadow room).
    pub pad: f32,
    pub dpr: f32,
    /// Eased mean luminance behind the pill, 0..1.
    pub lum: f32,
    /// Solid surface colour painted when `frost.pure` is 1.
    pub body: [f32; 3],
    /// 0 keeps the capsule rigid (« Effet de bulle » off).
    pub bulge: f32,
    /// +1 docked at the bottom, −1 at the top.
    pub edge_dir: f32,
    /// Ambient palette (Ambiance Musique) and how much of it shows; white / 0 when off.
    pub ambient: [[f32; 3]; 3],
    pub ambient_mix: f32,
    pub tint_fill: f32,
    /// 0..1, the whole glass (auto-hide « Fondu »).
    pub opacity: f32,
    /// « Transparent »: no fill at all, only the 1 px rim.
    pub hollow: bool,
    /// A widget drop melting out of / into the capsule: centre from the pill centre (CSS px, y down), radius and the
    /// smooth-union width; radius 0 = none. `GlassDraw::viewport` must reach it (`reach`).
    pub blob: [f32; 4],
    /// Extra half-width of the drop (CSS px): 0 = round, else a capsule as wide as the pulled widget.
    pub blob_ext: f32,
    /// Extra room above and below the capsule in `viewport` (CSS px), for the drop.
    pub reach: f32,
}

/// Where the glass goes this frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlassDraw {
    pub look: Look,
    pub hover: Hover,
    /// The capsule plus `look.pad` on every side, `[x, y, w, h]` px in the target.
    pub viewport: [f32; 4],
    /// The capsule inside the uploaded frame, `[x, y, w, h]` source px.
    pub inner: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct BlurU {
    halfpixel: [f32; 2],
    offset: f32,
    sigma: f32,
    dir: [f32; 2],
    _pad: [f32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct CompU {
    size: [f32; 2],
    pad: [f32; 2],
    inner: [f32; 4],
    tint: [f32; 4],
    body: [f32; 4],
    amb: [[f32; 4]; 3],
    p0: [f32; 4],
    p1: [f32; 4],
    p2: [f32; 4],
    p3: [f32; 4],
    geo: [f32; 4],
    blob: [f32; 4],
    fx: [f32; 4],
}

#[derive(Clone)]
struct Target {
    tex: wgpu::Texture,
    view: wgpu::TextureView,
    w: u32,
    h: u32,
}

/// The frosted copies of the backdrop for one depth of blur.
struct Blur {
    uniforms: wgpu::Buffer,
    /// Output of each pass: `levels` down, `levels - 1` up, then two half-res Gaussian ones. Some share a texture.
    chain: Vec<Target>,
    levels: u32,
    /// Input of each pass (the source, then the previous target).
    groups: Vec<wgpu::BindGroup>,
    comp_group: Option<wgpu::BindGroup>,
    key: Option<(u64, u32, u32, u32)>,
}

impl Blur {
    /// Drop everything that reads the capture.
    fn clear(&mut self) {
        self.comp_group = None;
        self.groups.clear();
        self.chain.clear();
        self.levels = 0;
        self.key = None;
    }
}

/// The upsweep can overwrite each smaller downsample once it has been read. Keep the first
/// half-resolution image for the composite's sharp sample, and use two more half-resolution
/// targets for the final upsample and the Gaussian ping-pong.
fn blur_chain<T: Clone>(levels: u32, mut allocate: impl FnMut(u32) -> T) -> Vec<T> {
    let mut passes: Vec<_> = (1..=levels).map(&mut allocate).collect();
    for index in (1..levels as usize - 1).rev() {
        passes.push(passes[index].clone());
    }
    let half = allocate(1);
    passes.push(half.clone());
    passes.push(allocate(1));
    passes.push(half);
    passes
}

pub struct GlassRenderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    sampler: wgpu::Sampler,
    blur_layout: wgpu::BindGroupLayout,
    comp_layout: wgpu::BindGroupLayout,
    down: wgpu::RenderPipeline,
    up: wgpu::RenderPipeline,
    gauss: wgpu::RenderPipeline,
    comp: wgpu::RenderPipeline,
    comp_uniforms: wgpu::Buffer,
    /// Raw capture (BGRA), reused until the captured region changes size.
    source: Option<Target>,
    /// The capsule's frost, and the cards' (deeper, made only while one is open).
    blurs: [Blur; 2],
    frame_seq: u64,
    /// Bytes handed to `write_texture` since the last submit. Each upload sits in a staging buffer until a submit: a
    /// bar that draws nothing (behind a fullscreen game) while its captures keep coming filled the GPU and froze the PC.
    staged: u64,
    ui: ui::UiPipeline,
    text_cache: glyphon::Cache,
    text: Text,
    /// Active on HDR displays (`Rgba16Float` scRGB swapchain): SDR white level in scRGB units (1.0 = 80 nits).
    hdr_sdr_white: Option<f32>,
    hdr_present: Option<wgpu::RenderPipeline>,
    hdr_uniforms: Option<wgpu::Buffer>,
    hdr_scene: Option<Target>,
    hdr_group: Option<wgpu::BindGroup>,
}

/// A DX12 instance whose swapchains are made for a DirectComposition visual (`CreateSwapChainForComposition`):
/// the only presentation path with per-pixel alpha on a `WS_EX_NOREDIRECTIONBITMAP` window.
///
/// Uses OS-native FXC (`D3DCompiler_47.dll` in System32, SM 5.1) instead of `Dx12Compiler::DynamicDxc`:
/// `DynamicDxc` calls `LoadLibraryW("dxcompiler.dll")` which searches `PATH` and can hijack incompatible
/// third-party builds (e.g. Obsidian.md's Google Dawn `dxcompiler.dll`), crashing with `0xC000001D`.
pub fn instance() -> wgpu::Instance {
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = wgpu::Backends::DX12;
    desc.backend_options.dx12.presentation_system = wgpu::Dx12SwapchainKind::DxgiFromVisual;
    desc.backend_options.dx12.shader_compiler = wgpu::Dx12Compiler::Fxc;
    wgpu::Instance::new(desc)
}

fn target(device: &wgpu::Device, w: u32, h: u32, format: wgpu::TextureFormat, usage: wgpu::TextureUsages, label: &str) -> Target {
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
    Target { tex, view, w, h }
}

/// The GPU device is gone (driver reset, wake from sleep): nothing can be drawn on it again.
static DEVICE_LOST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// True once the device was lost: the app starts again with a new one.
pub fn device_lost() -> bool {
    DEVICE_LOST.load(std::sync::atomic::Ordering::Relaxed)
}

/// Where a GPU error goes (the app's exit.log); set once at start.
pub static ERROR_LOG: std::sync::OnceLock<fn(&str)> = std::sync::OnceLock::new();

/// Which adapter the docks and their overlays must be built on (Settings › Avancé › « GPU »).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum GpuChoice {
    /// The adapter scanning out each monitor (no cross-adapter copy), else the low-power default.
    #[default]
    Auto,
    /// Force the integrated GPU: every dock renders on the iGPU, even over a discrete card.
    Integrated,
    /// Force the discrete GPU.
    Discrete,
}

static CHOICE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

static DESKTOP_PC: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// This PC has no battery: the automatic choice may use the dedicated card (see `Gpu::new`).
pub fn set_desktop_pc(desktop: bool) {
    DESKTOP_PC.store(desktop, std::sync::atomic::Ordering::Relaxed);
}

/// What every `Gpu::new` asks for from now on (the docks are rebuilt when the setting changes).
pub fn set_gpu_choice(choice: GpuChoice) {
    use std::sync::atomic::Ordering;
    CHOICE.store(match choice { GpuChoice::Auto => 0, GpuChoice::Integrated => 1, GpuChoice::Discrete => 2 }, Ordering::Relaxed);
}

/// The adapter preference in force.
pub fn gpu_choice() -> GpuChoice {
    use std::sync::atomic::Ordering;
    match CHOICE.load(Ordering::Relaxed) {
        1 => GpuChoice::Integrated,
        2 => GpuChoice::Discrete,
        _ => GpuChoice::Auto,
    }
}

/// One wgpu device shared by every dock window and the genie overlay (one per scan-out GPU): N monitors cost N
/// surfaces, never N devices.
#[derive(Clone)]
pub struct Gpu {
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    /// PCI (vendor, device) of the adapter.
    pub ids: (u32, u32),
    /// True if backed by Microsoft Basic Render Driver (WARP CPU fallback).
    pub is_software: bool,
    /// The preference this device was made for (a forced choice ignores the monitor's scan-out GPU).
    pub choice: GpuChoice,
    /// The integrated GPU this device stands in for (see `new`).
    avoided: Option<(u32, u32)>,
    text_cache: glyphon::Cache,
    ui_cache: std::sync::Arc<[std::sync::OnceLock<ui::Shared>; 3]>,
}

fn watch_errors(device: &wgpu::Device) {
    // wgpu's default answer to an error is a panic, which took the whole bar down (« Out of Memory » behind a game):
    // the error is written down and the next frame tries again.
    device.on_uncaptured_error(std::sync::Arc::new(|e: wgpu::Error| {
        let line = format!("lucent-obsidian: GPU error: {e}");
        eprintln!("{line}");
        static LOGGED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if let Some(log) = ERROR_LOG.get().filter(|_| LOGGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 20) {
            log(&line);
        }
    }));
    // A lost device draws nothing forever: the bar stayed invisible after sleep while Lucent kept the Win key.
    device.set_device_lost_callback(|reason, msg| {
        if reason == wgpu::DeviceLostReason::Unknown {
            DEVICE_LOST.store(true, std::sync::atomic::Ordering::Relaxed);
            if let Some(log) = ERROR_LOG.get() {
                log(&format!("lucent-obsidian: GPU device lost: {msg}"));
            }
        }
    });
}

impl Gpu {
    /// The GPU for `surface` (from `instance()`): `scanout`, the PCI (vendor, device) of the GPU driving the window's
    /// monitor, when that adapter can present to it, else the low-power default.
    pub fn new(instance: &wgpu::Instance, surface: &wgpu::Surface<'static>, scanout: Option<(u32, u32)>) -> Result<Gpu, String> {
        // shortcut: two identical cards match the first one; match the LUID if that ever matters.
        let all: Vec<wgpu::Adapter> = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::DX12)).into_iter().filter(|a| a.is_surface_supported(surface)).collect();
        // Tried in order: the GPU scanning out this monitor, the low-power default, every other GPU, and last Windows'
        // software renderer (WARP). A device the driver refuses or loses at creation (hybrid laptops: « Parent device is
        // lost »; GPUs older than Direct3D 12: a blank bar) no longer stops the app on the first adapter.
        let mut candidates: Vec<wgpu::Adapter> = Vec::new();
        let push = |a: wgpu::Adapter, list: &mut Vec<wgpu::Adapter>| {
            let i = a.get_info();
            if !list.iter().any(|b| {
                let j = b.get_info();
                (j.vendor, j.device, &j.name, j.device_type) == (i.vendor, i.device, &i.name, i.device_type)
            }) {
                list.push(a);
            }
        };
        // AMD's integrated GPUs lose ~260 KB in D3D12Core at every DirectComposition present (#163): a desktop PC with
        // another card draws on that one. Not a laptop: it would keep its big GPU awake on battery.
        let is_amd_igpu = |a: &wgpu::Adapter| a.get_info().vendor == 0x1002 && a.get_info().device_type == wgpu::DeviceType::IntegratedGpu;
        let avoided = (gpu_choice() == GpuChoice::Auto && DESKTOP_PC.load(std::sync::atomic::Ordering::Relaxed) && all.iter().any(|a| a.get_info().device_type == wgpu::DeviceType::DiscreteGpu))
            .then(|| all.iter().find(|a| is_amd_igpu(a)).map(|a| (a.get_info().vendor, a.get_info().device)))
            .flatten();
        if let Some((vendor, device)) = scanout {
            if let Some(a) = all.iter().find(|a| (a.get_info().vendor, a.get_info().device) == (vendor, device)) {
                push(a.clone(), &mut candidates);
            }
        }
        if let Ok(a) = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            compatible_surface: Some(surface),
            ..Default::default()
        })) {
            push(a, &mut candidates);
        }
        let (soft, hard): (Vec<_>, Vec<_>) = all.into_iter().partition(|a| a.get_info().device_type == wgpu::DeviceType::Cpu);
        hard.into_iter().chain(soft).for_each(|a| push(a, &mut candidates));
        if !candidates.iter().any(|a| a.get_info().device_type == wgpu::DeviceType::Cpu) {
            if let Ok(a) = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions { force_fallback_adapter: true, compatible_surface: Some(surface), ..Default::default() })) {
                push(a, &mut candidates);
            }
        }
        // Settings › Avancé › « GPU »: a forced processor is tried first. The scan-out match, the rest of the cards and
        // Windows' software renderer stay behind it as fallbacks, so a driver that refuses the chosen card still gives
        // a bar (a forced iGPU must never leave the docks without a device).
        let choice = gpu_choice();
        let forced = match choice {
            GpuChoice::Auto => None,
            GpuChoice::Integrated => Some(wgpu::DeviceType::IntegratedGpu),
            GpuChoice::Discrete => Some(wgpu::DeviceType::DiscreteGpu),
        };
        if let Some(wanted) = forced {
            candidates.sort_by_key(|a| a.get_info().device_type != wanted);
        } else if avoided.is_some() {
            // Still ahead of the software renderer, as a fallback.
            candidates.sort_by_key(|a| (a.get_info().device_type == wgpu::DeviceType::Cpu, is_amd_igpu(a)));
        }
        // `LUCENT_SOFTWARE_GPU=1`: WARP first, for a GPU whose driver accepts the device but draws nothing right.
        if std::env::var_os("LUCENT_SOFTWARE_GPU").is_some_and(|v| v == "1") {
            candidates.sort_by_key(|a| a.get_info().device_type != wgpu::DeviceType::Cpu);
        }
        let mut errors = Vec::new();
        let mut found = None;
        let mut blank = None;
        'adapters: for adapter in candidates {
            // DX12 sizes its shader-visible view heap from max_non_sampler_bindings (default 1 000 000 descriptors,
            // tens of MB of committed memory); the docks bind a few dozen each. Some drivers refuse that reduced
            // set: the adapter's own limits are tried next.
            let reduced = wgpu::Limits { max_non_sampler_bindings: 4096, ..wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits()) };
            for limits in [reduced, adapter.limits()] {
                match pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor { label: Some("lucent"), required_limits: limits, memory_hints: wgpu::MemoryHints::MemoryUsage, ..Default::default() })) {
                    Ok((device, queue)) => {
                        watch_errors(&device);
                        let ui = ui::Shared::new(&device, wgpu::TextureFormat::Bgra8Unorm);
                        let software = adapter.get_info().device_type == wgpu::DeviceType::Cpu;
                        // Some old cards take every command and draw nothing: a bar with no icon on it, or no bar at all
                        // (#133, #141). Tried on one rectangle, off screen; kept only if nothing else draws either.
                        if !software && ui::draws(&device, &queue, &ui) == Some(false) {
                            let line = format!("{}: accepts Direct3D 12 and draws nothing", adapter.get_info().name);
                            if let Some(log) = ERROR_LOG.get() {
                                log(&format!("lucent-obsidian: {line}"));
                            }
                            errors.push(line);
                            blank.get_or_insert((adapter, device, queue, ui));
                            continue 'adapters;
                        }
                        found = Some((adapter, device, queue, ui));
                        break 'adapters;
                    }
                    Err(e) => errors.push(format!("{}: {e}", adapter.get_info().name)),
                }
            }
        }
        let Some((adapter, device, queue, ui)) = found.or(blank) else {
            return Err(if errors.is_empty() { "no DX12 adapter can draw on this screen".into() } else { format!("request_device: {}", errors.join("; ")) });
        };
        if !errors.is_empty() {
            eprintln!("lucent-obsidian: GPU fallback to {} after: {}", adapter.get_info().name, errors.join("; "));
        }
        let info = adapter.get_info();
        let is_software = info.device_type == wgpu::DeviceType::Cpu;
        let text_cache = glyphon::Cache::new(&device);
        let ui_cache = std::sync::Arc::new([std::sync::OnceLock::from(ui), std::sync::OnceLock::new(), std::sync::OnceLock::new()]);
        Ok(Gpu { text_cache, ui_cache, instance: instance.clone(), ids: (info.vendor, info.device), choice, avoided, adapter, device, queue, is_software })
    }

    /// This device can drive a window on the monitor scanned out by `scanout` without a cross-adapter copy.
    pub fn serves(&self, scanout: Option<(u32, u32)>, surface: &wgpu::Surface<'static>) -> bool {
        // A forced processor is the same on every monitor, whatever scans it out; an automatic one must own the
        // monitor's output (no cross-adapter copy per present), but for the one `new` steps around.
        let ids_match = self.choice != GpuChoice::Auto || scanout.is_none_or(|ids| ids == self.ids || Some(ids) == self.avoided);
        ids_match && self.adapter.is_surface_supported(surface)
    }
}

impl GlassRenderer {
    /// `surface` must come from `gpu.instance`. `width` / `height`: the window's client size in physical px.
    /// `locale`: the UI language's BCP 47 tag (CJK font fallback).
    pub fn new(gpu: &Gpu, surface: wgpu::Surface<'static>, width: u32, height: u32, locale: &str) -> Result<GlassRenderer, String> {
        Self::new_with_hdr(gpu, surface, width, height, locale, None)
    }

    /// Like `new`, opting into an `Rgba16Float` scRGB swapchain when `hdr_sdr_white` is `Some(scale)`
    /// (`SDRWhiteLevel / 1000.0`, where `1.0` = 80 nits) and the surface supports `Rgba16Float`.
    pub fn new_with_hdr(gpu: &Gpu, surface: wgpu::Surface<'static>, width: u32, height: u32, locale: &str, hdr_sdr_white: Option<f32>) -> Result<GlassRenderer, String> {
        let (adapter, device, queue) = (&gpu.adapter, gpu.device.clone(), gpu.queue.clone());

        let caps = surface.get_capabilities(adapter);
        let hdr_sdr_white = hdr_sdr_white.filter(|_| caps.formats.contains(&wgpu::TextureFormat::Rgba16Float));
        // Non-sRGB on purpose: the WebGL canvas never linearised, the glass maths is tuned on gamma values.
        // On HDR displays, we still composite in extended gamma into an `Rgba16Float` offscreen target (so speculars
        // can exceed 1.0 while UI/text antialiasing stays identical), then convert to linear scRGB in `fs_scrgb_present`.
        let format = if hdr_sdr_white.is_some() {
            wgpu::TextureFormat::Rgba16Float
        } else {
            [wgpu::TextureFormat::Bgra8Unorm, wgpu::TextureFormat::Rgba8Unorm]
                .into_iter()
                .find(|f| caps.formats.contains(f))
                .ok_or_else(|| format!("no 8-bit UNORM surface format in {:?}", caps.formats))?
        };
        if !caps.alpha_modes.contains(&wgpu::CompositeAlphaMode::PreMultiplied) {
            return Err(format!("no premultiplied alpha on this surface ({:?}): DirectComposition presentation unavailable", caps.alpha_modes));
        }
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: width.max(1),
            height: height.max(1),
            present_mode: wgpu::PresentMode::AutoVsync,
            desired_maximum_frame_latency: 1,
            alpha_mode: wgpu::CompositeAlphaMode::PreMultiplied,
            view_formats: vec![],
            color_space: wgpu::SurfaceColorSpace::Auto,
        };
        surface.configure(&device, &config);

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("glass.wgsl"), source: wgpu::ShaderSource::Wgsl(include_str!("glass.wgsl").into()) });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("linear clamp"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let tex_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
            count: None,
        };
        let sampler_entry = |binding| wgpu::BindGroupLayoutEntry { binding, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering), count: None };
        let uniform_entry = |binding, dynamic| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: dynamic, min_binding_size: None },
            count: None,
        };
        let blur_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("blur"), entries: &[tex_entry(0), sampler_entry(1), uniform_entry(2, true)] });
        let comp_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("composite"), entries: &[tex_entry(0), tex_entry(1), sampler_entry(2), uniform_entry(3, true)] });
        let pipeline = |layout: &wgpu::BindGroupLayout, entry: &str, format: wgpu::TextureFormat, blend: Option<wgpu::BlendState>| {
            let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some(entry), bind_group_layouts: &[Some(layout)], ..Default::default() });
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(entry),
                layout: Some(&pl),
                vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs_main"), buffers: &[], compilation_options: Default::default() },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(entry),
                    targets: &[Some(wgpu::ColorTargetState { format, blend, write_mask: wgpu::ColorWrites::ALL })],
                    compilation_options: Default::default(),
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let chain_format = wgpu::TextureFormat::Rgba8Unorm;
        let down = pipeline(&blur_layout, "fs_down", chain_format, None);
        let up = pipeline(&blur_layout, "fs_up", chain_format, None);
        let gauss = pipeline(&blur_layout, "fs_gauss", chain_format, None);
        // Premultiplied: a card's shadow falls on the capsule under it.
        let comp = pipeline(&comp_layout, "fs_composite", format, Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING));
        let blurs = std::array::from_fn(|_| Blur {
            uniforms: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("blur uniforms"),
                size: SLOT * MAX_PASSES,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            chain: Vec::new(),
            levels: 0,
            groups: Vec::new(),
            comp_group: None,
            key: None,
        });
        let comp_uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("composite uniforms"),
            size: SLOT * MAX_GLASS as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let slot = match format {
            wgpu::TextureFormat::Rgba8Unorm => 1,
            wgpu::TextureFormat::Rgba16Float => 2,
            _ => 0,
        };
        let shared = gpu.ui_cache[slot].get_or_init(|| ui::Shared::new(&device, format));
        let ui = ui::UiPipeline::new(&device, &queue, shared);
        let text_cache = gpu.text_cache.clone();
        let text = Text::with_cache(&device, &queue, format, locale, &text_cache);
        let (hdr_present, hdr_uniforms) = if let Some(white) = hdr_sdr_white {
            let buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("hdr present uniforms"),
                size: SLOT,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let u = BlurU { halfpixel: [0.0; 2], offset: white, sigma: 0.0, dir: [0.0; 2], _pad: [0.0; 2] };
            queue.write_buffer(&buf, 0, bytemuck::bytes_of(&u));
            (Some(pipeline(&blur_layout, "fs_scrgb_present", format, None)), Some(buf))
        } else {
            (None, None)
        };
        Ok(GlassRenderer {
            ui,
            text_cache,
            text,
            device,
            queue,
            surface,
            config,
            sampler,
            blur_layout,
            comp_layout,
            down,
            up,
            gauss,
            comp,
            comp_uniforms,
            source: None,
            blurs,
            frame_seq: 0,
            staged: 0,
            hdr_sdr_white,
            hdr_present,
            hdr_uniforms,
            hdr_scene: None,
            hdr_group: None,
        })
    }

    pub fn is_hdr(&self) -> bool {
        self.hdr_sdr_white.is_some()
    }

    /// Update the SDR white level scale (`SDRWhiteLevel / 1000.0`) on an active HDR surface.
    pub fn set_hdr_white(&mut self, sdr_white_scale: f32) {
        if let (Some(cur), Some(buf)) = (&mut self.hdr_sdr_white, &self.hdr_uniforms) {
            if (*cur - sdr_white_scale).abs() > 1e-4 {
                *cur = sdr_white_scale;
                let u = BlurU { halfpixel: [0.0; 2], offset: sdr_white_scale, sigma: 0.0, dir: [0.0; 2], _pad: [0.0; 2] };
                self.queue.write_buffer(buf, 0, bytemuck::bytes_of(&u));
            }
        }
    }

    fn ensure_hdr_scene(&mut self) {
        let (w, h) = (self.config.width, self.config.height);
        if self.hdr_scene.as_ref().is_some_and(|s| (s.w, s.h) == (w, h)) && self.hdr_group.is_some() {
            return;
        }
        let Some(buf) = self.hdr_uniforms.as_ref() else { return };
        let scene = target(
            &self.device,
            w,
            h,
            wgpu::TextureFormat::Rgba16Float,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            "hdr scene",
        );
        let group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("hdr present"),
            layout: &self.blur_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&scene.view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: buf, offset: 0, size: wgpu::BufferSize::new(std::mem::size_of::<BlurU>() as u64) }),
                },
            ],
        });
        self.hdr_scene = Some(scene);
        self.hdr_group = Some(group);
    }

    /// New window size (physical px): resize, DPI change, other monitor.
    pub fn resize(&mut self, width: u32, height: u32) {
        let (width, height) = (width.max(1), height.max(1));
        if (width, height) != (self.config.width, self.config.height) {
            self.config.width = width;
            self.config.height = height;
            self.surface.configure(&self.device, &self.config);
            self.hdr_scene = None;
            self.hdr_group = None;
        }
    }

    /// A new backdrop: tightly packed BGRA rows (`width * height * 4`). The texture is reused while the size
    /// stays; a new size also drops the blur chain.
    pub fn upload(&mut self, width: u32, height: u32, bgra: &[u8]) {
        if width == 0 || height == 0 || bgra.len() != (width * height * 4) as usize {
            return;
        }
        if self.source.as_ref().is_none_or(|s| (s.w, s.h) != (width, height)) {
            // The bind groups retain the old capture and its blur textures.
            // A hidden dock may not present another frame for some time.
            self.blurs.iter_mut().for_each(Blur::clear);
            self.source = Some(target(&self.device, width, height, wgpu::TextureFormat::Bgra8Unorm, wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST, "source"));
        }
        let source = self.source.as_ref().expect("source texture");
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &source.tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            bgra,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(width * 4), rows_per_image: Some(height) },
            wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        );
        self.frame_seq += 1;
        self.staged(bgra.len());
    }

    /// Submit the uploads waiting for a frame once they pass 16 MB, so their staging memory is given back even when
    /// nothing is drawn.
    fn staged(&mut self, bytes: usize) {
        self.staged += bytes as u64;
        if self.staged > 16 << 20 {
            self.queue.submit(std::iter::empty());
            let _ = self.device.poll(wgpu::PollType::Poll);
            self.staged = 0;
        }
    }

    pub fn has_frame(&self) -> bool {
        self.source.is_some()
    }

    /// Text measurement for layout (same shaping as what `render` draws).
    pub fn text(&mut self) -> &mut Text {
        &mut self.text
    }

    /// The UI language changed: a new font system for its CJK fallback (the window and its GPU state stay).
    pub fn set_locale(&mut self, locale: &str) {
        self.text = Text::with_cache(&self.device, &self.queue, self.config.format, locale, &self.text_cache);
    }

    /// Drop scratch resources for a hidden dock. Keep the captured input and live
    /// image layers so the very first frame after a game has the correct contents.
    pub fn release_transient(&mut self) {
        self.text.release_layouts();
        self.ui.release_transient(&self.device);
        self.blurs.iter_mut().for_each(|b| b.clear());
        if self.staged > 0 {
            self.queue.submit(std::iter::empty());
            self.staged = 0;
        }
    }

    /// Fill icon layer `layer` (see `ui::UiPipeline::set_icon`).
    pub fn set_icon(&mut self, layer: u32, mips: &[Vec<u8>]) {
        self.ui.set_icon(&self.device, &self.queue, layer, mips);
        self.staged(mips.iter().map(Vec::len).sum());
    }

    /// The Start button picture, premultiplied RGBA8.
    /// A widget picture layer (album art, image frame), mips from `PICTURE_SIZE` down.
    pub fn set_picture(&mut self, layer: u32, mips: &[Vec<u8>]) {
        self.ui.set_picture(&self.device, &self.queue, layer, mips);
        self.staged(mips.iter().map(Vec::len).sum());
    }

    pub fn set_media(&mut self, w: u32, h: u32, pixels: &[u8]) {
        self.ui.set_media(&self.device, &self.queue, w, h, pixels);
        self.staged(pixels.len());
    }

    /// (Re)build the pyramid for `levels` and the bind groups that read it. Same sizes as the WebGL version.
    fn ensure_chain(&mut self, b: usize, levels: u32) {
        if self.blurs[b].levels == levels && !self.blurs[b].chain.is_empty() {
            return;
        }
        let source = self.source.as_ref().expect("source texture");
        let (sw, sh) = (source.w, source.h);
        let size = |level: u32| ((sw as f32 / 2f32.powi(level as i32)).round().max(1.0) as u32, (sh as f32 / 2f32.powi(level as i32)).round().max(1.0) as u32);
        let usage = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING;
        let blur = &mut self.blurs[b];
        blur.chain = blur_chain(levels, |level| {
            let (w, h) = size(level);
            target(&self.device, w, h, wgpu::TextureFormat::Rgba8Unorm, usage, "glass chain")
        });
        let inputs: Vec<&wgpu::TextureView> = std::iter::once(&source.view).chain(blur.chain.iter().map(|t| &t.view)).take(blur.chain.len()).collect();
        blur.groups = inputs
            .into_iter()
            .map(|view| {
                self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("blur pass"),
                    layout: &self.blur_layout,
                    entries: &[
                        wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(view) },
                        wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                        wgpu::BindGroupEntry {
                            binding: 2,
                            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: &blur.uniforms, offset: 0, size: wgpu::BufferSize::new(std::mem::size_of::<BlurU>() as u64) }),
                        },
                    ],
                })
            })
            .collect();
        let blurred = &blur.chain[blur.chain.len() - 1].view;
        let sharp = &blur.chain[0].view;
        blur.comp_group = Some(self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("composite"),
            layout: &self.comp_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(blurred) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(sharp) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: &self.comp_uniforms, offset: 0, size: wgpu::BufferSize::new(std::mem::size_of::<CompU>() as u64) }),
                },
            ],
        }));
        blur.levels = levels;
        blur.key = None;
    }

    /// Record blur chain `b` when the frame or the optics changed since the last one.
    fn encode_blur(&mut self, b: usize, encoder: &mut wgpu::CommandEncoder, frost: &Frost) {
        let levels = frost.levels.clamp(2, 6);
        let key = (self.frame_seq, levels, frost.offset.to_bits(), frost.gauss.to_bits());
        self.ensure_chain(b, levels);
        if self.blurs[b].key == Some(key) {
            return;
        }
        self.blurs[b].key = Some(key);
        let blur = &self.blurs[b];
        let source = self.source.as_ref().expect("source texture");
        let passes = blur.chain.len();
        let mut slots = [0u8; (SLOT * MAX_PASSES) as usize];
        for k in 0..passes {
            let (in_w, in_h) = if k == 0 { (source.w, source.h) } else { (blur.chain[k - 1].w, blur.chain[k - 1].h) };
            let gauss = k + 2 >= passes;
            let horizontal = k + 2 == passes;
            let u = BlurU {
                halfpixel: [0.5 / in_w as f32, 0.5 / in_h as f32],
                offset: frost.offset,
                sigma: frost.gauss.max(0.5),
                dir: if !gauss {
                    [0.0, 0.0]
                } else if horizontal {
                    [1.5 / in_w as f32, 0.0]
                } else {
                    [0.0, 1.5 / in_h as f32]
                },
                _pad: [0.0; 2],
            };
            let at = k * SLOT as usize;
            slots[at..at + std::mem::size_of::<BlurU>()].copy_from_slice(bytemuck::bytes_of(&u));
        }
        self.queue.write_buffer(&blur.uniforms, 0, &slots[..passes * SLOT as usize]);
        let levels = levels as usize;
        for k in 0..passes {
            let pipeline = if k < levels {
                &self.down
            } else if k < 2 * levels - 1 {
                &self.up
            } else {
                &self.gauss
            };
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("blur"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &blur.chain[k].view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                })],
                ..Default::default()
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &blur.groups[k], &[(k as u64 * SLOT) as u32]);
            pass.draw(0..3, 0..1);
        }
    }

    /// Where `glass` is drawn in the target and its uniforms.
    fn uniforms(&self, glass: &GlassDraw) -> ([f32; 4], CompU) {
        let (look, hover) = (&glass.look, &glass.hover);
        let source = self.source.as_ref().expect("source texture");
        // The composite covers the capsule's viewport only; the rest of the (large) window stays cleared.
        let (tw, th) = (self.config.width as f32, self.config.height as f32);
        let [vx0, vy0, vw0, vh0] = glass.viewport;
        let [vx, vy] = [vx0.clamp(0.0, tw - 1.0), vy0.clamp(0.0, th - 1.0)];
        // Clipped to the window (a full-width bar's pad, a drop near the edge): the pill keeps its centre.
        let (w, h) = ((vx0 + vw0).min(tw) - vx, (vy0 + vh0).min(th) - vy);
        let (w, h) = (w.max(1.0), h.max(1.0));
        let (sw, sh) = (source.w as f32, source.h as f32);
        let [ix, iy, iw, ih] = glass.inner;
        let dpr = look.dpr;
        let f = &look.frost;
        let a = look.ambient;
        let u = CompU {
            size: [w, h],
            pad: [look.pad * dpr, look.pad * dpr],
            // Top-down texture: the pill's bottom row is at (iy + ih); the negative y scale walks up from it.
            inner: [ix / sw, (iy + ih) / sh, iw / sw, -ih / sh],
            tint: [f.tint_rgb[0], f.tint_rgb[1], f.tint_rgb[2], f.tint],
            body: [look.body[0], look.body[1], look.body[2], f.pure],
            amb: [[a[0][0], a[0][1], a[0][2], if self.hdr_sdr_white.is_some() { 1.0 } else { 0.0 }], [a[1][0], a[1][1], a[1][2], 0.0], [a[2][0], a[2][1], a[2][2], 0.0]],
            p0: [look.radius * dpr, dpr, f.refraction * dpr, f.clarity],
            p1: [f.rim, f.vibrancy, look.lum.max(0.0), hover.active * look.bulge],
            p2: [(hover.x + look.pad) * dpr, hover.y, hover.vel, hover.radius * dpr],
            p3: [look.edge_dir, look.ambient_mix, look.tint_fill, hover.wave],
            geo: [
                vw0 / 2.0 - look.pad * dpr,
                vh0 / 2.0 - (look.pad + look.reach) * dpr,
                (vx0 + vw0 / 2.0) - (vx + w / 2.0),
                (vy + h / 2.0) - (vy0 + vh0 / 2.0),
            ],
            // y down (CSS) -> y up (GL).
            blob: [look.blob[0] * dpr, -look.blob[1] * dpr, look.blob[2] * dpr, look.blob[3] * dpr],
            fx: [look.opacity.clamp(0.0, 1.0), if look.hollow { 1.0 } else { 0.0 }, look.blob_ext * dpr, hover.phase],
        };
        ([vx, vy, w, h], u)
    }

    /// Draw the glass, then the glass of the open `cards` (menus, flyouts: all with the first one's frost), then `quads`
    /// and `texts` over it, and present. `over`: the first quad and the first text of the
    /// top layer (a menu): texts are drawn after the quads of their layer, so one layer's card never covers its own
    /// texts, and everything under the top one is covered by it. False when there is nothing to draw yet
    /// (no backdrop) or the surface is unavailable this time (minimised, occluded, lost: reconfigured for the
    /// next call).
    pub fn render(&mut self, glass: &GlassDraw, cards: &[GlassDraw], quads: &[Quad], texts: &[TextDraw], over: (usize, usize)) -> bool {
        if self.source.is_none() {
            return false;
        }
        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(f) | wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.surface.configure(&self.device, &self.config);
                return false;
            }
            _ => return false,
        };
        let view = frame.texture.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("glass") });
        self.encode_blur(0, &mut encoder, &glass.look.frost);
        let cards = &cards[..cards.len().min(MAX_GLASS - 1)];
        match cards.first() {
            Some(c) => self.encode_blur(1, &mut encoder, &c.look.frost),
            None if self.blurs[1].levels != 0 => self.blurs[1].clear(),
            None => {}
        }
        let (tw, th) = (self.config.width as f32, self.config.height as f32);
        let mut slots = [0u8; SLOT as usize * MAX_GLASS];
        let views: Vec<[f32; 4]> = std::iter::once(glass)
            .chain(cards)
            .enumerate()
            .map(|(i, g)| {
                let (view, u) = self.uniforms(g);
                let at = i * SLOT as usize;
                slots[at..at + std::mem::size_of::<CompU>()].copy_from_slice(bytemuck::bytes_of(&u));
                view
            })
            .collect();
        self.queue.write_buffer(&self.comp_uniforms, 0, &slots);
        self.ui.prepare(&self.device, &self.queue, [tw, th], quads);
        self.text.prepare(&self.device, &self.queue, [self.config.width, self.config.height], texts, over.1);
        if self.hdr_present.is_some() {
            self.ensure_hdr_scene();
        }
        let scene_view = self.hdr_scene.as_ref().map_or(&view, |s| &s.view);
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("composite"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: scene_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&self.comp);
            for (i, [x, y, w, h]) in views.into_iter().enumerate() {
                pass.set_viewport(x, y, w, h, 0.0, 1.0);
                pass.set_bind_group(0, self.blurs[i.min(1)].comp_group.as_ref(), &[(i as u64 * SLOT) as u32]);
                pass.draw(0..3, 0..1);
            }
            pass.set_viewport(0.0, 0.0, tw, th, 0.0, 1.0);
            let (split, end) = (over.0 as u32, quads.len() as u32);
            for (layer, range) in [0..split, split..end].into_iter().enumerate() {
                self.ui.draw(&mut pass, range);
                self.text.draw(&mut pass, layer);
            }
        }
        if let (Some(present), Some(group)) = (self.hdr_present.as_ref(), self.hdr_group.as_ref()) {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("scrgb present"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })],
                ..Default::default()
            });
            pass.set_pipeline(present);
            pass.set_bind_group(0, Some(group), &[0]);
            pass.draw(0..3, 0..1);
        }
        self.queue.submit([encoder.finish()]);
        self.staged = 0;
        self.queue.present(frame);
        let _ = self.device.poll(wgpu::PollType::Poll);
        self.text.trim();
        true
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn blur_reuses_targets_without_changing_pass_sizes_or_overwriting_the_sharp_sample() {
        for levels in 2..=6 {
            let mut allocations = 0;
            let passes = super::blur_chain(levels, |level| {
                allocations += 1;
                (allocations, level)
            });
            let original_levels = (1..=levels).chain((1..levels).rev()).chain([1, 1]);
            assert!(passes.iter().map(|&(_, level)| level).eq(original_levels));
            assert_eq!(allocations, levels + 2);
            assert!(passes.windows(2).all(|pair| pair[0].0 != pair[1].0));
            assert!(passes[1..].iter().all(|pass| pass.0 != passes[0].0));
        }
    }

    #[test]
    fn the_glass_shader_validates() {
        let module = naga::front::wgsl::parse_str(include_str!("glass.wgsl")).unwrap_or_else(|e| panic!("{}", e.emit_to_string(include_str!("glass.wgsl"))));
        naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::empty()).validate(&module).expect("valid WGSL");
        for entry in ["vs_main", "fs_down", "fs_up", "fs_gauss", "fs_composite"] {
            assert!(module.entry_points.iter().any(|e| e.name == entry), "{entry}");
        }
    }

    #[test]
    fn every_tanh_is_clamped() {
        // D3D's tanh overflows to NaN for large arguments (the dark band above the dock at start-up).
        let src = include_str!("glass.wgsl");
        assert!(src.matches("tanh(").count() > 0 && src.matches("tanh(").count() == src.matches("tanh(clamp(").count());
    }

    #[test]
    fn uniform_blocks_match_the_wgsl_layouts() {
        let module = naga::front::wgsl::parse_str(include_str!("glass.wgsl")).expect("parse");
        let span = |name: &str| module.types.iter().find(|(_, t)| t.name.as_deref() == Some(name)).map(|(_, t)| match t.inner {
            naga::TypeInner::Struct { span, .. } => span as usize,
            _ => 0,
        });
        assert_eq!(span("BlurU"), Some(std::mem::size_of::<super::BlurU>()));
        assert_eq!(span("CompU"), Some(std::mem::size_of::<super::CompU>()));
    }
}
