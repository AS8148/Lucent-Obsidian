//! Smooth genie funnel. DWM thumbnails can only be placed as rectangles, so a curved genie drawn with
//! them is a staircase of strips. Here the window is snapshotted once (`PrintWindow` full content, else
//! the screen; started on the mouse press, see `genie::prepare`) and every pixel row of the funnel is
//! drawn from it into one per-pixel-alpha layered window: the sides are true curves.
//! Sampling is trilinear-like: a mip chain built with the snapshot, the level picked per row from how
//! much the row is squeezed, bilinear inside it (no shimmer when the neck squeezes text 20x), and every
//! edge (curved sides, top, bottom) gets fractional coverage. Geometry (`funnel_row`) is pure + tested
//! and matches `genie::strips`. No IPC: the pixels never leave this process.

use std::sync::Arc;
use std::time::{Duration, Instant};

use once_cell::sync::Lazy;
use parking_lot::Mutex;
use windows::Win32::Foundation::{HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, BitBlt, CAPTUREBLT, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, HBITMAP, HDC, HGDIOBJ, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, GetWindowRect, SW_SHOWNOACTIVATE, ShowWindow, ULW_ALPHA, UPDATELAYEREDWINDOWINFO,
    UpdateLayeredWindowIndirect, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::w;

use super::genie::{Rf, Shape, Style, layout, opacity};

/// `PW_RENDERFULLCONTENT`: also captures DirectX / Chromium / UWP content (Windows 8.1+).
const PW_RENDERFULLCONTENT: u32 = 2;
/// Snapshots kept for a later restore (8 MB each at 1080p).
const CACHE: usize = 4;

/// One mip level: BGRA, opaque, top-down.
struct Level {
    w: usize,
    h: usize,
    px: Vec<u32>,
}

/// The window's picture and its mip chain (each level half the previous one, down to 8 px).
pub struct Snap {
    levels: Vec<Level>,
}

impl Snap {
    fn new(w: usize, h: usize, px: Vec<u32>) -> Self {
        let mut levels = vec![Level { w, h, px }];
        while let Some(next) = levels.last().filter(|l| l.w >= 16 && l.h >= 16).map(half) {
            levels.push(next);
        }
        Snap { levels }
    }

    /// Same size (within 10 %) as the window frame `win`: a picture of a resized window is not reused.
    pub fn fits(&self, win: Rf) -> bool {
        let close = |a: usize, b: f32| (a as f32 - b).abs() <= 0.1 * b.max(1.0);
        close(self.levels[0].w, win.r - win.l) && close(self.levels[0].h, win.b - win.t)
    }

    /// A stand-in window for the Settings preview: dark card, title bar, accent, lines of « text »
    /// (fine detail, so aliasing in the neck would show).
    pub fn sample(w: usize, h: usize, accent: u32) -> Arc<Self> {
        let bar = (h / 14).max(18);
        let mut px = vec![0xFF1C_1C21u32; w * h];
        for y in 0..h {
            let row = &mut px[y * w..(y + 1) * w];
            if y < bar {
                row.fill(0xFF2A_2A31);
                continue;
            }
            let line = (y - bar) % 22;
            let n = (y - bar) / 22;
            if (6..12).contains(&line) {
                let len = w * (40 + (n * 37) % 50) / 100;
                let color = if n % 5 == 0 { accent | 0xFF00_0000 } else { 0xFF8A_8A93 };
                row[w / 16..(w / 16 + len).min(w - w / 16)].fill(color);
            }
        }
        Arc::new(Snap::new(w, h, px))
    }
}

/// 2x2 box average, 8 bits per channel (two channels per u32 lane, no overflow: 4 x 255 < 2^16).
fn half(l: &Level) -> Level {
    let (w, h) = (l.w / 2, l.h / 2);
    let mut px = Vec::with_capacity(w * h);
    for y in 0..h {
        let (a, b) = (&l.px[2 * y * l.w..][..l.w], &l.px[(2 * y + 1) * l.w..][..l.w]);
        for x in 0..w {
            let q = [a[2 * x], a[2 * x + 1], b[2 * x], b[2 * x + 1]];
            let lo: u32 = q.iter().map(|p| p & 0x00FF_00FF).sum();
            let hi: u32 = q.iter().map(|p| (p >> 8) & 0x00FF_00FF).sum();
            px.push(((lo >> 2) & 0x00FF_00FF) | (((hi >> 2) & 0x00FF_00FF) << 8));
        }
    }
    Level { w, h, px }
}

/// `a + (b - a) * f / 256` on all four channels at once.
#[inline]
fn mix(a: u32, b: u32, f: u32) -> u32 {
    let g = 256 - f;
    let lo = ((a & 0x00FF_00FF) * g + (b & 0x00FF_00FF) * f) >> 8;
    let hi = ((a >> 8) & 0x00FF_00FF) * g + ((b >> 8) & 0x00FF_00FF) * f;
    (lo & 0x00FF_00FF) | (hi & 0xFF00_FF00)
}

static SNAPS: Lazy<Mutex<Vec<(isize, Arc<Snap>)>>> = Lazy::new(|| Mutex::new(Vec::new()));

pub fn remember(hwnd: HWND, snap: Arc<Snap>) {
    let mut cache = SNAPS.lock();
    cache.retain(|(h, _)| *h != hwnd.0 as isize);
    cache.push((hwnd.0 as isize, snap));
    if cache.len() > CACHE {
        cache.remove(0);
    }
}

/// The picture taken when `hwnd` was minimized, if its size is still close to `win` (else the window
/// was resized meanwhile and the picture would be wrong).
pub fn recall(hwnd: HWND, win: Rf) -> Option<Arc<Snap>> {
    let cache = SNAPS.lock();
    let (_, snap) = cache.iter().find(|(h, _)| *h == hwnd.0 as isize)?;
    snap.fits(win).then(|| snap.clone())
}

/// Screen rows the funnel covers at this frame: (top, bottom), `None` when thinner than half a pixel.
fn span(shape: &Shape) -> Option<(f32, f32)> {
    if shape.near - shape.far < 0.5 {
        return None;
    }
    Some(if shape.flipped { (-shape.near, -shape.far) } else { (shape.far, shape.near) })
}

/// Destination row at screen `y` of `shape`: (source fraction from the top, left, right).
/// `None` when the funnel does not cover that row.
fn row_of(shape: &Shape, y: f32) -> Option<(f32, f32, f32)> {
    let (near, far) = (shape.near, shape.far);
    let y = if shape.flipped { -y } else { y };
    if near - far < 0.5 {
        return None;
    }
    let a = (y - far) / (near - far);
    if !(0.0..=1.0).contains(&a) {
        return None;
    }
    let pinch = shape.pinch(a);
    let (w, i) = (shape.w, shape.i);
    let l = w.l + (i.l - w.l) * pinch;
    let r = w.r + (i.r - w.r) * pinch;
    Some((if shape.flipped { 1.0 - a } else { a }, l, r))
}

#[cfg(test)]
/// Destination row at screen `y` for progress `p`: (source fraction from the top, left, right).
pub fn funnel_row(win: Rf, icon: Rf, p: f32, y: f32) -> Option<(f32, f32, f32)> {
    row_of(&Shape::at(win, icon, p), y)
}

struct Dib {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u32,
}

impl Dib {
    fn new(w: i32, h: i32) -> Option<Self> {
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return None;
            }
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h, // top-down
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let Ok(bmp) = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(dc);
                return None;
            };
            if bits.is_null() {
                let _ = DeleteObject(bmp.into());
                let _ = DeleteDC(dc);
                return None;
            }
            let old = SelectObject(dc, bmp.into());
            Some(Dib { dc, bmp, old, bits: bits as *mut u32 })
        }
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bmp.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

