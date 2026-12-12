//! macOS-style "genie" minimize / restore for dock clicks. The whole window is one DWM thumbnail stretched
//! toward the dock icon (near edge leads, far edge follows, width narrows), composited by DWM on the GPU
//! (no pixel copy, live content) in a short-lived, click-through, top-most overlay. Windows'
//! own minimize / restore animation is turned off for that window meanwhile
//! (`DWMWA_TRANSITIONS_FORCEDISABLED`, restored afterwards). Geometry is pure (`strips`, tested).

use std::collections::HashSet;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use once_cell::sync::Lazy;
use parking_lot::Mutex;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_RECTSOURCE, DWM_TNP_SOURCECLIENTAREAONLY,
    DWM_TNP_VISIBLE, DWMWA_EXTENDED_FRAME_BOUNDS, DWMWA_TRANSITIONS_FORCEDISABLED, DwmFlush, DwmGetWindowAttribute,
    DwmRegisterThumbnail, DwmSetWindowAttribute, DwmUnregisterThumbnail, DwmUpdateThumbnailProperties,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWL_EXSTYLE, GetWindowLongPtrW, GetWindowPlacement, GetWindowRect,
    HTTRANSPARENT, LWA_ALPHA, SetLayeredWindowAttributes, SetWindowLongPtrW, WS_EX_LAYERED,
    IsIconic, MSG, PM_REMOVE, PeekMessageW, RegisterClassW, SW_SHOWNOACTIVATE, ShowWindow,
    TranslateMessage, WINDOWPLACEMENT, WM_NCHITTEST, WNDCLASSW, WPF_RESTORETOMAXIMIZED, WS_EX_NOACTIVATE,
    WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{BOOL, w};

/// Genie length: Settings › « Vitesse » (`windowAnimationSpeed`), mirrored by `set_style`.
/// Fast 230 ms, Normal 310 ms (default), Smooth 410 ms; the other styles scale with it.
const NORMAL_MS: u32 = 310;
static SPEED_MS: AtomicU32 = AtomicU32::new(NORMAL_MS);
/// Freeze frame after a restore: held while the app presents its first frames, then faded out.
const HOLD: Duration = Duration::from_millis(100);
const FADE: Duration = Duration::from_millis(120);
/// Instant style: Windows' transition stays off this long after the state change, then comes back.
const INSTANT_SETTLE: Duration = Duration::from_millis(250);

/// Settings › « Window Animation Style » (`windowAnimationStyle`), mirrored here by `set_style`.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Style {
    /// macOS genie: strips pinched into the icon.
    Genie,
    /// « Spatial Pop »: depth scale 1 <-> 0.92 about the window centre with a fade.
    Pop,
    /// « Crystal Glide »: vertical slide toward the dock with a fade.
    Glide,
    /// « None (Instant) »: no overlay and no Windows transition.
    Instant,
    /// « Windows 11 »: Windows' own minimize, shrink toward the icon with a fade (see `layout`).
    Windows,
}

static STYLE: AtomicU8 = AtomicU8::new(0);

impl Style {
    fn parse(s: &str) -> Style {
        match s {
            "pop" => Style::Pop,
            "glide" => Style::Glide,
            "none" => Style::Instant,
            "windows" => Style::Windows,
            _ => Style::Genie,
        }
    }
    /// Time easing of the overlay run (the funnel's restore has its own `RESTORE_EASE`).
    pub fn ease(self) -> Option<(f32, f32, f32, f32)> {
        (self == Style::Windows).then_some(WIN11_EASE)
    }
    pub fn ms(self, restoring: bool) -> u64 {
        let base = match (self, restoring) {
            (Style::Windows, false) => 250,
            (Style::Windows, true) => 333,
            (Style::Pop, false) => 300,
            (Style::Pop, true) => 360,
            (Style::Glide, false) => 320,
            (Style::Glide, true) => 380,
            (Style::Genie, false) => 920,
            (Style::Genie, true) => 990,
            _ => NORMAL_MS,
        };
        (base * SPEED_MS.load(Ordering::Relaxed) / NORMAL_MS) as u64
    }
}

/// Animation length of a speed preset ("fast" | "normal" | "smooth"), unknown = normal.
fn speed_ms(speed: &str) -> u32 {
    match speed {
        "fast" => 230,
        "smooth" => 410,
        _ => NORMAL_MS,
    }
}

pub fn set_style(s: &str, speed: &str) {
    STYLE.store(Style::parse(s) as u8, Ordering::Relaxed);
    SPEED_MS.store(speed_ms(speed), Ordering::Relaxed);
}

pub fn style() -> Style {
    match STYLE.load(Ordering::Relaxed) {
        1 => Style::Pop,
        2 => Style::Glide,
        3 => Style::Instant,
        4 => Style::Windows,
        _ => Style::Genie,
    }
}

/// Screen rectangle in physical pixels, as floats for the animation maths.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rf {
    pub l: f32,
    pub t: f32,
    pub r: f32,
    pub b: f32,
}

impl Rf {
    pub fn from_rect(r: RECT) -> Self {
        Rf { l: r.left as f32, t: r.top as f32, r: r.right as f32, b: r.bottom as f32 }
    }
    pub fn flip(self) -> Self {
        Rf { l: self.l, t: -self.b, r: self.r, b: -self.t }
    }
}

/// One strip: the source band `[v0, v1]` (fractions of the window height, top = 0) and where it goes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Strip {
    pub v0: f32,
    pub v1: f32,
    pub dst: Rf,
}

fn clamp01(x: f32) -> f32 {
    x.clamp(0.0, 1.0)
}
/// Smootherstep: zero velocity *and* acceleration at both ends, so the phases of the genie blend
/// without the small jolt smoothstep gives where one phase starts while another is still moving.
fn smooth(x: f32) -> f32 {
    let x = clamp01(x);
    x * x * x * (x * (6.0 * x - 15.0) + 10.0)
}
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// CSS `cubic-bezier(x1, y1, x2, y2)` evaluated at `x` (0..1), solved by bisection on the x curve
/// (monotonic for control x in 0..1). Called a few times per frame, never per pixel.
pub fn bezier((x1, y1, x2, y2): (f32, f32, f32, f32), x: f32) -> f32 {
    if x <= 0.0 || x >= 1.0 {
        return clamp01(x); // exact ends: frame 0 is the window, the last frame is the icon
    }
    let at = |t: f32, a: f32, b: f32| {
        let u = 1.0 - t;
        3.0 * u * u * t * a + 3.0 * u * t * t * b + t * t * t
    };
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    for _ in 0..24 {
        let mid = 0.5 * (lo + hi);
        if at(mid, x1, x2) < x { lo = mid } else { hi = mid }
    }
    at(0.5 * (lo + hi), y1, y2)
}

/// Phase A, neck pinch (p 0..0.58): the sides start bending at once (ease-out, no dead first frame).
const PINCH: (f32, f32, f32, f32) = (0.22, 1.0, 0.36, 1.0);
const PINCH_END: f32 = 0.58;
/// Phase B, suction (p 0.22..1, overlapping A): the far edge pours into the icon, slow start, long tail.
/// The near edge rides the same curve a little ahead so the window never pauses between phases.
const POUR: (f32, f32, f32, f32) = (0.32, 0.0, 0.15, 1.0);
const FAR_START: f32 = 0.22;
const NEAR_START: f32 = 0.06;
const NEAR_END: f32 = 0.88;
/// Restore: time is eased with a fast launch and a soft landing.
pub const RESTORE_EASE: (f32, f32, f32, f32) = (0.16, 1.0, 0.3, 1.0);

/// Genie frame at progress `p` (0 = the window as it is, 1 = inside the icon), solved with the icon
/// below the window (a dock on top is the mirror image). Computed once per frame.
#[derive(Clone, Copy, Debug)]
pub struct Shape {
    pub flipped: bool,
    pub w: Rf,
    pub i: Rf,
    /// Edge nearest the dock (leads) and farthest from it (follows), in the solved space.
    pub near: f32,
    pub far: f32,
    bend: f32,
    floor: f32,
}

