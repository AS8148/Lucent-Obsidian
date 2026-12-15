//! The visibility watcher, one thread for every dock: lucent-core's foreground-only fullscreen rule (`should_hide_for`,
//! woken at once by the sentinel's EVENT_SYSTEM_FOREGROUND hook, 150 ms fallback poll) and its auto-hide state machine
//! (`AutoHide`, 35 ms polls near a dock or mid-slide, 100 ms otherwise), plus monitor hot-plug detection. It only
//! decides; the event loop shows, hides and slides the windows.

use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use lucent_core::win32::dock::{
    AUTO_HIDE_IDLE_POLL, AUTO_HIDE_MARGIN, AUTO_HIDE_POLL, AutoHide, AutoHideEffect, AutoHideSample, DockEdge, EdgeDwell, ForegroundInfo, SHELL_CLASSES, StaleHold, at_reveal_edge,
    d3d_fullscreen, foreground_info, in_edge_gap, near_any, should_hide_for,
};
use parking_lot::Mutex;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR};
use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GWL_EXSTYLE, GetForegroundWindow, GetWindowLongPtrW, IsIconic, IsWindowVisible, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT};
use windows::core::BOOL;
use winit::event_loop::EventLoopProxy;

fn buttons_down() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
    unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) < 0 || GetAsyncKeyState(VK_RBUTTON.0 as i32) < 0 }
}

const FULLSCREEN_POLL: Duration = Duration::from_millis(150);
const MONITOR_POLL: Duration = Duration::from_millis(500);
/// Cursor polls stay fast within this many physical px of a dock (as the Tauri watcher's `POLL_NEAR_PX`).
const NEAR_PX: i32 = 240;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// Dock `index` is behind a fullscreen app on its monitor (true) or not any more.
    Fullscreen(usize, bool),
    AutoHide(usize, AutoHideEffect),
    /// Whatever keeps dock `index` open was left behind (`StaleHold`): close it.
    ReleaseHolds(usize),
    /// Monitors were added, removed or moved, or a work area changed. True when a screen itself changed (not just its
    /// work area).
    Monitors(bool),
    /// Every 500 ms (taskbar re-hide).
    Tick,
    /// A maximized or fullscreen app window is in front on dock `index`'s screen (the adaptive bar stretches).
    Maximized(usize, bool),
    /// « Mode jeu »: a game is in front (every dock steps back, Lucent goes quiet) or not any more.
    Game(bool),
}

/// What the watcher knows of one dock (screen physical px), kept current by the event loop.
#[derive(Debug, Clone, Default)]
pub struct Dock {
    pub monitor: RECT,
    pub window: RECT,
    /// The capsule, an open menu, the preview card: what counts as "near the dock".
    pub rects: Vec<RECT>,
    pub scale: f64,
    /// Something open keeps it on screen.
    pub hold: bool,
    /// The event loop showed it itself (Win key): the watcher's auto-hide starts again from « shown ».
    pub revealed: bool,
    /// The dock window (kept above Windows' auto-hide taskbar).
    pub hwnd: isize,
    /// Its own edge when it differs per screen; `None` = the shared one.
    pub edge: Option<DockEdge>,
}

impl Dock {
    fn touches_reveal_edge(&self, cursor: POINT, edge: DockEdge) -> bool {
        let span = if edge.vertical() { (self.window.top, self.window.bottom) } else { (self.window.left, self.window.right) };
        at_reveal_edge(cursor, self.monitor, span, edge)
    }
}

#[derive(Default)]
struct State {
    generation: u64,
    docks: Vec<Dock>,
    auto_hide: bool,
    hide_on_fullscreen: bool,
    hide_on_maximized: bool,
    game_mode: bool,
    edge: Option<DockEdge>,
    /// « Seulement sur le bureau »: an app window in front slides the dock away like auto-hide.
    desktop_only: bool,
    /// Over a fullscreen app, the cursor resting at the docked edge brings the dock back until it leaves.
    fullscreen_reveal: bool,
    keep_others: bool,
    adaptive_split_stretch: bool,
}