/// Snapshot the visible frame `vis` of a shown window: `PrintWindow` first (content under other
/// windows too), the screen as it is when that fails or comes back blank.
pub fn capture(hwnd: HWND, vis: Rf) -> Option<Arc<Snap>> {
    capture_with(hwnd, vis, true)
}

/// `capture` without the screen fallback: None until the window itself has painted (a window shown unseen,
/// whose place on screen shows what is behind it).
pub fn capture_printed(hwnd: HWND, vis: Rf) -> Option<Arc<Snap>> {
    capture_with(hwnd, vis, false)
}

fn capture_with(hwnd: HWND, vis: Rf, screen_ok: bool) -> Option<Arc<Snap>> {
    let mut wr = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut wr).ok()? };
    let (ww, wh) = (wr.right - wr.left, wr.bottom - wr.top);
    let (ox, oy) = ((vis.l.round() as i32 - wr.left).max(0), (vis.t.round() as i32 - wr.top).max(0));
    let (sw, sh) = ((vis.r - vis.l).round() as i32, (vis.b - vis.t).round() as i32);
    if ww <= 0 || wh <= 0 || sw <= 0 || sh <= 0 || ox + sw > ww || oy + sh > wh {
        return None;
    }
    let dib = Dib::new(ww, wh)?;
    let full = unsafe { std::slice::from_raw_parts(dib.bits, (ww * wh) as usize) };
    let printed = unsafe { PrintWindow(hwnd, dib.dc, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)).as_bool() };
    let blank = |buf: &[u32]| buf.iter().step_by(97).all(|p| p & 0x00FF_FFFF == 0);
    if !printed || blank(full) {
        if !screen_ok {
            return None;
        }
        unsafe {
            let screen = GetDC(None);
            let ok = BitBlt(dib.dc, 0, 0, ww, wh, Some(screen), wr.left, wr.top, SRCCOPY | CAPTUREBLT).is_ok();
            ReleaseDC(None, screen);
            if !ok {
                return None;
            }
        }
    }
    let mut px = Vec::with_capacity((sw * sh) as usize);
    for row in 0..sh {
        let start = ((oy + row) * ww + ox) as usize;
        px.extend(full[start..start + sw as usize].iter().map(|p| p | 0xFF00_0000));
    }
    Some(Arc::new(Snap::new(sw as usize, sh as usize, px)))
}