impl Shape {
    pub fn at(win: Rf, icon: Rf, p: f32) -> Self {
        let flipped = (icon.t + icon.b) < (win.t + win.b);
        let (w, i) = if flipped { (win.flip(), icon.flip()) } else { (win, icon) };
        let near = lerp(w.b, i.b, bezier(POUR, (p - NEAR_START) / (NEAR_END - NEAR_START)));
        let far = lerp(w.t, i.t, bezier(POUR, (p - FAR_START) / (1.0 - FAR_START)));
        Shape { flipped, w, i, near, far, bend: bezier(PINCH, p / PINCH_END), floor: smooth(p) }
    }

    /// How far toward the icon width the row at source fraction `a` (top = 0) is pinched. The walls
    /// are a quintic S (C2): they hold the window width, curve through the waist, then run as a long
    /// narrow neck into the icon (the macOS pour).
    pub fn pinch(&self, a: f32) -> f32 {
        let span = (self.i.t - self.w.t).max(1.0);
        let u = smooth(((lerp(self.far, self.near, a) - self.w.t) / span - 0.08) / 0.76);
        self.bend * u.max(self.floor) // at p = 1 every row is icon-wide
    }
}

pub fn strips(win: Rf, icon: Rf, p: f32, n: usize) -> Vec<Strip> {
    let shape = Shape::at(win, icon, p);
    let (w, i, near, far) = (shape.w, shape.i, shape.near, shape.far);
    let pinch_at = |a: f32| shape.pinch(a);
    let bounds = strip_bounds(n, pinch_at);
    (0..n)
        .map(|k| {
            let (a, b) = (bounds[k], bounds[k + 1]);
            let (y0, y1) = (lerp(far, near, a), lerp(far, near, b));
            let pinch = pinch_at(0.5 * (a + b));
            let dst = Rf { l: lerp(w.l, i.l, pinch), t: y0, r: lerp(w.r, i.r, pinch), b: y1 };
            if shape.flipped { Strip { v0: 1.0 - b, v1: 1.0 - a, dst: dst.flip() } } else { Strip { v0: a, v1: b, dst } }
        })
        .collect()
}

/// Strip boundaries in source fractions (0 = top, 1 = bottom, `n + 1` values, increasing). Each flat
/// strip is a step in the curved side, so strips crowd where the width changes fastest (the waist)
/// and spread out where the sides are straight: the same count draws a much smoother curve. With
/// straight sides (p = 0) the split is even. The image is not distorted: every split maps the source
/// linearly onto the same span.
pub fn strip_bounds(n: usize, pinch_at: impl Fn(f32) -> f32) -> Vec<f32> {
    const GRID: usize = 512;
    // Weight per grid cell: an even share plus twice the change in width across it.
    let mut cum = Vec::with_capacity(GRID + 1);
    cum.push(0.0f32);
    let mut prev = pinch_at(0.0);
    for j in 1..=GRID {
        let next = pinch_at(j as f32 / GRID as f32);
        cum.push(cum[j - 1] + 1.0 / GRID as f32 + 2.0 * (next - prev).abs());
        prev = next;
    }
    let total = cum[GRID];
    let mut bounds = Vec::with_capacity(n + 1);
    let mut j = 0;
    for k in 0..=n {
        let target = total * k as f32 / n as f32;
        while j < GRID - 1 && cum[j + 1] < target {
            j += 1;
        }
        let f = ((target - cum[j]) / (cum[j + 1] - cum[j]).max(1e-9)).clamp(0.0, 1.0);
        bounds.push((j as f32 + f) / GRID as f32);
    }
    bounds[0] = 0.0;
    bounds[n] = 1.0;
    bounds
}

/// Fade into the icon over the last fifth so the hand-off to the dock icon is seamless.
pub fn opacity(p: f32) -> u8 {
    (255.0 * (1.0 - smooth((p - 0.76) / 0.24))).round() as u8
}

/// Frame of `style` at progress `p` (0 = the window as it is, 1 = gone): strips + their opacity.
/// Pop / Glide are eased on `p²`, which reads as an ease-in when minimizing and a soft deceleration when restoring.
/// Windows is linear in `p`: its run eases time instead (`Style::ease`).
pub fn layout(style: Style, win: Rf, icon: Rf, p: f32, n: usize) -> (Vec<Strip>, u8) {
    let q = p * p;
    let fade = (255.0 * (1.0 - q)).round() as u8;
    let (cx, cy, w, h) = ((win.l + win.r) / 2.0, (win.t + win.b) / 2.0, win.r - win.l, win.b - win.t);
    match style {
        Style::Pop => {
            let s = 1.0 - 0.08 * q;
            let dst = Rf { l: cx - 0.5 * w * s, t: cy - 0.5 * h * s, r: cx + 0.5 * w * s, b: cy + 0.5 * h * s };
            (vec![Strip { v0: 0.0, v1: 1.0, dst }], fade)
        }
        Style::Glide => {
            let toward = if (icon.t + icon.b) / 2.0 >= cy { 1.0 } else { -1.0 };
            let dy = toward * 0.18 * h * q;
            (vec![Strip { v0: 0.0, v1: 1.0, dst: Rf { t: win.t + dy, b: win.b + dy, ..win } }], fade)
        }
        Style::Windows => {
            let s = lerp(1.0, WIN11_SCALE, p);
            let (x, y) = (lerp(cx, (icon.l + icon.r) / 2.0, p), lerp(cy, (icon.t + icon.b) / 2.0, p));
            let dst = Rf { l: x - 0.5 * w * s, t: y - 0.5 * h * s, r: x + 0.5 * w * s, b: y + 0.5 * h * s };
            (vec![Strip { v0: 0.0, v1: 1.0, dst }], (255.0 * (1.0 - p)).round() as u8)
        }
        Style::Genie | Style::Instant => (strips(win, icon, p, n), opacity(p)),
    }
}

/// « Windows 11 » style, a copy of Windows 11's own minimize / restore. Windows gives no figures for
/// the window itself; its motion guidance (learn.microsoft.com, « Motion in Windows 11 ») gives the
/// curves: an exit is « Fast Out » cubic-bezier(0, 0, 0, 1) combined with a fade out, an entrance is
/// « Fast In » on the same curve, timed 167 / 250 / 333 ms. So the window shrinks to 30 % of its size
/// while its centre travels to the icon and it fades out (opacity follows progress), on that curve in
/// time: 250 ms out, 333 ms back at normal speed. Restore is the same path backwards on the same curve,
/// so it leaves the icon fast and lands softly at full size.
pub const WIN11_EASE: (f32, f32, f32, f32) = (0.0, 0.0, 0.0, 1.0);
const WIN11_SCALE: f32 = 0.3;


static BUSY: Lazy<Mutex<HashSet<isize>>> = Lazy::new(|| Mutex::new(HashSet::new()));

/// A minimize / restore animation is running.
pub fn busy() -> bool {
    !BUSY.lock().is_empty()
}

/// Minimize `hwnd` into `icon` (screen px). Returns at once; the animation runs on its own thread.
pub fn minimize(hwnd: HWND, icon: RECT) {
    let style = style();
    if style == Style::Instant {
        return spawn(hwnd, |h| {
            set_transitions(h, false);
            minimize_window(h);
            let _ = wait_iconic(h);
            std::thread::sleep(INSTANT_SETTLE);
            set_transitions(h, true);
        });
    }
    let Some(win) = visible_bounds(hwnd) else {
        return minimize_window(hwnd);
    };
    crate::perf::log(&format!("genie minimize style={style:?} ms={} win=({:.0},{:.0})-({:.0},{:.0})", style.ms(false), win.l, win.t, win.r, win.b));
    spawn(hwnd, move |h| {
        // Refused for an elevated window (Task Manager); Windows shows no animation of its own for
        // those here (it would aim at the hidden taskbar), so the genie plays either way.
        set_transitions(h, false);
        // Genie: a smooth funnel drawn from a snapshot (taken on the press when possible, kept for the
        // restore). DWM thumbnails are the fallback.
        if style == Style::Genie {
            if let Some(snap) = snapshot(h, win, true) {
                super::genie_funnel::remember(h, snap.clone());
                if let Some(funnel) = super::genie_funnel::open(win, Rf::from_rect(icon), snap) {
                    // The copy is composed on screen (show waits one DWM frame) before the window goes:
                    // no blank frame between them.
                    funnel.frame(0.0);
                    funnel.show();
                    minimize_window(h);
                    if wait_iconic(h) {
                        run_frames(style.ms(false), false, None, |p| funnel.frame(p));
                    }
                    set_transitions(h, true);
                    return;
                }
            }
        }
        let Some(overlay) = Overlay::new(h, win, Rf::from_rect(icon), style) else {
            minimize_window(h);
            set_transitions(h, true);
            return;
        };
        overlay.frame(0.0);
        overlay.show();
        minimize_window(h);
        // An elevated window gets a posted command: it minimizes a few ms later.
        if wait_iconic(h) {
            overlay.run(style.ms(false), false);
        }
        set_transitions(h, true);
    });
}

