//! The genie funnel on the GPU: lucent-core runs the genie (snapshot on the press, timing on `DwmFlush`, minimize /
//! restore hand-off) and asks this renderer for each funnel; the window snapshot is uploaded once with its mip chain,
//! then every frame is 64 grid rows (`genie_funnel::grid_rows`, the same `Shape` as the CPU funnel) drawn by
//! `lucent_render::genie` into a DirectComposition overlay. Any failure falls back to the CPU layered window.

use std::cell::Cell;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lucent_core::win32::genie::{self, Rf, opacity};
use lucent_core::win32::genie_funnel::{self, Draw, Snap};
use lucent_render::Gpu;
use lucent_render::genie::{GRID, GeniePipeline, GenieSurface, Row};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, SW_SHOWNOACTIVATE, ShowWindow, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::w;

/// Plug the GPU funnel into lucent-core's genie, on `gpu` (the primary dock's device).
pub fn install(gpu: &Gpu) {
    let i = gpu.adapter.get_info();
    lucent_core::perf::log(&format!("genie renderer installed on {} ({:?}, {:?})", i.name, i.device_type, i.backend));
    let pipeline = Arc::new(GeniePipeline::new(gpu));
    genie_funnel::set_renderer(Box::new(move |win, icon, snap| {
        let started = Instant::now();
        let funnel = GpuFunnel::new(&pipeline, win, icon, snap);
        lucent_core::perf::log(&format!("genie overlay {} in {:.1} ms", if funnel.is_some() { "ready" } else { "unavailable" }, started.elapsed().as_secs_f32() * 1e3));
        funnel.map(|f| Box::new(f) as Box<dyn Draw>)
    }));
}

struct GpuFunnel {
    surface: Option<GenieSurface>,
    hwnd: HWND,
    origin: (f32, f32),
    win: Rf,
    icon: Rf,
    shown: Cell<bool>,
    /// Last progress drawn (or asked for before the window was shown).
    p: Cell<f32>,
}

impl GpuFunnel {
    fn new(pipeline: &GeniePipeline, win: Rf, icon: Rf, snap: &Arc<Snap>) -> Option<GpuFunnel> {
        if !genie::register_class() {
            return None;
        }
        let (l, t) = (win.l.min(icon.l).floor() as i32, win.t.min(icon.t).floor() as i32);
        let (r, b) = (win.r.max(icon.r).ceil() as i32, win.b.max(icon.b).ceil() as i32);
        let (w, h) = (r - l, b - t);
        if w <= 0 || h <= 0 {
            return None;
        }
        let hwnd = unsafe {
            let instance = GetModuleHandleW(None).ok()?;
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_NOREDIRECTIONBITMAP,
                w!("LucentGenie"),
                w!(""),
                WS_POPUP,
                l,
                t,
                w,
                h,
                None,
                None,
                Some(instance.into()),
                None,
            )
            .ok()?
        };
        let levels: Vec<(u32, u32, &[u8])> = snap.levels().collect();
        match pipeline.surface(hwnd.0 as isize, w as u32, h as u32, &levels) {
            Ok(surface) => Some(GpuFunnel { surface: Some(surface), hwnd, origin: (l as f32, t as f32), win, icon, shown: Cell::new(false), p: Cell::new(0.0) }),
            Err(e) => {
                lucent_core::perf::log(&format!("genie surface failed: {e}"));
                eprintln!("lucent-obsidian: {e}, CPU genie");
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                None
            }
        }
    }

    /// Rows of frame `p` in overlay px; an empty funnel (thinner than half a pixel) is all-zero rows.
    fn rows(&self, p: f32) -> [Row; GRID] {
        let mut out = [Row::default(); GRID];
        if let Some(rows) = genie_funnel::grid_rows(self.win, self.icon, p, GRID) {
            for (o, [y, l, r, v]) in out.iter_mut().zip(rows) {
                *o = Row { y: y - self.origin.1, l: l - self.origin.0, r: r - self.origin.0, v };
            }
        }
        out
    }

    fn draw(&self, p: f32, fade: f32, wait: bool) -> bool {
        let Some(surface) = &self.surface else { return false };
        surface.draw(&self.rows(p), opacity(p) as f32 / 255.0 * fade, wait)
    }
}

impl Draw for GpuFunnel {
    fn frame(&self, p: f32) {
        self.p.set(p);
        if self.shown.get() {
            self.draw(p, 1.0, false);
        }
    }

    /// Shown, its first frame finished on the GPU and composed by DWM before this returns: whatever the genie hides
    /// next (the real window) is never gone before its copy is on screen.
    fn show(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
        }
        self.shown.set(true);
        // A swapchain shown this instant may still report itself occluded for one composition.
        for _ in 0..3 {
            if self.draw(self.p.get(), 1.0, true) {
                break;
            }
            unsafe {
                let _ = DwmFlush();
            }
        }
        unsafe {
            let _ = DwmFlush();
        }
    }

    fn hold_and_fade(&self, hold: Duration, fade: Duration) {
        let start = Instant::now();
        let p = self.p.get();
        while start.elapsed() < hold + fade {
            let k = (start.elapsed().saturating_sub(hold).as_secs_f32() / fade.as_secs_f32()).min(1.0);
            self.draw(p, 1.0 - k * k * (3.0 - 2.0 * k), false);
            if unsafe { DwmFlush() }.is_err() {
                std::thread::sleep(Duration::from_millis(16));
            }
        }
    }
}

impl Drop for GpuFunnel {
    fn drop(&mut self) {
        // The surface goes before its window.
        self.surface = None;
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}