/// A genie funnel on screen: the CPU layered window below, or a GPU one an app plugs in (`set_renderer`).
pub trait Draw {
    fn frame(&self, p: f32);
    fn show(&self);
    fn hold_and_fade(&self, hold: Duration, fade: Duration);
}

/// Builds a GPU funnel over `win` ∪ `icon` on the genie thread; `None` falls back to the CPU one.
pub type Renderer = Box<dyn Fn(Rf, Rf, &Arc<Snap>) -> Option<Box<dyn Draw>> + Send + Sync>;
// Replaceable: Settings › « GPU » rebuilds the docks on another adapter, and the next genie must follow it.
static RENDERER: Lazy<Mutex<Option<Renderer>>> = Lazy::new(|| Mutex::new(None));

/// Plugs a GPU renderer in; a later call (new device) replaces it.
pub fn set_renderer(r: Renderer) {
    *RENDERER.lock() = Some(r);
}

/// The funnel for a genie: the plugged GPU renderer if it can take it, else the CPU layered window.
pub fn open(win: Rf, icon: Rf, snap: Arc<Snap>) -> Option<Box<dyn Draw>> {
    let started = Instant::now();
    let gpu = RENDERER.lock().as_ref().and_then(|r| r(win, icon, &snap));
    if let Some(gpu) = gpu {
        crate::perf::log(&format!("genie funnel GPU ready in {:.1} ms ({}x{})", started.elapsed().as_secs_f32() * 1e3, (win.r - win.l) as i32, (win.b - win.t) as i32));
        return Some(gpu);
    }
    let cpu = Funnel::new(win, icon, snap).map(|f| Box::new(f) as Box<dyn Draw>);
    crate::perf::log(&format!("genie funnel CPU fallback after {:.1} ms: {}", started.elapsed().as_secs_f32() * 1e3, if cpu.is_some() { "layered window" } else { "no funnel at all" }));
    cpu
}

impl Snap {
    /// Mip levels, level 0 first: (width, height, BGRA bytes top-down; each level floor-halves the previous).
    pub fn levels(&self) -> impl Iterator<Item = (u32, u32, &[u8])> {
        // SAFETY: u32 -> 4 bytes, same allocation, alignment 1 is always satisfied.
        self.levels.iter().map(|l| (l.w as u32, l.h as u32, unsafe { std::slice::from_raw_parts(l.px.as_ptr().cast::<u8>(), l.px.len() * 4) }))
    }
}

/// GPU grid rows at progress `p`: `n` rows from the top of the funnel to its bottom on screen, crowded into the
/// waist like the DWM strips (`strip_bounds`), each `[screen y, left, right, source v from the top]` (screen px).
/// `None` when the funnel is thinner than half a pixel.
pub fn grid_rows(win: Rf, icon: Rf, p: f32, n: usize) -> Option<Vec<[f32; 4]>> {
    let shape = Shape::at(win, icon, p);
    span(&shape)?;
    let lerp = |a: f32, b: f32, t: f32| a + (b - a) * t;
    let mut rows: Vec<[f32; 4]> = super::genie::strip_bounds(n.max(2) - 1, |a| shape.pinch(a))
        .into_iter()
        .map(|a| {
            let y = lerp(shape.far, shape.near, a);
            let k = shape.pinch(a);
            let (l, r) = (lerp(shape.w.l, shape.i.l, k), lerp(shape.w.r, shape.i.r, k));
            if shape.flipped { [-y, l, r, 1.0 - a] } else { [y, l, r, a] }
        })
        .collect();
    if shape.flipped {
        rows.reverse();
    }
    Some(rows)
}

/// One layered window covering the window and the icon, redrawn per frame from the snapshot.
pub struct Funnel {
    hwnd: HWND,
    dib: Dib,
    origin: (i32, i32),
    size: (i32, i32),
    win: Rf,
    icon: Rf,
    snap: Arc<Snap>,
    /// Rows [top, bottom) drawn last frame: only those (plus the new ones) are cleared.
    drawn: std::cell::Cell<(i32, i32)>,
    /// Genie draws the funnel; a single-piece style (Settings preview only) draws its `layout` rectangle.
    style: Style,
}