/// Snapshot started on the mouse press (`prepare`): (window, when, picture once taken).
type Prepared = (isize, Instant, Arc<OnceLock<Option<Arc<super::genie_funnel::Snap>>>>);
static PREPARED: Lazy<Mutex<Option<Prepared>>> = Lazy::new(|| Mutex::new(None));

/// Starts the genie snapshot of `hwnd` on a mouse press (dock icon or title-bar minimize button), so
/// the release that minimizes finds it ready: the funnel's first frame no longer waits on
/// `PrintWindow` (tens of ms on a Chromium window). Only for a shown window under the genie style.
pub fn prepare(hwnd: HWND) {
    if style() != Style::Genie {
        return;
    }
    let Some(win) = visible_bounds(hwnd) else { return };
    let key = hwnd.0 as isize;
    let cell = Arc::new(OnceLock::new());
    *PREPARED.lock() = Some((key, Instant::now(), cell.clone()));
    let _ = std::thread::Builder::new().name("lucent-genie-snap".into()).spawn(move || {
        let _ = cell.set(super::genie_funnel::capture(HWND(key as *mut core::ffi::c_void), win));
    });
}

/// The picture of `hwnd` at `win`: the one prepared on the press if it is fresh and the same size
/// (waits up to 150 ms for it to finish), else a new one when `fresh` allows (the window is still shown).
fn snapshot(hwnd: HWND, win: Rf, fresh: bool) -> Option<Arc<super::genie_funnel::Snap>> {
    let prepared = PREPARED.lock().take().filter(|(h, at, _)| *h == hwnd.0 as isize && at.elapsed() < Duration::from_secs(3));
    if let Some((_, _, cell)) = prepared {
        let deadline = Instant::now() + Duration::from_millis(150);
        while cell.get().is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        if let Some(Some(snap)) = cell.get() {
            if snap.fits(win) {
                return Some(snap.clone());
            }
        }
    }
    if fresh { super::genie_funnel::capture(hwnd, win) } else { None }
}

/// Waits up to 500 ms for `hwnd` to be minimized. False on timeout.
fn wait_iconic(hwnd: HWND) -> bool {
    let deadline = Instant::now() + Duration::from_millis(500);
    while unsafe { !IsIconic(hwnd).as_bool() } {
        if Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    true
}

// Plain minimize / restore (UIPI-safe fallbacks for elevated windows) live with the dock's activation in lucent-core.
pub use super::apps_enum::{minimize_window, restore_window};

/// Restore `hwnd` out of `icon`, then focus it with `focus`.
pub fn restore(hwnd: HWND, icon: RECT, focus: fn(HWND)) {
    let style = style();
    if style == Style::Instant {
        return spawn(hwnd, move |h| {
            set_transitions(h, false);
            restore_window(h);
            focus(h);
            std::thread::sleep(INSTANT_SETTLE);
            set_transitions(h, true);
        });
    }
    let Some(win) = restored_bounds(hwnd) else {
        restore_window(hwnd);
        return focus(hwnd);
    };
    spawn(hwnd, move |h| {
        set_transitions(h, false); // refused for elevated windows, which Windows does not animate here
        // Genie out of the picture taken when it was minimized (same size): the smooth funnel. None kept (minimized
        // long ago, or before Lucent started): the window is restored unseen and pictured first.
        let mut unseen = None;
        let funnel = (style == Style::Genie)
            .then(|| {
                super::genie_funnel::recall(h, win).map(|snap| (win, snap)).or_else(|| {
                    let (u, at, snap) = Unseen::restore(h)?;
                    unseen = Some(u);
                    Some((at, snap))
                })
            })
            .flatten()
            .and_then(|(at, snap)| super::genie_funnel::open(at, Rf::from_rect(icon), snap));
        if funnel.is_none() && style == Style::Genie && unsafe { !IsIconic(h).as_bool() } {
            // Restored, but no picture came: it shows as it is.
            drop(unseen);
            focus(h);
            set_transitions(h, true);
            return;
        }
        if let Some(funnel) = funnel {
            funnel.frame(1.0);
            funnel.show();
            run_frames(style.ms(true), true, Some(RESTORE_EASE), |p| funnel.frame(p));
            // The landed funnel is the window's picture where it returns: it stays up while the window
            // is restored (or made visible again) under it, until the app has presented, then fades.
            restore_window(h);
            drop(unseen);
            focus(h);
            funnel.hold_and_fade(HOLD, FADE);
            set_transitions(h, true);
            return;
        }
        let Some(overlay) = Overlay::new(h, win, Rf::from_rect(icon), style) else {
            restore_window(h);
            focus(h);
            set_transitions(h, true);
            return;
        };
        overlay.frame(1.0);
        overlay.show();
        overlay.run(style.ms(true), true);
        // Hand-off. The strips are live: once restored, many apps (Chromium, UWP, flip-model) present
        // nothing for a few frames, and the strips would go empty with them (the "gap"). So the
        // landed frame is frozen into a still picture, the window is restored under it, and the
        // picture fades out once the app has had time to present.
        let freeze = Freeze::capture(&win);
        drop(overlay);
        restore_window(h);
        focus(h);
        if let Some(freeze) = freeze {
            freeze.hold_and_fade(HOLD, FADE);
        }
        set_transitions(h, true);
    });
}

/// A window restored out of sight (layered at alpha 0) to take its picture: one minimized long ago or before Lucent
/// started has none kept, and its DWM thumbnail is blank or stale. Dropping it shows the window again as it was.
struct Unseen(HWND, isize);

impl Unseen {
    /// Restore `h` unseen and take its picture once it has painted (up to 400 ms). None: nothing was pictured
    /// (already layered by its app, an elevated window refusing the style, nothing painted); it may be restored.
    fn restore(h: HWND) -> Option<(Unseen, Rf, Arc<super::genie_funnel::Snap>)> {
        let layered = WS_EX_LAYERED.0 as isize;
        unsafe {
            let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
            if ex & layered != 0 {
                return None;
            }
            SetWindowLongPtrW(h, GWL_EXSTYLE, ex | layered);
            if GetWindowLongPtrW(h, GWL_EXSTYLE) & layered == 0 {
                return None;
            }
            let unseen = Unseen(h, ex);
            SetLayeredWindowAttributes(h, COLORREF(0), 0, LWA_ALPHA).ok()?;
            restore_window(h);
            let deadline = Instant::now() + Duration::from_millis(400);
            while Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(16));
                if IsIconic(h).as_bool() {
                    continue;
                }
                if let Some(snap) = visible_bounds(h).and_then(|at| super::genie_funnel::capture_printed(h, at).map(|s| (at, s))) {
                    return Some((unseen, snap.0, snap.1));
                }
            }
            None
        }
    }
}