/// What `set_docks` needs besides the docks.
#[derive(Debug, Clone, Copy)]
pub struct Rules {
    pub auto_hide: bool,
    pub hide_on_fullscreen: bool,
    pub hide_on_maximized: bool,
    /// « Mode jeu »: a game in front (even windowed) hides the dock on its screen.
    pub game_mode: bool,
    pub edge: DockEdge,
    pub desktop_only: bool,
    pub fullscreen_reveal: bool,
    /// Only the screen a game or fullscreen app covers loses its dock, and for as long as it is covered.
    pub keep_others: bool,
    /// Keep the adaptive bar stretched when snapped split-screen windows fill the monitor.
    pub adaptive_split_stretch: bool,
}

#[derive(Clone)]
pub struct Watch {
    state: Arc<Mutex<State>>,
    poke: Sender<()>,
}

impl Watch {
    /// A new set of docks (start, monitor change): the per-dock state starts over.
    pub fn set_docks(&self, docks: Vec<Dock>, r: Rules) {
        let mut s = self.state.lock();
        s.generation += 1;
        (s.docks, s.auto_hide, s.hide_on_fullscreen, s.edge, s.desktop_only, s.fullscreen_reveal, s.game_mode, s.keep_others) = (docks, r.auto_hide, r.hide_on_fullscreen, Some(r.edge), r.desktop_only, r.fullscreen_reveal, r.game_mode, r.keep_others);
        s.hide_on_maximized = r.hide_on_maximized;
        s.adaptive_split_stretch = r.adaptive_split_stretch;
        drop(s);
        self.poke();
    }

    pub fn update(&self, index: usize, f: impl FnOnce(&mut Dock)) {
        if let Some(d) = self.state.lock().docks.get_mut(index) {
            f(d);
        }
    }

    /// Foreground changed: check now.
    pub fn poke(&self) {
        let _ = self.poke.send(());
    }
}

pub fn start<E: From<Event> + Send + 'static + std::fmt::Debug>(proxy: EventLoopProxy<E>) -> Watch {
    let (poke, rx) = mpsc::channel();
    let watch = Watch { state: Arc::new(Mutex::new(State::default())), poke };
    let state = watch.state.clone();
    let _ = std::thread::Builder::new().name("lucent-watch".into()).spawn(move || run(state, rx, proxy));
    watch
}

struct PerDock {
    full: bool,
    /// The window that covers this screen (`keep_others`), 0 when none.
    cover: isize,
    maximized: bool,
    auto: AutoHide,
    /// Shown over a fullscreen app by the edge (`fullscreen_reveal`).
    peek: bool,
    dwell: EdgeDwell,
    stale: StaleHold,
}

/// « Seulement sur le bureau » (Lucent 2.1.5 `desktop_in_front`): the desktop, a shell surface (Start, Alt+Tab, the
/// tray) or Lucent itself is in front.
pub fn desktop_in_front(fg: Option<&ForegroundInfo>) -> bool {
    fg.is_none_or(|fg| fg.own_process || SHELL_CLASSES.contains(&fg.class.as_str()))
}

/// The adaptive bar's trigger: an app window in front on this screen, maximized or covering it.
pub fn maximized_on(fg: Option<&ForegroundInfo>, monitor: RECT) -> bool {
    fg.is_some_and(|fg| {
        let covers = fg.rect.left <= fg.monitor.left && fg.rect.top <= fg.monitor.top && fg.rect.right >= fg.monitor.right && fg.rect.bottom >= fg.monitor.bottom;
        !desktop_in_front(Some(fg)) && fg.monitor == monitor && (fg.zoomed || covers)
    })
}