impl Draw for Funnel {
    fn frame(&self, p: f32) {
        Funnel::frame(self, p)
    }
    fn show(&self) {
        Funnel::show(self)
    }
    fn hold_and_fade(&self, hold: Duration, fade: Duration) {
        Funnel::hold_and_fade(self, hold, fade)
    }
}

impl Funnel {
    pub fn new(win: Rf, icon: Rf, snap: Arc<Snap>) -> Option<Self> {
        if !super::genie::register_class() {
            return None;
        }
        let (l, t) = (win.l.min(icon.l).floor() as i32, win.t.min(icon.t).floor() as i32);
        let (r, b) = (win.r.max(icon.r).ceil() as i32, win.b.max(icon.b).ceil() as i32);
        let (w, h) = (r - l, b - t);
        if w <= 0 || h <= 0 {
            return None;
        }
        let dib = Dib::new(w, h)?;
        let hwnd = unsafe {
            let instance = GetModuleHandleW(None).ok()?;
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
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
        Some(Funnel { hwnd, dib, origin: (l, t), size: (w, h), win, icon, snap, drawn: std::cell::Cell::new((0, h)), style: Style::Genie })
    }

    /// Shows the window and waits for the composition that puts it on screen, so whatever the caller
    /// hides next (the real window) is never gone before its copy is up.
    pub fn show(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            let _ = windows::Win32::Graphics::Dwm::DwmFlush();
        }
    }

    pub fn frame(&self, p: f32) {
        let (w, h) = self.size;
        let (ox, oy) = (self.origin.0 as f32, self.origin.1 as f32);
        let buf = unsafe { std::slice::from_raw_parts_mut(self.dib.bits, (w * h) as usize) };
        let (prev_t, prev_b) = self.drawn.get();
        let shape = Shape::at(self.win, self.icon, p);
        let snap: &Snap = &self.snap;
        let base = &snap.levels[0];
        // Single-piece styles: one rectangle, every row maps linearly onto the whole source.
        let flat = matches!(self.style, Style::Pop | Style::Glide | Style::Windows).then(|| layout(self.style, self.win, self.icon, p, 1));
        let rect = flat.as_ref().map(|(s, a)| (s[0].dst, *a));
        let span = match rect {
            Some((d, _)) => (d.b - d.t >= 0.5).then_some((d.t, d.b)),
            None => span(&shape),
        };
        let row_at = |y: f32| match rect {
            Some((d, _)) => Some(((y - d.t) / (d.b - d.t), d.l, d.r)),
            None => row_of(&shape, y),
        };
        // Rows to draw this frame; every row in [lo, hi) is either cleared (drawn last frame) or drawn.
        let (draw_t, draw_b) = span.map_or((0, 0), |(t, b)| (((t - oy).floor() as i32).max(0), ((b - oy).ceil() as i32).min(h)));
        let (lo, hi) = (prev_t.max(0).min(draw_t), prev_b.min(h).max(draw_b));
        // One screen row: cleared if it was drawn last frame, then drawn if the funnel covers it.
        let do_row = |row: i32, line: &mut [u32]| -> bool {
            if row >= prev_t && row < prev_b {
                line.fill(0);
            }
            let Some((span_t, span_b)) = span else { return false };
            if row < draw_t || row >= draw_b {
                return false;
            }
            let y = oy + row as f32;
            // Top / bottom edges: the part of this pixel row inside the funnel.
            let cover_y = ((y + 1.0).min(span_b) - y.max(span_t)).clamp(0.0, 1.0);
            if cover_y <= 0.0 {
                return false;
            }
            let Some((v, l, r)) = row_at((y + 0.5).clamp(span_t + 1e-3, span_b - 1e-3)) else { return false };
            let (l, r) = (l - ox, r - ox);
            if r - l < 0.25 {
                return false;
            }
            // Source px per screen px, across and down (the whole window is squeezed into the span).
            let squeeze = (base.w as f32 / (r - l)).max(base.h as f32 / (span_b - span_t));
            draw_row(snap, line, v, l, r, squeeze, cover_y);
            true
        };
        // Rows are independent: split them over the cores (a 1440p frame is ~3.7 M bilinear pixels).
        let (top, bottom) = if hi > lo {
            let rows = (hi - lo) as usize;
            let threads = workers().min(rows * w as usize / 150_000).max(1);
            let per = rows.div_ceil(threads);
            let band = &mut buf[(lo * w) as usize..(hi * w) as usize];
            let run = |first: i32, chunk: &mut [u32]| {
                let (mut t, mut b) = (h, 0);
                for (k, line) in chunk.chunks_exact_mut(w as usize).enumerate() {
                    let row = first + k as i32;
                    if do_row(row, line) {
                        t = t.min(row);
                        b = b.max(row + 1);
                    }
                }
                (t, b)
            };
            if threads == 1 {
                run(lo, band)
            } else {
                std::thread::scope(|s| {
                    let jobs: Vec<_> = band
                        .chunks_mut(per * w as usize)
                        .enumerate()
                        .map(|(i, chunk)| {
                            let run = &run;
                            s.spawn(move || run(lo + (i * per) as i32, chunk))
                        })
                        .collect();
                    jobs.into_iter().filter_map(|j| j.join().ok()).fold((h, 0), |(t, b), (ct, cb)| (t.min(ct), b.max(cb)))
                })
            }
        } else {
            (h, 0)
        };
        self.drawn.set((top, bottom.max(top)));
        let dirty = RECT { left: 0, top: prev_t.min(top).max(0), right: w, bottom: prev_b.max(bottom).min(h) };
        self.present(rect.map_or_else(|| opacity(p), |(_, a)| a), (dirty.bottom > dirty.top).then_some(dirty));
    }