impl Drop for Unseen {
    fn drop(&mut self) {
        unsafe {
            let _ = SetLayeredWindowAttributes(self.0, COLORREF(0), 255, LWA_ALPHA);
            SetWindowLongPtrW(self.0, GWL_EXSTYLE, self.1);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Dock icon click (moved from src-tauri's apps_enum shim)
// ---------------------------------------------------------------------------------------------

use super::apps_enum::{Activation, activation, focus};
use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};

/// Pointer down on a dock icon: when the click will minimize (the window is the foreground one),
/// the genie snapshot starts now instead of on release.
pub fn genie_prepare(hwnd_raw: i64) {
    let hwnd = HWND(hwnd_raw as isize as *mut core::ffi::c_void);
    if activation(hwnd) == Ok(Activation::Minimize) {
        prepare(hwnd);
    }
}

/// Taskbar semantics (`activation`): focused -> minimize, minimized -> restore + focus, background -> focus.
/// With `icon` (the dock icon's screen rect), minimize / restore run the genie animation.
pub fn activate_window(hwnd_raw: i64, icon: Option<[i32; 4]>) -> Result<(), String> {
    let hwnd = HWND(hwnd_raw as isize as *mut core::ffi::c_void);
    apply_activation(hwnd, icon, activation(hwnd)?);
    Ok(())
}

/// Execute the action decided while handling the click, even if the foreground changed meanwhile.
pub fn apply_activation(hwnd: HWND, icon: Option<[i32; 4]>, activation: Activation) {
    let icon = icon.map(|[left, top, right, bottom]| RECT { left, top, right, bottom }).filter(|r| r.right > r.left && r.bottom > r.top);
    match activation {
        Activation::Restore => {
            unsafe {
                let _ = AllowSetForegroundWindow(ASFW_ANY);
            }
            match icon {
                Some(r) => restore(hwnd, r, focus),
                None => {
                    restore_window(hwnd);
                    focus(hwnd);
                }
            }
        }
        Activation::Minimize => match icon {
            Some(r) => minimize(hwnd, r),
            None => minimize_window(hwnd),
        },
        Activation::Focus => focus(hwnd),
    }
}

fn spawn(hwnd: HWND, job: impl FnOnce(HWND) + Send + 'static) {
    let key = hwnd.0 as isize;
    if !BUSY.lock().insert(key) {
        return; // a genie for this window is already running: a double click is ignored
    }
    let run = move || {
        // Frames must not wait behind the dock's own work (app list refresh, glass redraw).
        unsafe {
            use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        }
        job(HWND(key as *mut core::ffi::c_void));
        BUSY.lock().remove(&key);
    };
    if std::thread::Builder::new().name("lucent-genie".into()).spawn(run).is_err() {
        BUSY.lock().remove(&key);
    }
}

/// Turns Windows' own minimize / restore transition off (`false`) or back on for `hwnd`. Never
/// sleeps: it is re-enabled once the genie has finished, so the animation thread never stalls.
/// False when Windows refuses (an elevated window, from this non-elevated process).
fn set_transitions(hwnd: HWND, enabled: bool) -> bool {
    let v = BOOL::from(!enabled);
    unsafe { DwmSetWindowAttribute(hwnd, DWMWA_TRANSITIONS_FORCEDISABLED, &v as *const BOOL as _, size_of::<BOOL>() as u32) }.is_ok()
}

/// Visible frame (no invisible resize borders) of a shown window.
fn visible_bounds(hwnd: HWND) -> Option<Rf> {
    let mut r = RECT::default();
    unsafe {
        if IsIconic(hwnd).as_bool() {
            return None;
        }
        DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut RECT as _, size_of::<RECT>() as u32).ok()?;
    }
    sane(Rf::from_rect(r))
}

/// Where a minimized window comes back: its restore rectangle, or its monitor's work area if it was maximized.
fn restored_bounds(hwnd: HWND) -> Option<Rf> {
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect};
    let mut wp = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
    unsafe {
        GetWindowPlacement(hwnd, &mut wp).ok()?;
        let normal = wp.rcNormalPosition; // workspace coordinates
        let mon = MonitorFromRect(&normal, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(mon, &mut mi).as_bool() {
            return None;
        }
        if wp.flags.0 & WPF_RESTORETOMAXIMIZED.0 != 0 {
            return sane(Rf::from_rect(mi.rcWork));
        }
        let (dx, dy) = ((mi.rcWork.left - mi.rcMonitor.left) as f32, (mi.rcWork.top - mi.rcMonitor.top) as f32);
        let r = Rf::from_rect(normal);
        // ≈7 px invisible resize border each side (left, right, bottom) on Windows 10/11.
        sane(Rf { l: r.l + dx + 7.0, t: r.t + dy, r: r.r + dx - 7.0, b: r.b + dy - 7.0 })
    }
}

fn sane(r: Rf) -> Option<Rf> {
    (r.r - r.l >= 40.0 && r.b - r.t >= 40.0 && r.r - r.l < 20_000.0 && r.b - r.t < 20_000.0).then_some(r)
}

unsafe extern "system" fn overlay_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCHITTEST {
        return LRESULT(HTTRANSPARENT as isize);
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// Registers the click-through overlay class once (strips, funnel and freeze windows share it).
pub fn register_class() -> bool {
    static CLASS: Lazy<bool> = Lazy::new(|| unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(overlay_proc), hInstance: instance.into(), lpszClassName: w!("LucentGenie"), ..Default::default() }) != 0
    });
    *CLASS
}

struct Overlay {
    hwnd: HWND,
    thumbs: Vec<isize>,
    origin: (f32, f32),
    win: Rf,
    icon: Rf,
    style: Style,
    /// Source size in thumbnail coordinates (the source window's rect, borders included).
    src_frame: (f32, f32, f32, f32),
}

/// Visible frame of a shown window inside its thumbnail source (the window rect, invisible borders
/// included): (x, y, w, h). None while minimized, where that rect is meaningless.
fn source_frame(source: HWND) -> Option<(f32, f32, f32, f32)> {
    let mut wr = RECT::default();
    let mut fr = RECT::default();
    unsafe {
        if IsIconic(source).as_bool() {
            return None;
        }
        GetWindowRect(source, &mut wr).ok()?;
        DwmGetWindowAttribute(source, DWMWA_EXTENDED_FRAME_BOUNDS, &mut fr as *mut RECT as _, size_of::<RECT>() as u32).ok()?;
    }
    Some(((fr.left - wr.left) as f32, (fr.top - wr.top) as f32, (fr.right - fr.left) as f32, (fr.bottom - fr.top) as f32))
}

impl Overlay {
    fn new(source: HWND, win: Rf, icon: Rf, style: Style) -> Option<Self> {
        if !register_class() {
            return None;
        }
        let (l, t) = (win.l.min(icon.l).floor(), win.t.min(icon.t).floor());
        let (r, b) = (win.r.max(icon.r).ceil(), win.b.max(icon.b).ceil());
        let frame = source_frame(source).unwrap_or((7.0, 0.0, win.r - win.l, win.b - win.t));
        unsafe {
            let instance = GetModuleHandleW(None).ok()?;
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_NOREDIRECTIONBITMAP,
                w!("LucentGenie"),
                w!(""),
                WS_POPUP,
                l as i32,
                t as i32,
                (r - l) as i32,
                (b - t) as i32,
                None,
                None,
                Some(instance.into()),
                None,
            )
            .ok()?;
            // More strips = smoother curved sides (each strip is a flat band). Each costs one DWM call
            // per frame (~42 µs measured), so the count follows the refresh rate: 96 at 60 Hz, 82 at
            // 144 Hz, 49 at 240 Hz (≈ 50 % of a refresh), and strips stay ≥ 8 px of window each.
            // Genie, Pop and Glide move the window as one piece: a single thumbnail.
            let n = if matches!(style, Style::Genie | Style::Pop | Style::Glide | Style::Windows) { 1 } else { strip_budget().min(((win.b - win.t) / 8.0) as usize).clamp(24, 96) };
            let mut thumbs = Vec::with_capacity(n);
            for _ in 0..n {
                match DwmRegisterThumbnail(hwnd, source) {
                    Ok(id) => thumbs.push(id),
                    Err(_) => {
                        thumbs.into_iter().for_each(|id| { let _ = DwmUnregisterThumbnail(id); });
                        let _ = DestroyWindow(hwnd);
                        return None;
                    }
                }
            }
            Some(Overlay { hwnd, thumbs, origin: (l, t), win, icon, style, src_frame: frame })
        }
    }

    fn show(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            let _ = DwmFlush();
        }
    }

    fn frame(&self, p: f32) {
        let (fx, fy, fw, fh) = self.src_frame;
        let (ox, oy) = self.origin;
        let (list, alpha) = layout(self.style, self.win, self.icon, p, self.thumbs.len());
        for (s, &id) in list.iter().zip(&self.thumbs) {
            // DWM filters each scaled thumbnail with a soft, partly transparent edge, so touching strips
            // left hairlines of desktop between them (most visible just before a restore lands). Every
            // strip but the last runs 1 px into the next one, source and destination alike.
            let seam = if s.v1 < 1.0 { 1 } else { 0 };
            let props = DWM_THUMBNAIL_PROPERTIES {
                dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_RECTSOURCE | DWM_TNP_OPACITY | DWM_TNP_VISIBLE | DWM_TNP_SOURCECLIENTAREAONLY,
                rcDestination: RECT {
                    left: (s.dst.l - ox).round() as i32,
                    top: (s.dst.t - oy).round() as i32,
                    right: (s.dst.r - ox).round() as i32,
                    bottom: (s.dst.b - oy).round() as i32 + seam,
                },
                rcSource: RECT {
                    left: fx as i32,
                    top: (fy + s.v0 * fh).round() as i32,
                    right: (fx + fw) as i32,
                    bottom: ((fy + s.v1 * fh).round() as i32 + seam).min((fy + fh).round() as i32),
                },
                opacity: alpha,
                fVisible: BOOL::from(s.dst.b - s.dst.t >= 0.5),
                fSourceClientAreaOnly: BOOL::from(false),
            };
            unsafe {
                let _ = DwmUpdateThumbnailProperties(id, &props);
            }
        }
    }

    /// Runs the animation to its end, vsynced on DWM (`reverse`: icon -> window).
    fn run(&self, ms: u64, reverse: bool) {
        run_frames(ms, reverse, self.style.ease(), |p| self.frame(p));
    }
}