/// Visible, uncloaked app windows on `monitor` filling the screen in Windows Snap (e.g. left/right split).
fn any_snapped_on(monitor: RECT) -> bool {
    struct Ctx {
        monitor: RECT,
        rects: Vec<RECT>,
    }
    unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lparam.0 as *mut Ctx) };
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
                return BOOL(1);
            }
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
            if ex & (WS_EX_TOOLWINDOW.0 | WS_EX_TRANSPARENT.0) != 0 {
                return BOOL(1);
            }
            let mut cloaked = 0u32;
            let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut _, std::mem::size_of::<u32>() as u32);
            if cloaked != 0 {
                return BOOL(1);
            }
        }
        if let Some(info) = foreground_info(hwnd) {
            if !desktop_in_front(Some(&info)) && !info.wallpaper && info.monitor == ctx.monitor {
                ctx.rects.push(info.rect);
            }
        }
        BOOL(1)
    }
    let mut ctx = Ctx { monitor, rects: Vec::new() };
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut ctx as *mut Ctx as isize));
    }
    covers_split(&ctx.rects, monitor)
}

/// True when 2+ snapped windows together cover at least 85% of `monitor` (e.g. left/right or 3/4-way Snap).
fn covers_split(rects: &[RECT], monitor: RECT) -> bool {
    let mw = (monitor.right - monitor.left) as i64;
    let mh = (monitor.bottom - monitor.top) as i64;
    if mw <= 0 || mh <= 0 || rects.len() < 2 {
        return false;
    }
    let min_h = (mh * 40) / 100;
    let clipped: Vec<RECT> = rects
        .iter()
        .filter_map(|r| {
            let l = r.left.max(monitor.left);
            let t = r.top.max(monitor.top);
            let right = r.right.min(monitor.right);
            let b = r.bottom.min(monitor.bottom);
            (right > l && (b - t) as i64 >= min_h).then_some(RECT { left: l, top: t, right, bottom: b })
        })
        .collect();
    if clipped.len() < 2 {
        return false;
    }
    let mut xs: Vec<i32> = clipped.iter().flat_map(|r| [r.left, r.right]).collect();
    xs.sort_unstable();
    xs.dedup();
    let mut covered: i64 = 0;
    for w in xs.windows(2) {
        let (x0, x1) = (w[0], w[1]);
        let mut ys: Vec<(i32, i32)> = clipped.iter().filter(|r| r.left <= x0 && r.right >= x1).map(|r| (r.top, r.bottom)).collect();
        if ys.is_empty() {
            continue;
        }
        ys.sort_unstable();
        let (mut cur_t, mut cur_b) = ys[0];
        let mut y_span: i64 = 0;
        for (t, b) in ys.into_iter().skip(1) {
            if t <= cur_b {
                cur_b = cur_b.max(b);
            } else {
                y_span += (cur_b - cur_t) as i64;
                (cur_t, cur_b) = (t, b);
            }
        }
        y_span += (cur_b - cur_t) as i64;
        covered += (x1 - x0) as i64 * y_span;
    }
    covered * 100 >= mw * mh * 85
}
/// `keep_others`: focus is on another screen (or the desktop, whose window spans them all), so whatever covered this
/// one may still do so.
fn elsewhere(fg: Option<&ForegroundInfo>, monitor: RECT) -> bool {
    fg.is_none_or(|f| f.monitor != monitor || matches!(f.class.as_str(), "Progman" | "WorkerW"))
}

/// Window `hwnd` still covers `monitor`.
fn still_covers(hwnd: isize, monitor: RECT) -> bool {
    let h = windows::Win32::Foundation::HWND(hwnd as *mut _);
    (unsafe { IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool() }) && should_hide_for(foreground_info(h).as_ref(), monitor, true)
}