    /// Pushes the bitmap (only `dirty` rows re-read) with a constant `alpha` over its per-pixel alpha.
    fn present(&self, alpha: u8, dirty: Option<RECT>) {
        let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: alpha, AlphaFormat: AC_SRC_ALPHA as u8 };
        let pos = POINT { x: self.origin.0, y: self.origin.1 };
        let size = SIZE { cx: self.size.0, cy: self.size.1 };
        let src = POINT::default();
        let info = UPDATELAYEREDWINDOWINFO {
            cbSize: size_of::<UPDATELAYEREDWINDOWINFO>() as u32,
            hdcDst: HDC::default(),
            pptDst: &pos,
            psize: &size,
            hdcSrc: self.dib.dc,
            pptSrc: &src,
            pblend: &blend,
            dwFlags: ULW_ALPHA,
            prcDirty: dirty.as_ref().map_or(std::ptr::null(), |d| d as *const RECT),
            ..Default::default()
        };
        unsafe {
            let _ = UpdateLayeredWindowIndirect(self.hwnd, &info);
        }
    }

    /// After a restore: the landed picture stays over the window for `hold` (apps present nothing for a
    /// few frames after SW_RESTORE), then fades out over `fade`, one DWM frame at a time.
    pub fn hold_and_fade(&self, hold: Duration, fade: Duration) {
        let start = Instant::now();
        // Only the alpha changes: one pixel is "dirty", nothing is re-uploaded.
        let one = Some(RECT { left: 0, top: 0, right: 1, bottom: 1 });
        while start.elapsed() < hold + fade {
            let k = (start.elapsed().saturating_sub(hold).as_secs_f32() / fade.as_secs_f32()).min(1.0);
            self.present((255.0 * (1.0 - k * k * (3.0 - 2.0 * k))).round() as u8, one);
            if unsafe { windows::Win32::Graphics::Dwm::DwmFlush() }.is_err() {
                std::thread::sleep(Duration::from_millis(16));
            }
        }
    }
}

/// One destination row: source row `v` (fraction from the top) stretched over [l, r) (bitmap px),
/// from the mip level matching `squeeze` (source px per screen px), bilinear inside it, with
/// fractional coverage on the curved sides and `cover_y` for the top / bottom rows. Premultiplied.
fn draw_row(snap: &Snap, line: &mut [u32], v: f32, l: f32, r: f32, squeeze: f32, cover_y: f32) {
    let lv = (squeeze.max(1.0).log2() as usize).min(snap.levels.len() - 1);
    let level = &snap.levels[lv];
    let sy = (v * level.h as f32 - 0.5).clamp(0.0, (level.h - 1) as f32);
    let y0 = sy as usize;
    let fy = ((sy - y0 as f32) * 256.0) as u32;
    let row0 = &level.px[y0 * level.w..][..level.w];
    let row1 = &level.px[(y0 + 1).min(level.h - 1) * level.w..][..level.w];
    let step = level.w as f32 / (r - l);
    let (x0, x1) = ((l.floor() as i32).max(0), (r.ceil() as i32).min(line.len() as i32));
    // Source x in 16.16 fixed point, stepped per pixel (no float work in the loop but at the edges).
    let mut sx = (((x0 as f32 + 0.5 - l) * step - 0.5) * 65536.0) as i64;
    let inc = (step * 65536.0) as i64;
    let max = ((level.w - 1) as i64) << 16;
    let last = level.w - 1;
    for x in x0..x1 {
        let c = sx.clamp(0, max);
        sx += inc;
        let i = (c >> 16) as usize;
        let j = (i + 1).min(last);
        let fx = ((c >> 8) & 0xFF) as u32;
        let top = mix(row0[i], row0[j], fx);
        let px = if fy == 0 { top } else { mix(top, mix(row1[i], row1[j], fx), fy) } | 0xFF00_0000;
        // Partial coverage only on the curved sides (first / last pixel) and the top / bottom rows.
        let cover = if x == x0 || x == x1 - 1 {
            let xf = x as f32;
            ((xf + 1.0).min(r) - xf.max(l)).clamp(0.0, 1.0) * cover_y
        } else {
            cover_y
        };
        line[x as usize] = if cover >= 0.999 { px } else { premultiply(px, cover) };
    }
}