/// Calls `draw(p)` once per DWM frame until the animation ends (`reverse`: p runs 1 -> 0), time
/// optionally eased by a cubic-bezier.
pub fn run_frames(ms: u64, reverse: bool, ease: Option<(f32, f32, f32, f32)>, draw: impl Fn(f32)) {
    {
        let start = Instant::now();
        let total = Duration::from_millis(ms);
        let mut last_cost = Duration::from_millis(2);
        // LUCENT_PERF=1: one line per frame (gap between draws, draw cost), one summary at the end.
        let trace = crate::perf::enabled();
        let (mut frames, mut slow, mut worst, mut prev) = (0u32, 0u32, 0.0f32, None::<Instant>);
        loop {
            // Sample the animation at the vblank this frame will actually be shown on: the first one
            // after the updates are sent (last frame's cost + margin), not the moment the loop woke
            // up; that drifts by a few ms per frame and reads as micro-stutter.
            let lead = last_cost + Duration::from_micros(500);
            let shown_at = next_vblank(lead).map_or_else(|| start.elapsed(), |at| at.saturating_duration_since(start));
            let k = (shown_at.as_secs_f32() / total.as_secs_f32()).min(1.0);
            let e = ease.map_or(k, |c| if k >= 1.0 { 1.0 } else { bezier(c, k) });
            let t = Instant::now();
            let gap = prev.map_or(0.0, |p| t.duration_since(p).as_secs_f32() * 1e3);
            prev = Some(t);
            draw(if reverse { 1.0 - e } else { e });
            let cost = t.elapsed();
            // Decaying peak, not the last cost: one cheap frame after a heavy one aimed at a vblank the next
            // heavy frame missed, so the sampled time jumped back and forth (read as lag).
            last_cost = cost.max(last_cost.mul_f32(0.85));
            frames += 1;
            if trace && frames > 1 {
                slow += u32::from(gap > 20.0);
                worst = worst.max(gap);
                crate::perf::log(&format!("genie frame {frames:03} p={e:.3} gap={gap:.1}ms draw={:.2}ms", cost.as_secs_f32() * 1e3));
            }
            unsafe {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                if DwmFlush().is_err() {
                    std::thread::sleep(Duration::from_millis(16));
                }
            }
            if k >= 1.0 {
                break;
            }
        }
        if trace {
            crate::perf::log(&format!("genie run done asked_ms={ms} frames={frames} slow={slow} worst_gap={worst:.1}ms total={:.0}ms", start.elapsed().as_secs_f32() * 1e3));
        }
    }
}

/// Strips that fit in ~50 % of one refresh at ~42 µs per DWM call (40 when DWM timing is unavailable).
/// Updates start right after a composition (`DwmFlush`), so half a refresh leaves a safe margin.
fn strip_budget() -> usize {
    use windows::Win32::System::Performance::QueryPerformanceFrequency;
    let mut freq = 0i64;
    let period_us = timing().and_then(|info| {
        unsafe { QueryPerformanceFrequency(&mut freq).ok()? };
        (freq > 0 && info.qpcRefreshPeriod > 0).then(|| info.qpcRefreshPeriod as f64 * 1e6 / freq as f64)
    });
    period_us.map_or(40, |us| strips_for_period(us))
}

fn strips_for_period(period_us: f64) -> usize {
    ((period_us * 0.5 / 42.0) as usize).clamp(40, 96)
}

fn timing() -> Option<windows::Win32::Graphics::Dwm::DWM_TIMING_INFO> {
    use windows::Win32::Graphics::Dwm::{DWM_TIMING_INFO, DwmGetCompositionTimingInfo};
    let mut info = DWM_TIMING_INFO { cbSize: size_of::<DWM_TIMING_INFO>() as u32, ..Default::default() };
    unsafe { DwmGetCompositionTimingInfo(HWND::default(), &mut info) }.ok().map(|_| info)
}

/// The first vblank at least `lead` from now, as an `Instant` (DWM reports QPC ticks).
fn next_vblank(lead: Duration) -> Option<Instant> {
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    let info = timing()?;
    let (mut now, mut freq) = (0i64, 0i64);
    unsafe {
        QueryPerformanceCounter(&mut now).ok()?;
        QueryPerformanceFrequency(&mut freq).ok()?;
    }
    let period = info.qpcRefreshPeriod as i64;
    if freq <= 0 || period <= 0 {
        return None;
    }
    let ready = now + (lead.as_nanos() as i128 * freq as i128 / 1_000_000_000) as i64;
    let mut vblank = info.qpcVBlank as i64;
    while vblank <= ready {
        vblank += period;
    }
    Some(Instant::now() + Duration::from_nanos(((vblank - now) as i128 * 1_000_000_000 / freq as i128) as u64))
}