fn run<E: From<Event> + std::fmt::Debug>(state: Arc<Mutex<State>>, poke: Receiver<()>, proxy: EventLoopProxy<E>) {
    let send = |e: Event| proxy.send_event(e.into()).is_ok();
    let (mut generation, mut per): (u64, Vec<PerDock>) = (u64::MAX, Vec::new());
    let mut monitors = monitor_rects();
    let mut last_tick = Instant::now();
    let mut was_gaming = false;
    loop {
        let (docks, auto_hide, hide_full, hide_max, edge, desktop_only, reveal, game_mode, keep_others, adaptive_split_stretch) = {
            let mut s = state.lock();
            if s.generation != generation {
                generation = s.generation;
                per = s.docks.iter().map(|_| PerDock { full: false, cover: 0, maximized: false, auto: AutoHide::default(), peek: false, dwell: EdgeDwell::default(), stale: StaleHold::default() }).collect();
            }
            for (d, st) in s.docks.iter_mut().zip(per.iter_mut()) {
                if std::mem::take(&mut d.revealed) {
                    st.auto = AutoHide::default();
                }
            }
            (s.docks.clone(), s.auto_hide, s.hide_on_fullscreen, s.hide_on_maximized, s.edge.unwrap_or(DockEdge::Bottom), s.desktop_only, s.fullscreen_reveal, s.game_mode, s.keep_others, s.adaptive_split_stretch)
        };
        let now = Instant::now();
        let front = unsafe { GetForegroundWindow() };
        let fg = foreground_info(front);
        // SHQueryUserNotificationState only when a fullscreen hide is possible at all.
        let d3d = hide_full && fg.is_some() && d3d_fullscreen();
        let cursor = crate::overlay::cursor().map(|(x, y)| POINT { x, y });
        // An app window in front: a desktop-only dock slides away (the edge still brings it back).
        let app_in_front = desktop_only && !desktop_in_front(fg.as_ref());
        // Genie lock: the dock stays put while a window pours into it or back out (its icon is the target).
        let genie = lucent_core::win32::genie::busy();
        let mut fast = false;
        // « Mode jeu »: a game in front steps every dock back, on every screen, even in a window.
        let gaming = game_mode && fg.as_ref().is_some_and(|f| f.game && !f.own_process);
        if gaming != was_gaming {
            was_gaming = gaming;
            if !send(Event::Game(gaming)) {
                return;
            }
        }
        for (i, (d, st)) in docks.iter().zip(per.iter_mut()).enumerate() {
            let edge = d.edge.unwrap_or(edge);
            let maximized = maximized_on(fg.as_ref(), d.monitor)
                || (adaptive_split_stretch && !desktop_in_front(fg.as_ref()) && fg.as_ref().is_some_and(|f| f.monitor == d.monitor) && any_snapped_on(d.monitor));
            let fullscreen = should_hide_for(fg.as_ref(), d.monitor, d3d);
            let mut full = (hide_full && fullscreen) || (hide_max && maximized);
            full |= gaming && (!keep_others || fg.as_ref().is_some_and(|f| f.monitor == d.monitor));
            if keep_others && docks.len() > 1 {
                if full {
                    st.cover = front.0 as isize;
                } else if st.cover != 0 && elsewhere(fg.as_ref(), d.monitor) && still_covers(st.cover, d.monitor) {
                    full = true;
                } else {
                    st.cover = 0;
                }
            } else {
                st.cover = 0;
            }
            // Over a fullscreen app: a still cursor at the docked edge (no button down) shows the dock until the cursor
            // leaves it, then it hides again. Always in « Mode jeu »: with the Windows taskbar hidden too, a game in a
            // window otherwise left no taskbar at all (reported: « gamemode hides my taskbar and i cant get it back »). Not
            // over a fullscreen game: aiming low brought the bar up mid-game (#73).
            // No edge reveal over games any more (2026-12-13: nobody used it, and it brought the bar up mid-game).
            if full && reveal {
                if let Some(c) = cursor {
                    let margin = (AUTO_HIDE_MARGIN * d.scale).round() as i32;
                    let at_edge = d.touches_reveal_edge(c, edge);
                    if st.peek {
                        st.peek = at_edge || near_any(c, &d.rects, margin) || in_edge_gap(c, &d.rects, d.monitor, edge);
                    } else {
                        st.peek = st.dwell.step(at_edge, buttons_down(), c, now);
                    }
                    fast |= at_edge || st.peek;
                }
                full = !st.peek;
            } else {
                st.peek = false;
                st.dwell.reset();
            }
            // Never behind a fullscreen app: only a dock on screen is put back over the taskbar.
            if !full && d.hwnd != 0 && crate::overlay::keep_above_taskbar(windows::Win32::Foundation::HWND(d.hwnd as *mut _), d.window) {
                eprintln!("lucent-obsidian: dock {i} put back over the Windows taskbar");
            }
            if maximized != st.maximized {
                st.maximized = maximized;
                if !send(Event::Maximized(i, maximized)) {
                    return;
                }
            }
            if full != st.full {
                st.full = full;
                if full {
                    st.auto.settle();
                }
                if !send(Event::Fullscreen(i, full)) {
                    return;
                }
            }
            // Edge hover never reveals over a fullscreen app (aim flicks).
            let hides = auto_hide || app_in_front;
            // A menu, card or drag left open with the pointer away, no button down and another app in front.
            let margin = (AUTO_HIDE_MARGIN * d.scale).round() as i32;
            let left_open = (hides || full) && d.hold && !genie && !buttons_down() && fg.as_ref().is_none_or(|f| !f.own_process) && cursor.is_some_and(|c| !near_any(c, &d.rects, margin));
            if st.stale.step(left_open, now) && !send(Event::ReleaseHolds(i)) {
                return;
            }
            if full || !hides {
                if !hides && st.auto.is_hidden() {
                    st.auto = AutoHide::default();
                    if !send(Event::AutoHide(i, AutoHideEffect::Reveal)) {
                        return;
                    }
                }
                continue;
            }
            let Some(c) = cursor else { continue };
            let sample = AutoHideSample {
                away: !d.rects.is_empty() && !near_any(c, &d.rects, margin) && !in_edge_gap(c, &d.rects, d.monitor, edge),
                at_edge: d.touches_reveal_edge(c, edge),
                hold: d.hold || genie,
            };
            if let Some(effect) = st.auto.step(true, sample, now) {
                if !send(Event::AutoHide(i, effect)) {
                    return;
                }
            }
            fast |= st.auto.is_leaving() || near_any(c, &[d.window], NEAR_PX);
        }
        if now.duration_since(last_tick) >= MONITOR_POLL {
            last_tick = now;
            let fresh = monitor_rects();
            if fresh != monitors {
                let screens = fresh.len() != monitors.len() || fresh.iter().zip(&monitors).any(|(a, b)| (a.0, a.1, a.2, a.3) != (b.0, b.1, b.2, b.3));
                monitors = fresh;
                if !send(Event::Monitors(screens)) {
                    return;
                }
            }
            if !send(Event::Tick) {
                return;
            }
        }
        let wait = if fast { AUTO_HIDE_POLL } else if !auto_hide && !desktop_only { FULLSCREEN_POLL } else { AUTO_HIDE_IDLE_POLL };
        match poke.recv_timeout(wait) {
            Err(RecvTimeoutError::Disconnected) => return,
            _ => while poke.try_recv().is_ok() {},
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fg(class: &str, rect: RECT, zoomed: bool) -> ForegroundInfo {
        let monitor = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        ForegroundInfo { class: class.into(), own_process: false, zoomed, has_caption: true, has_thick_frame: true, rect, monitor, game: false, wallpaper: false }
    }

    #[test]
    fn the_reveal_zone_follows_each_monitor_edge() {
        let monitor = RECT { left: 1920, top: -150, right: 3520, bottom: 750 };
        let side = RECT { left: 1920, top: -100, right: 2550, bottom: 710 };
        let horizontal = RECT { left: 1960, top: 440, right: 3490, bottom: 750 };
        for (edge, window, cursor, outside_span) in [
            (DockEdge::Left, side, POINT { x: 1920, y: 300 }, POINT { x: 1920, y: -130 }),
            (DockEdge::Right, RECT { left: 2890, right: 3520, ..side }, POINT { x: 3519, y: 300 }, POINT { x: 3519, y: -130 }),
            (DockEdge::Top, RECT { top: -150, bottom: 160, ..horizontal }, POINT { x: 2800, y: -150 }, POINT { x: 1930, y: -150 }),
            (DockEdge::Bottom, horizontal, POINT { x: 2800, y: 749 }, POINT { x: 1930, y: 749 }),
        ] {
            let dock = Dock { monitor, window, ..Dock::default() };
            assert!(dock.touches_reveal_edge(cursor, edge), "{edge:?}");
            assert!(!dock.touches_reveal_edge(outside_span, edge), "{edge:?}");
            assert!(!dock.touches_reveal_edge(POINT { x: 1919, y: 300 }, edge), "{edge:?}");
        }
    }

    #[test]
    fn desktop_only_and_the_adaptive_bar_read_the_foreground() {
        let mon = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        let small = RECT { left: 100, top: 100, right: 900, bottom: 700 };
        assert!(desktop_in_front(None));
        assert!(desktop_in_front(Some(&fg("Progman", mon, false))));
        assert!(!desktop_in_front(Some(&fg("Chrome_WidgetWin_1", small, false))));
        assert!(!maximized_on(Some(&fg("Chrome_WidgetWin_1", small, false)), mon));
        assert!(maximized_on(Some(&fg("Chrome_WidgetWin_1", small, true)), mon));
        assert!(maximized_on(Some(&fg("Chrome_WidgetWin_1", mon, false)), mon));
        assert!(!maximized_on(Some(&fg("WorkerW", mon, false)), mon), "the wallpaper never stretches the bar");
        let other = RECT { left: 1920, top: 0, right: 3840, bottom: 1080 };
        assert!(!maximized_on(Some(&fg("Chrome_WidgetWin_1", small, true)), other));
        // A covered screen is let go only once something on that screen comes to the front.
        assert!(elsewhere(Some(&fg("Chrome_WidgetWin_1", small, false)), other));
        assert!(elsewhere(Some(&fg("WorkerW", mon, false)), mon) && elsewhere(None, mon));
        assert!(!elsewhere(Some(&fg("Chrome_WidgetWin_1", small, false)), mon));
    }
    #[test]
    fn split_screen_windows_count_as_maximized_coverage() {
        let mon = RECT { left: 0, top: 0, right: 2560, bottom: 1440 };
        let left = RECT { left: 0, top: 0, right: 1280, bottom: 1382 };
        let right = RECT { left: 1280, top: 0, right: 2560, bottom: 1382 };
        assert!(!covers_split(&[left], mon));
        assert!(covers_split(&[left, right], mon));
        // Two small floating windows do not trigger stretch.
        let s1 = RECT { left: 100, top: 100, right: 700, bottom: 800 };
        let s2 = RECT { left: 800, top: 100, right: 1400, bottom: 800 };
        assert!(!covers_split(&[s1, s2], mon));
    }
}

/// Every monitor's rect and work area, in enumeration order: a change means a hot-plug, a move, a resolution change,
/// or the taskbar / appbars settling on the new size a little after it (a game that switched to 4:3 and back): the
/// docks are placed again on the final work area, not on the one Windows reported mid-change.
fn monitor_rects() -> Vec<(i32, i32, i32, i32, i32, i32, i32, i32)> {
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITORINFO};
    type Out = Vec<(i32, i32, i32, i32, i32, i32, i32, i32)>;
    unsafe extern "system" fn each(m: HMONITOR, _: HDC, r: *mut RECT, data: LPARAM) -> BOOL {
        let out = unsafe { &mut *(data.0 as *mut Out) };
        let r = unsafe { *r };
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let w = if unsafe { GetMonitorInfoW(m, &mut info) }.as_bool() { info.rcWork } else { r };
        out.push((r.left, r.top, r.right, r.bottom, w.left, w.top, w.right, w.bottom));
        BOOL(1)
    }
    let mut out: Out = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut out as *mut _ as isize));
    }
    out
}