/// Settings › « Aperçu du génie »: a stand-in window over `area` goes into `icon` and comes back in the
/// current style, at the current speed. Nothing real is minimized. One preview at a time.
pub fn preview(area: Rf, icon: Rf) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static RUNNING: AtomicBool = AtomicBool::new(false);
    if RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    let spawned = std::thread::Builder::new().name("lucent-genie-preview".into()).spawn(move || {
        unsafe {
            use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        }
        let (w, h) = ((area.r - area.l).round().max(1.0) as usize, (area.b - area.t).round().max(1.0) as usize);
        if let Some(mut funnel) = Funnel::new(area, icon, Snap::sample(w, h, 0xFF0A_84FF)) {
            // « None » has no preview button; it falls back to the genie here.
            let style = match super::genie::style() {
                Style::Instant => Style::Genie,
                s => s,
            };
            funnel.style = style;
            let back = if style == Style::Genie { Some(super::genie::RESTORE_EASE) } else { style.ease() };
            funnel.frame(0.0);
            funnel.show();
            std::thread::sleep(Duration::from_millis(150));
            super::genie::run_frames(style.ms(false), false, style.ease(), |p| funnel.frame(p));
            std::thread::sleep(Duration::from_millis(350));
            super::genie::run_frames(style.ms(true), true, back, |p| funnel.frame(p));
            funnel.hold_and_fade(Duration::from_millis(300), Duration::from_millis(160));
        }
        RUNNING.store(false, Ordering::SeqCst);
    });
    if spawned.is_err() {
        RUNNING.store(false, Ordering::SeqCst);
    }
}

/// Threads a frame may use: the cores minus one for the game / app in front, at most 8.
fn workers() -> usize {
    static N: Lazy<usize> =
        Lazy::new(|| std::thread::available_parallelism().map_or(1, |n| n.get().saturating_sub(1).clamp(1, 8)));
    *N
}

fn premultiply(px: u32, a: f32) -> u32 {
    let k = (a * 256.0) as u32;
    let ch = |shift: u32| (((px >> shift) & 0xFF) * k >> 8) << shift;
    ch(24) | ch(16) | ch(8) | ch(0)
}

impl Drop for Funnel {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIN: Rf = Rf { l: 100.0, t: 100.0, r: 900.0, b: 700.0 };
    const ICON: Rf = Rf { l: 480.0, t: 1000.0, r: 520.0, b: 1040.0 };

    #[test]
    fn start_is_the_window_end_is_the_icon() {
        let (v, l, r) = funnel_row(WIN, ICON, 0.0, 400.0).unwrap();
        assert!((v - 0.5).abs() < 0.01 && (l - 100.0).abs() < 0.5 && (r - 900.0).abs() < 0.5);
        assert!(funnel_row(WIN, ICON, 0.0, 800.0).is_none());
        let (_, l, r) = funnel_row(WIN, ICON, 1.0, 1020.0).unwrap();
        assert!((l - 480.0).abs() < 0.5 && (r - 520.0).abs() < 0.5);
    }

    #[test]
    fn mid_flight_sides_curve_into_a_funnel() {
        // Halfway, rows nearer the dock are narrower: the sides bend (not two parallel edges).
        let p = 0.5;
        let widths: Vec<f32> = (0..2000)
            .filter_map(|y| funnel_row(WIN, ICON, p, y as f32).map(|(_, l, r)| r - l))
            .collect();
        assert!(widths.len() > 100);
        assert!(widths.first().unwrap() > &(widths.last().unwrap() * 3.0));
        assert!(widths.windows(2).all(|w| w[1] <= w[0] + 0.01), "width must only narrow toward the dock");
    }

    #[test]
    fn dock_on_top_is_the_mirror_image() {
        let flip = |r: Rf| Rf { l: r.l, t: -r.b, r: r.r, b: -r.t };
        let (v, l, r) = funnel_row(WIN, ICON, 0.4, 650.0).unwrap();
        let (v2, l2, r2) = funnel_row(flip(WIN), flip(ICON), 0.4, -650.0).unwrap();
        assert!((v - (1.0 - v2)).abs() < 1e-4 && (l - l2).abs() < 1e-3 && (r - r2).abs() < 1e-3);
    }

    #[test]
    fn premultiply_scales_every_channel() {
        assert_eq!(premultiply(0xFF80_4020, 0.5), 0x7F40_2010);
    }