impl Drop for Overlay {
    fn drop(&mut self) {
        unsafe {
            for &id in &self.thumbs {
                let _ = DwmUnregisterThumbnail(id);
            }
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Title-bar minimize button
// ---------------------------------------------------------------------------------------------

/// Dock icon of every window the dock lists, in screen px (pushed by the dock: `set_dock_icon_rects`).
static ICONS: Lazy<Mutex<std::collections::HashMap<isize, RECT>>> = Lazy::new(|| Mutex::new(std::collections::HashMap::new()));
/// Window whose minimize button is being pressed (set on button down, checked on button up).
static PRESSED: Lazy<Mutex<Option<isize>>> = Lazy::new(|| Mutex::new(None));

/// How sure the hook is that a press is on a minimize button.
#[derive(Clone, Copy, PartialEq, Debug)]
enum MinButton {
    /// The window said so (`HTMINBUTTON`): the overlay can go up before the app even minimizes.
    Reported,
    /// The window draws its own buttons and answers "client" (Windows Terminal, Task Manager,
    /// Electron apps): the press is in the usual minimize slot, so only a real minimize counts.
    Slot,
}

/// Could `(x, y)` be the minimize button of a window that draws its own caption buttons (answers "client")?
/// Any press in the top 40 px over the right-hand button group (four 46 px buttons at 100 %), except the
/// outermost 24 px (close). Button sizes vary (Riot Client: ~36 px, minimize second from the right), and a
/// wrong guess costs nothing: the genie only runs if the window really goes iconic within 500 ms.
fn in_min_slot(frame: RECT, x: i32, y: i32, scale: f32) -> bool {
    let px = |v: f32| (v * scale).round() as i32;
    y >= frame.top && y < frame.top + px(40.0) && x >= frame.right - px(4.0 * 46.0) && x < frame.right - px(24.0)
}

pub fn set_icon_rects(rects: impl IntoIterator<Item = (isize, RECT)>) {
    *ICONS.lock() = rects.into_iter().collect();
}

/// One of the dock's icons on screen (Settings preview target), if the dock reported any.
pub fn any_icon() -> Option<RECT> {
    ICONS.lock().values().min_by_key(|r| r.left).copied()
}

/// `WM_NCHITTEST` answer for a click on a window's own minimize button.
const HTMINBUTTON: usize = 8;

/// Hook thread id: 0 = no hook, `HOOK_STARTING` = spawned, not running yet.
static HOOK_THREAD: AtomicU32 = AtomicU32::new(0);
const HOOK_STARTING: u32 = u32::MAX;

/// Low-level mouse hook on its own thread: a click on a dock-listed window's minimize button turns
/// Windows' transition off for that window *before* the app gets the click, so the genie replaces it.
/// The hook only reads: every event is passed on unchanged, and it never blocks (`try_lock`, a 25 ms
/// abort-if-hung hit test, and only for presses near a listed window's top-right corner).
/// It exists only while `macosWindowAnimation` is on (with it off nothing global is installed), and
/// `false` (setting turned off, app exit) unhooks it on its own thread. Idempotent.
/// Bug report: whether the title-bar minimize hook is installed.
pub fn title_bar_hook_on() -> bool {
    HOOK_THREAD.load(Ordering::SeqCst) != 0
}

pub fn set_title_bar_hook(enabled: bool) {
    use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_QUIT};
    if !enabled {
        let tid = HOOK_THREAD.swap(0, Ordering::SeqCst);
        if tid != 0 && tid != HOOK_STARTING {
            unsafe {
                let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
        *PRESSED.lock() = None;
        return;
    }
    if HOOK_THREAD.compare_exchange(0, HOOK_STARTING, Ordering::SeqCst, Ordering::SeqCst).is_err() {
        return;
    }
    let spawned = std::thread::Builder::new().name("lucent-minbutton".into()).spawn(|| unsafe {
        use windows::Win32::System::Threading::GetCurrentThreadId;
        use windows::Win32::UI::WindowsAndMessaging::{GetMessageW, PM_NOREMOVE, SetWindowsHookExW, UnhookWindowsHookEx, WH_MOUSE_LL, WM_USER};
        // A message queue must exist before anyone can post WM_QUIT to this thread.
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, None, WM_USER, WM_USER, PM_NOREMOVE);
        let tid = GetCurrentThreadId();
        if HOOK_THREAD.compare_exchange(HOOK_STARTING, tid, Ordering::SeqCst, Ordering::SeqCst).is_err() {
            return; // turned off before it started
        }
        let instance = GetModuleHandleW(None).unwrap_or_default();
        if let Ok(hook) = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), Some(instance.into()), 0) {
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let _ = UnhookWindowsHookEx(hook);
        }
        let _ = HOOK_THREAD.compare_exchange(tid, 0, Ordering::SeqCst, Ordering::SeqCst);
    });
    if spawned.is_err() {
        HOOK_THREAD.store(0, Ordering::SeqCst);
    }
}



unsafe extern "system" fn mouse_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    use windows::Win32::UI::WindowsAndMessaging::{CallNextHookEx, HC_ACTION, MSLLHOOKSTRUCT, WM_LBUTTONDOWN, WM_LBUTTONUP};
    if code == HC_ACTION as i32 && (wp.0 as u32 == WM_LBUTTONDOWN || wp.0 as u32 == WM_LBUTTONUP) {
        let info = unsafe { &*(lp.0 as *const MSLLHOOKSTRUCT) };
        let target = min_button_under(info.pt);
        if wp.0 as u32 == WM_LBUTTONDOWN {
            *PRESSED.lock() = target.map(|(h, _, _)| h.0 as isize);
            // The press comes ~100 ms before the release: the snapshot is ready when the window goes.
            if let Some((h, _, _)) = target {
                prepare(h);
            }
        } else if let Some(pressed) = PRESSED.lock().take() {
            // A real click: pressed and released on the same window's minimize button.
            if let Some((hwnd, icon, kind)) = target.filter(|(h, _, _)| h.0 as isize == pressed) {
                on_minimize_click(hwnd, icon, kind);
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

/// The dock-listed top-level window whose minimize button is under `pt`, with its dock icon.
fn min_button_under(pt: windows::Win32::Foundation::POINT) -> Option<(HWND, RECT, MinButton)> {
    use windows::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_NCHITTEST, WindowFromPoint};
    // Dock hidden behind a fullscreen app: no genie toward it (its top-most overlay would draw over the game).
    // An auto-hidden dock keeps its resting icon rects: the window lands where the dock comes back.
    if super::dock::overlays_hidden() {
        return None;
    }
    unsafe {
        let under = WindowFromPoint(pt);
        let root = GetAncestor(under, GA_ROOT);
        let icon = *ICONS.try_lock()?.get(&(root.0 as isize))?;
        // Caption buttons sit in the top-right corner: skip the hit test for every other click.
        let mut frame = RECT::default();
        DwmGetWindowAttribute(root, DWMWA_EXTENDED_FRAME_BOUNDS, &mut frame as *mut RECT as _, size_of::<RECT>() as u32).ok()?;
        if pt.y - frame.top > 96 || frame.right - pt.x > 480 {
            return None;
        }
        let xy = ((pt.y as u16 as u32) << 16 | pt.x as u16 as u32) as isize;
        let hit = |h: HWND| {
            let mut out = 0usize;
            let sent = SendMessageTimeoutW(h, WM_NCHITTEST, WPARAM(0), LPARAM(xy), SMTO_ABORTIFHUNG, 25, Some(&mut out));
            sent.0 != 0 && out == HTMINBUTTON
        };
        // The window right under the cursor first: WinUI / UWP title bars answer from a child window.
        if (under != root && hit(under)) || hit(root) {
            return Some((root, icon, MinButton::Reported));
        }
        let scale = super::os::dpi_for_window(root).max(96) as f32 / 96.0;
        in_min_slot(frame, pt.x, pt.y, scale).then_some((root, icon, MinButton::Slot))
    }
}

/// Called from the hook, before the app sees the button release: transition off now (synchronous),
/// and the genie starts once the window is minimized. If it is not minimized within 500 ms (the app
/// cancelled, or a `Slot` guess was wrong), the transition is turned back on and nothing else happens.
fn on_minimize_click(hwnd: HWND, icon: RECT, kind: MinButton) {
    let Some(win) = visible_bounds(hwnd) else { return };
    let style = style();
    set_transitions(hwnd, false); // refused for elevated windows, which Windows does not animate here
    spawn(hwnd, move |h| {
        if style == Style::Instant {
            if wait_iconic(h) {
                std::thread::sleep(INSTANT_SETTLE);
            }
            set_transitions(h, true);
            return;
        }
        let Some(overlay) = Overlay::new(h, win, Rf::from_rect(icon), style) else {
            set_transitions(h, true);
            return;
        };
        // A reported button: the overlay goes up at once as an exact live copy, so the window never
        // leaves a gap. A slot guess: only once it is really minimized (the overlay is not
        // click-through for other apps, and a wrong guess must not eat the next clicks).
        if kind == MinButton::Reported {
            overlay.frame(0.0);
            overlay.show();
        }
        if !wait_iconic(h) {
            set_transitions(h, true);
            return;
        }
        // The snapshot started on the press: the smooth funnel takes over from the live copy (same
        // picture at p = 0, so the swap is invisible). Without it, the DWM copy runs the genie.
        let pictured = Instant::now();
        let funnel = (style == Style::Genie)
            .then(|| snapshot(h, win, false))
            .flatten()
            .and_then(|snap| {
                super::genie_funnel::remember(h, snap.clone());
                super::genie_funnel::open(win, Rf::from_rect(icon), snap)
            });
        crate::perf::log(&format!("genie min click snapshot+funnel {:.0} ms -> {}", pictured.elapsed().as_secs_f32() * 1e3, if funnel.is_some() { "funnel" } else { "overlay" }));
        if let Some(funnel) = funnel {
            funnel.frame(0.0);
            funnel.show();
            drop(overlay);
            run_frames(style.ms(false), false, None, |p| funnel.frame(p));
            set_transitions(h, true);
            return;
        }
        if kind == MinButton::Slot {
            overlay.frame(0.0);
            overlay.show();
        }
        overlay.run(style.ms(false), false);
        set_transitions(h, true);
    });
}

/// A still picture of a screen rectangle in a click-through, top-most layered window: bridges the
/// frames between the last strip and the restored app's first present.
struct Freeze {
    hwnd: HWND,
}

impl Freeze {
    fn capture(area: &Rf) -> Option<Self> {
        use windows::Win32::Foundation::{POINT, SIZE};
        use windows::Win32::Graphics::Gdi::{
            AC_SRC_OVER, BLENDFUNCTION, BitBlt, CAPTUREBLT, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject,
            GetDC, ReleaseDC, SRCCOPY, SelectObject,
        };
        use windows::Win32::UI::WindowsAndMessaging::{ULW_ALPHA, UpdateLayeredWindow, WS_EX_LAYERED};
        let (l, t) = (area.l.round() as i32, area.t.round() as i32);
        let (w, h) = ((area.r - area.l).round() as i32, (area.b - area.t).round() as i32);
        if w <= 0 || h <= 0 {
            return None;
        }
        unsafe {
            let instance = GetModuleHandleW(None).ok()?;
            // Same class as the strip overlay (registered by Overlay::new, which always runs first).
            let hwnd = CreateWindowExW(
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
            .ok()?;
            let screen = GetDC(None);
            let mem = CreateCompatibleDC(Some(screen));
            let bmp = CreateCompatibleBitmap(screen, w, h);
            let old = SelectObject(mem, bmp.into());
            // The composed screen there is the landed strips: the window's last picture where it returns.
            let copied = BitBlt(mem, 0, 0, w, h, Some(screen), l, t, SRCCOPY | CAPTUREBLT).is_ok();
            // Constant alpha only (AlphaFormat 0): BitBlt leaves the alpha channel at 0.
            let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: 0 };
            let shown = copied
                && UpdateLayeredWindow(
                    hwnd,
                    Some(screen),
                    Some(&POINT { x: l, y: t }),
                    Some(&SIZE { cx: w, cy: h }),
                    Some(mem),
                    Some(&POINT::default()),
                    Default::default(),
                    Some(&blend),
                    ULW_ALPHA,
                )
                .is_ok();
            SelectObject(mem, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(mem);
            ReleaseDC(None, screen);
            if !shown {
                let _ = DestroyWindow(hwnd);
                return None;
            }
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = DwmFlush();
            Some(Freeze { hwnd })
        }
    }

    fn hold_and_fade(&self, hold: Duration, fade: Duration) {
        use windows::Win32::Graphics::Gdi::{AC_SRC_OVER, BLENDFUNCTION};
        use windows::Win32::UI::WindowsAndMessaging::{ULW_ALPHA, UpdateLayeredWindow};
        let start = Instant::now();
        while start.elapsed() < hold + fade {
            let k = start.elapsed().saturating_sub(hold).as_secs_f32() / fade.as_secs_f32();
            let alpha = (255.0 * (1.0 - smooth(k))).round() as u8;
            let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: alpha, AlphaFormat: 0 };
            unsafe {
                let _ = UpdateLayeredWindow(self.hwnd, None, None, None, None, None, Default::default(), Some(&blend), ULW_ALPHA);
                if DwmFlush().is_err() {
                    std::thread::sleep(Duration::from_millis(16));
                }
            }
        }
    }
}

impl Drop for Freeze {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIN: Rf = Rf { l: 200.0, t: 100.0, r: 1400.0, b: 900.0 };
    const ICON_BELOW: Rf = Rf { l: 900.0, t: 1380.0, r: 940.0, b: 1420.0 };
    const ICON_ABOVE: Rf = Rf { l: 900.0, t: 10.0, r: 940.0, b: 50.0 };

    fn close(a: Rf, b: Rf) -> bool {
        (a.l - b.l).abs() < 0.01 && (a.t - b.t).abs() < 0.01 && (a.r - b.r).abs() < 0.01 && (a.b - b.b).abs() < 0.01
    }

    #[test]
    fn starts_as_the_window_and_ends_in_the_icon() {
        for icon in [ICON_BELOW, ICON_ABOVE] {
            let s0 = strips(WIN, icon, 0.0, 40);
            assert!(close(Rf { t: s0.iter().map(|s| s.dst.t).fold(f32::MAX, f32::min), b: s0.iter().map(|s| s.dst.b).fold(f32::MIN, f32::max), ..s0[0].dst }, WIN));
            assert!(s0.iter().all(|s| s.dst.l == WIN.l && s.dst.r == WIN.r));
            let s1 = strips(WIN, icon, 1.0, 40);
            assert!(s1.iter().all(|s| s.dst.l >= icon.l - 0.01 && s.dst.r <= icon.r + 0.01 && s.dst.t >= icon.t - 0.01 && s.dst.b <= icon.b + 0.01));
        }
    }

    #[test]
    fn strips_tile_the_source_and_stay_contiguous() {
        for icon in [ICON_BELOW, ICON_ABOVE] {
            for p in [0.0, 0.3, 0.6, 0.9] {
                let mut s = strips(WIN, icon, p, 32);
                s.sort_by(|a, b| a.v0.total_cmp(&b.v0));
                assert_eq!(s[0].v0, 0.0);
                assert!((s[31].v1 - 1.0).abs() < 1e-6);
                for pair in s.windows(2) {
                    assert!((pair[0].v1 - pair[1].v0).abs() < 1e-6);
                    assert!((pair[0].dst.b - pair[1].dst.t).abs() < 0.01, "gap at p={p}");
                }
            }
        }
    }

    fn union(s: &[Strip]) -> Rf {
        s.iter().fold(Rf { l: f32::MAX, t: f32::MAX, r: f32::MIN, b: f32::MIN }, |u, s| Rf { l: u.l.min(s.dst.l), t: u.t.min(s.dst.t), r: u.r.max(s.dst.r), b: u.b.max(s.dst.b) })
    }

    #[test]
    fn every_style_starts_as_the_window_opaque_and_ends_invisible() {
        for style in [Style::Genie, Style::Pop, Style::Glide, Style::Windows] {
            for icon in [ICON_BELOW, ICON_ABOVE] {
                let (s0, a0) = layout(style, WIN, icon, 0.0, 24);
                assert!(close(union(&s0), WIN), "{style:?} p=0 is not the window");
                assert_eq!(a0, 255);
                assert_eq!(layout(style, WIN, icon, 1.0, 24).1, 0, "{style:?} p=1 still visible");
            }
        }
    }

    #[test]
    fn windows_style_shrinks_into_the_icon_and_fades() {
        for icon in [ICON_BELOW, ICON_ABOVE] {
            let centre = |r: Rf| ((r.l + r.r) / 2.0, (r.t + r.b) / 2.0);
            let (ix, iy) = centre(icon);
            let mut prev = (WIN.r - WIN.l, f32::MAX, 256u16);
            for k in 1..=20 {
                let (s, a) = layout(Style::Windows, WIN, icon, k as f32 / 20.0, 1);
                let d = s[0].dst;
                let (w, (x, y)) = (d.r - d.l, centre(d));
                let dist = ((x - ix).powi(2) + (y - iy).powi(2)).sqrt();
                // Smaller, nearer the icon and fainter at every step; the window keeps its proportions.
                assert!(w < prev.0 && dist < prev.1 && (a as u16) < prev.2, "k = {k}");
                assert!(((d.b - d.t) / w - (WIN.b - WIN.t) / (WIN.r - WIN.l)).abs() < 1e-3);
                prev = (w, dist, a as u16);
            }
            // Lands on the icon at 30 % of the window, invisible.
            let (s, a) = layout(Style::Windows, WIN, icon, 1.0, 1);
            assert!(prev.1 < 0.01 && (s[0].dst.r - s[0].dst.l - 0.3 * (WIN.r - WIN.l)).abs() < 0.01 && a == 0);
        }
        // Windows' « Fast » curve front-loads the motion: most of the way after a fifth of the time.
        assert!(bezier(WIN11_EASE, 0.2) > 0.6);
        assert_eq!(Style::Windows.ease(), Some(WIN11_EASE));
        assert_eq!(Style::Pop.ease(), None);
    }

    #[test]
    fn bezier_matches_css_and_is_monotonic() {
        // `ease` = cubic-bezier(0.25, 0.1, 0.25, 1) is 0.8024 at x = 0.5 (browser value).
        assert!((bezier((0.25, 0.1, 0.25, 1.0), 0.5) - 0.8024).abs() < 2e-3);
        for c in [PINCH, POUR, RESTORE_EASE, WIN11_EASE] {
            assert!(bezier(c, 0.0).abs() < 1e-4 && (bezier(c, 1.0) - 1.0).abs() < 1e-4);
            let v: Vec<f32> = (0..=100).map(|i| bezier(c, i as f32 / 100.0)).collect();
            assert!(v.windows(2).all(|w| w[1] >= w[0] - 1e-5), "{c:?} not monotonic");
        }
        // The pinch launches at once (ease-out): no dead first frames.
        assert!(bezier(PINCH, 0.05) > 0.15);
        // The pour starts gently (ease-in): no jolt where it joins the pinch.
        assert!(bezier(POUR, 0.05) < 0.02);
    }

    #[test]
    fn phases_overlap_with_no_pause() {
        // Between consecutive 1 % steps something always moves: the funnel never stalls mid-way.
        let mut prev = Shape::at(WIN, ICON_BELOW, 0.0);
        for k in 1..=100 {
            let s = Shape::at(WIN, ICON_BELOW, k as f32 / 100.0);
            let moved = (s.near - prev.near).abs() + (s.far - prev.far).abs() + 800.0 * (s.pinch(0.9) - prev.pinch(0.9)).abs();
            assert!(moved > 0.05, "stall at p = {k}%");
            prev = s;
        }
    }

    #[test]
    fn speed_presets_scale_every_style() {
        assert_eq!(speed_ms("fast"), 230);
        assert_eq!(speed_ms("normal"), 310);
        assert_eq!(speed_ms("smooth"), 410);
        assert_eq!(speed_ms("bogus"), 310);
    }

    #[test]
    fn styles_parse_with_genie_as_the_fallback() {
        assert_eq!(Style::parse("warp"), Style::Genie); // removed style: old settings fall back
        assert_eq!(Style::parse("none"), Style::Instant);
        assert_eq!(Style::parse("glide"), Style::Glide);
        assert_eq!(Style::parse("windows"), Style::Windows);
        assert_eq!(Style::parse("bogus"), Style::Genie);
    }

    #[test]
    fn the_minimize_slot_covers_the_caption_buttons_but_close() {
        let frame = RECT { left: 100, top: 50, right: 1100, bottom: 800 };
        // 100 %: the zone spans 916..1076 in the top 40 px.
        assert!(in_min_slot(frame, 980, 60, 1.0)); // Windows-sized minimize (962..1008)
        assert!(in_min_slot(frame, 1029, 54, 1.0)); // Riot Client minimize, 71 px from the right edge
        assert!(!in_min_slot(frame, 1090, 60, 1.0)); // close
        assert!(!in_min_slot(frame, 900, 60, 1.0)); // left of the buttons
        assert!(!in_min_slot(frame, 980, 95, 1.0)); // below the title bar
        // 150 %: the zone spans 824..1064 in the top 60 px.
        assert!(in_min_slot(frame, 900, 100, 1.5));
        assert!(!in_min_slot(frame, 1070, 60, 1.5));
        assert!(!in_min_slot(frame, 900, 111, 1.5));
    }

    #[test]
    fn the_edge_nearest_the_dock_pinches_first() {
        let s = strips(WIN, ICON_BELOW, 0.3, 32);
        let width = |x: &Strip| x.dst.r - x.dst.l;
        assert!(width(&s[31]) < width(&s[0]));
        let s = strips(WIN, ICON_ABOVE, 0.3, 32);
        let top = s.iter().min_by(|a, b| a.dst.t.total_cmp(&b.dst.t)).unwrap();
        let bottom = s.iter().max_by(|a, b| a.dst.b.total_cmp(&b.dst.b)).unwrap();
        assert!(width(top) < width(bottom));
        assert_eq!(opacity(0.0), 255);
        assert_eq!(opacity(1.0), 0);
    }

    #[test]
    fn strip_count_follows_the_refresh_rate() {
        assert_eq!(strips_for_period(1e6 / 60.0), 96);
        assert_eq!(strips_for_period(1e6 / 144.0), 82);
        assert_eq!(strips_for_period(1e6 / 240.0), 49);
        assert_eq!(strips_for_period(1e6 / 500.0), 40);
        // The densest count still tiles the window with no gaps at any progress.
        for p in [0.0, 0.35, 0.7, 1.0] {
            let s = strips(WIN, ICON_BELOW, p, 96);
            assert!(s.windows(2).all(|w| (w[0].dst.b - w[1].dst.t).abs() < 0.01), "gap at p={p}");
        }
    }

    #[test]
    fn strips_crowd_into_the_waist() {
        let height = |s: &Strip| s.v1 - s.v0;
        // Straight sides: an even split.
        let s = strips(WIN, ICON_BELOW, 0.0, 40);
        assert!(s.iter().all(|x| (height(x) - 1.0 / 40.0).abs() < 1e-3));
        // Mid-pour: the thinnest strips (the waist) are much thinner than the widest (straight sides),
        // the steps in width between neighbours are smaller than with an even split, and the
        // bands still tile the source in order.
        let s = strips(WIN, ICON_BELOW, 0.4, 40);
        let (lo, hi) = s.iter().fold((f32::MAX, 0.0f32), |(lo, hi), x| (lo.min(height(x)), hi.max(height(x))));
        assert!(hi > 2.0 * lo, "{lo} .. {hi}");
        assert!(s.windows(2).all(|w| w[0].v1 == w[1].v0 && w[0].v0 < w[0].v1));
        let step = |s: &[Strip]| s.windows(2).map(|w| ((w[0].dst.r - w[0].dst.l) - (w[1].dst.r - w[1].dst.l)).abs()).fold(0.0f32, f32::max);
        let even: Vec<Strip> = {
            // Same shape, even split, for comparison.
            let mut v = Vec::new();
            for k in 0..40 {
                let (a, b) = (k as f32 / 40.0, (k + 1) as f32 / 40.0);
                let one = strips(WIN, ICON_BELOW, 0.4, 4000);
                let pick = |x: f32| one.iter().find(|st| st.v0 <= x && x < st.v1).copied().unwrap_or(one[3999]);
                v.push(Strip { v0: a, v1: b, dst: pick(0.5 * (a + b)).dst });
            }
            v
        };
        assert!(step(&s) < step(&even), "crowded {} vs even {}", step(&s), step(&even));
    }

    /// Slow (4 s each way) genie on a throw-away window of this process, into a fake icon at the
    /// bottom centre of the primary screen. Run by hand and watch / screenshot:
    /// `cargo test --lib live_genie -- --ignored --nocapture`.
    unsafe extern "system" fn test_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
    }

    #[test]
    #[ignore = "draws on the real desktop"]
    fn live_genie() {
        use windows::Win32::Graphics::Gdi::{COLOR_HIGHLIGHT, HBRUSH};
        use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN, SW_MINIMIZE, SW_RESTORE, WS_OVERLAPPEDWINDOW, WS_VISIBLE, WINDOW_EX_STYLE};
        let pump = |ms: u64| {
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
        };
        unsafe {
            let instance = GetModuleHandleW(None).unwrap();
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(test_proc),
                hInstance: instance.into(),
                lpszClassName: w!("LucentGenieTest"),
                hbrBackground: HBRUSH((COLOR_HIGHLIGHT.0 + 1) as usize as *mut core::ffi::c_void),
                ..Default::default()
            });
            let (sw, sh) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
            let hwnd = CreateWindowExW(WINDOW_EX_STYLE(0), w!("LucentGenieTest"), w!("Genie test"), WS_OVERLAPPEDWINDOW | WS_VISIBLE, sw / 4, sh / 6, sw / 2, sh / 2, None, None, Some(instance.into()), None).unwrap();
            pump(800);
            let icon = RECT { left: sw / 2 - 24, top: sh - 60, right: sw / 2 + 24, bottom: sh - 12 };
            println!("GENIE minimize start");
            let o = Overlay::new(hwnd, visible_bounds(hwnd).unwrap(), Rf::from_rect(icon), Style::Genie).unwrap();
            o.frame(0.0);
            o.show();
            set_transitions(hwnd, false);
            let _ = ShowWindow(hwnd, SW_MINIMIZE);
            o.run(4000, false);
            set_transitions(hwnd, true);
            drop(o);
            assert!(IsIconic(hwnd).as_bool());
            pump(500);
            println!("GENIE restore start");
            let o = Overlay::new(hwnd, restored_bounds(hwnd).unwrap(), Rf::from_rect(icon), Style::Genie).unwrap();
            o.frame(1.0);
            o.show();
            o.run(4000, true);
            let freeze = Freeze::capture(&restored_bounds(hwnd).unwrap());
            drop(o);
            set_transitions(hwnd, false);
            let _ = ShowWindow(hwnd, SW_RESTORE);
            if let Some(f) = freeze {
                f.hold_and_fade(HOLD, FADE);
            }
            set_transitions(hwnd, true);
            pump(600);
            let _ = DestroyWindow(hwnd);
        }
    }
}