    #[test]
    fn mix_blends_each_channel() {
        assert_eq!(mix(0xFF00_0000, 0xFFFF_FFFF, 0), 0xFF00_0000);
        assert_eq!(mix(0xFF00_0000, 0xFFFF_FFFF, 128), 0xFF7F_7F7F);
        assert_eq!(mix(0x0010_2030, 0x0030_2010, 128), 0x0020_2020);
    }

    #[test]
    fn mips_halve_and_average() {
        // 32x32 checkerboard of black / white: every level below the first is mid grey.
        let px = (0..32 * 32).map(|i| if (i % 32 + i / 32) % 2 == 0 { 0xFF00_0000 } else { 0xFFFF_FFFF }).collect();
        let snap = Snap::new(32, 32, px);
        assert_eq!(snap.levels.iter().map(|l| l.w).collect::<Vec<_>>(), vec![32, 16, 8]);
        assert!(snap.levels[1].px.iter().all(|&p| p == 0xFF7F_7F7F));
    }

    #[test]
    fn rows_are_sampled_from_the_matching_mip_and_edges_are_covered() {
        let snap = Snap::new(64, 64, (0..64 * 64).map(|i| if i % 2 == 0 { 0xFF00_0000 } else { 0xFFFF_FFFF }).collect());
        // Squeezed 8x: the stripes average out to grey instead of picking black or white (shimmer).
        let mut line = vec![0u32; 16];
        draw_row(&snap, &mut line, 0.5, 4.0, 12.0, 8.0, 1.0);
        assert!(line[5..11].iter().all(|&p| (0x70..=0x90).contains(&(p & 0xFF))), "{line:x?}");
        // Half-covered edge pixel: half alpha (premultiplied); outside: untouched.
        let mut line = vec![0u32; 8];
        draw_row(&snap, &mut line, 0.5, 2.5, 6.0, 1.0, 1.0);
        assert_eq!(line[2] >> 24, 0x7F);
        assert_eq!(line[1], 0);
        // Top / bottom row coverage scales alpha too.
        let mut line = vec![0u32; 8];
        draw_row(&snap, &mut line, 0.5, 0.0, 8.0, 1.0, 0.25);
        assert_eq!(line[4] >> 24, 0x3F);
    }

    #[test]
    fn gpu_grid_rows_follow_the_funnel_top_to_bottom() {
        // Same rows as the CPU funnel at every grid row, ordered down the screen, with the dock below and above.
        for icon in [ICON, Rf { t: -400.0, b: -360.0, ..ICON }] {
            for p in [0.0, 0.3, 0.6, 0.9] {
                let rows = grid_rows(WIN, icon, p, 64).unwrap();
                assert_eq!(rows.len(), 64);
                assert!(rows.windows(2).all(|w| w[1][0] >= w[0][0] && w[1][3] >= w[0][3]), "p={p} not top-down");
                assert!(rows[0][3] < 1e-4 && rows[63][3] > 1.0 - 1e-4);
                for row in &rows[1..63] {
                    let (v, l, r) = funnel_row(WIN, icon, p, row[0]).unwrap();
                    assert!((v - row[3]).abs() < 1e-3 && (l - row[1]).abs() < 0.05 && (r - row[2]).abs() < 0.05, "p={p} {row:?}");
                }
            }
        }
        // p = 0 is the window itself.
        let rows = grid_rows(WIN, ICON, 0.0, 64).unwrap();
        assert_eq!((rows[0][0], rows[63][0], rows[30][1], rows[30][2]), (100.0, 700.0, 100.0, 900.0));
        // Mips come out as BGRA bytes, floor-halved.
        let snap = Snap::sample(801, 600, 0xFF0A_84FF);
        let levels: Vec<_> = snap.levels().map(|(w, h, px)| (w, h, px.len())).collect();
        assert_eq!(levels[..2], [(801, 600, 801 * 600 * 4), (400, 300, 400 * 300 * 4)]);
    }

    #[test]
    fn snapshots_are_reused_only_at_the_same_size() {
        let snap = Snap::sample(800, 600, 0xFF0A_84FF);
        assert!(snap.fits(WIN));
        assert!(!snap.fits(Rf { r: 1300.0, ..WIN }));
    }
}

#[cfg(test)]
mod live {
    use super::*;
    use std::time::{Duration, Instant};
    use windows::Win32::Graphics::Gdi::{COLOR_HIGHLIGHT, HBRUSH};
    use windows::Win32::UI::WindowsAndMessaging::{
        DefWindowProcW, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, RegisterClassW, SW_SHOWMINNOACTIVE, TranslateMessage,
        WNDCLASSW, WS_OVERLAPPEDWINDOW,
    };

    unsafe extern "system" fn proc_(h: HWND, m: u32, w: windows::Win32::Foundation::WPARAM, l: windows::Win32::Foundation::LPARAM) -> windows::Win32::Foundation::LRESULT {
        unsafe { DefWindowProcW(h, m, w, l) }
    }

    /// Screen pixels of `area` as RGBA.
    fn capture_screen(area: Rf) -> Vec<u8> {
        let (w, h) = ((area.r - area.l) as i32, (area.b - area.t) as i32);
        let dib = Dib::new(w, h).unwrap();
        unsafe {
            let screen = GetDC(None);
            let _ = BitBlt(dib.dc, 0, 0, w, h, Some(screen), area.l as i32, area.t as i32, SRCCOPY | CAPTUREBLT);
            ReleaseDC(None, screen);
            std::slice::from_raw_parts(dib.bits, (w * h) as usize).iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8, 255]).collect()
        }
    }

    fn pump(ms: u64) {
        let end = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < end {
            unsafe {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Funnel on a throw-away window. `LUCENT_LIVE_X` = left edge of the screen to draw on (second
    /// screen: -2560). Slow motion (3 s) with the per-frame cost printed.
    #[test]
    #[ignore = "draws on the real desktop"]
    fn live_funnel() {
        let x0: i32 = std::env::var("LUCENT_LIVE_X").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
        unsafe {
            let instance = GetModuleHandleW(None).unwrap();
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(proc_),
                hInstance: instance.into(),
                lpszClassName: w!("LucentFunnelTest"),
                hbrBackground: HBRUSH((COLOR_HIGHLIGHT.0 + 1) as usize as *mut core::ffi::c_void),
                ..Default::default()
            });
            let hwnd = CreateWindowExW(WS_EX_NOACTIVATE, w!("LucentFunnelTest"), w!("Funnel test"), WS_OVERLAPPEDWINDOW, x0 + 640, 200, 1280, 800, None, None, Some(instance.into()), None).unwrap();
            // Never activated: the user may be playing on the main screen.
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            pump(800);
            let mut r = RECT::default();
            let _ = GetWindowRect(hwnd, &mut r);
            let win = Rf { l: r.left as f32 + 7.0, t: r.top as f32, r: r.right as f32 - 7.0, b: r.bottom as f32 - 7.0 };
            let icon = Rf { l: (x0 + 1256) as f32, t: 1380.0, r: (x0 + 1304) as f32, b: 1428.0 };
            let snap = capture(hwnd, win).expect("snapshot");
            let funnel = Funnel::new(win, icon, snap).expect("funnel");
            funnel.frame(0.0);
            funnel.show();
            let _ = ShowWindow(hwnd, SW_SHOWMINNOACTIVE);
            let (start, mut frames, mut cost) = (Instant::now(), 0u32, Duration::ZERO);
            while start.elapsed() < Duration::from_secs(3) {
                let t = Instant::now();
                funnel.frame(start.elapsed().as_secs_f32() / 3.0);
                cost += t.elapsed();
                frames += 1;
                let _ = windows::Win32::Graphics::Dwm::DwmFlush();
                // Two stills (mid-flight) for a visual check, when LUCENT_LIVE_PNG names a folder.
                if let Ok(dir) = std::env::var("LUCENT_LIVE_PNG") {
                    for (i, at) in [1.2f32, 1.9].iter().enumerate() {
                        let k = start.elapsed().as_secs_f32();
                        if k >= *at && k < at + 0.012 {
                            let area = Rf { l: (x0 + 400) as f32, t: 100.0, r: (x0 + 2160) as f32, b: 1440.0 };
                            let screen = capture_screen(area);
                            let _ = image::RgbaImage::from_raw(1760, 1340, screen).map(|img| img.save(format!("{dir}/funnel{i}.png")));
                        }
                    }
                }
            }
            println!("FUNNEL frames {frames}, avg draw {:.2} ms", cost.as_secs_f64() * 1000.0 / frames as f64);
            drop(funnel);
            let _ = DestroyWindow(hwnd);
        }
    }

    /// Per-frame cost of the funnel at 1920x1080 into a 48 px icon, on a window that is never shown
    /// (nothing drawn on the desktop). `cargo test --release --lib funnel_frame_cost -- --ignored --nocapture`.
    #[test]
    #[ignore = "benchmark"]
    fn funnel_frame_cost() {
        let win = Rf { l: 0.0, t: 0.0, r: 1920.0, b: 1032.0 };
        let icon = Rf { l: 936.0, t: 1040.0, r: 984.0, b: 1088.0 };
        let start = Instant::now();
        let snap = Snap::sample(1920, 1032, 0xFF0A_84FF);
        println!("FUNNEL snapshot + mips {:.2} ms", start.elapsed().as_secs_f64() * 1000.0);
        let funnel = Funnel::new(win, icon, snap).expect("funnel");
        let (n, start) = (120, Instant::now());
        for k in 0..n {
            funnel.frame(k as f32 / n as f32);
        }
        println!("FUNNEL avg frame {:.2} ms", start.elapsed().as_secs_f64() * 1000.0 / n as f64);
    }
}
