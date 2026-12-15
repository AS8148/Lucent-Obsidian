//! « Réserver l'espace » (`windowOverlap: "reserve"`): the dock's band at its screen edge is taken off the work area
//! (`rcWork`) through shell appbars, so maximized and snapped windows stop above the dock instead of going under it.
//!
//! Safety, as for the taskbar (see taskbar.rs):
//! * A band is the bar plus its offset (`window_manager::reserved_thickness`, at most 120 logical px), never the
//!   dock window's popover space, and only while the dock stays on screen (no auto-hide).
//! * Every appbar is removed by `release_all`, called from `taskbar::restore` (every exit path, the emergency hotkey,
//!   session end, panics). It is lock-free: the registered windows sit in atomics.
//! * Their handles are mirrored to `%APPDATA%\lucent\appbars.json`; the guardian removes them after a hard kill
//!   (Explorer keeps a dead appbar's band otherwise), and so does the next launch.
//!
//! One appbar per docked monitor, each a 1x1 click-through window owned by the sentinel thread (an appbar needs a
//! window whose thread pumps messages for the shell's ABN_POSCHANGED). Other threads only post the wanted bands.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

use once_cell::sync::Lazy;
use parking_lot::Mutex;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{ABE_BOTTOM, ABE_LEFT, ABE_RIGHT, ABE_TOP, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, ABN_POSCHANGED, APPBARDATA, SHAppBarMessage};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, LWA_ALPHA, RegisterClassW, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOZORDER, SetLayeredWindowAttributes,
    SetWindowPos, ShowWindow, WM_APP, WM_CLOSE, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::w;

use super::dock::{DockEdge, MonitorRect};

/// The shell's notifications for our appbars (ABN_*), as `uCallbackMessage`.
const WM_APPBAR_NOTIFY: u32 = WM_APP + 0x31;
/// Monitors with a reserved band, at most.
const MAX_BANDS: usize = 8;

/// The band one docked monitor reserves, physical px.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Band {
    pub monitor: RECT,
    /// ABE_BOTTOM / ABE_TOP / ABE_LEFT / ABE_RIGHT.
    pub edge: u32,
    pub thickness: i32,
}

impl Band {
    /// `logical` px at `edge` of `monitor`, scaled to its DPI.
    pub fn new(monitor: MonitorRect, edge: DockEdge, logical: f64, scale: f64) -> Band {
        let monitor = RECT { left: monitor.x, top: monitor.y, right: monitor.x + monitor.width as i32, bottom: monitor.y + monitor.height as i32 };
        let edge = match edge {
            DockEdge::Bottom => ABE_BOTTOM,
            DockEdge::Top => ABE_TOP,
            DockEdge::Left => ABE_LEFT,
            DockEdge::Right => ABE_RIGHT,
        };
        Band { monitor, edge, thickness: (logical * scale).round().max(0.0) as i32 }
    }

    /// What we ask the shell for: the band flush with the monitor's edge.
    fn proposed(&self) -> RECT {
        let (m, t) = (self.monitor, self.thickness);
        match self.edge {
            ABE_BOTTOM => RECT { top: m.bottom - t, ..m },
            ABE_TOP => RECT { bottom: m.top + t, ..m },
            ABE_LEFT => RECT { right: m.left + t, ..m },
            _ => RECT { left: m.right - t, ..m },
        }
    }
}

/// The rect to set once ABM_QUERYPOS moved the proposed band clear of other appbars on that edge (`allowed`, a visible
/// Windows taskbar): still measured from the monitor's own edge, where the dock sits, so windows stop at the dock and not
/// one dock height above the taskbar. A taskbar thicker than the dock leaves nothing to reserve (empty band).
pub fn band_rect(band: &Band, allowed: RECT) -> RECT {
    let (m, t) = (band.monitor, band.thickness);
    match band.edge {
        ABE_BOTTOM => RECT { top: (m.bottom - t).min(allowed.bottom), ..allowed },
        ABE_TOP => RECT { bottom: (m.top + t).max(allowed.top), ..allowed },
        ABE_LEFT => RECT { right: (m.left + t).max(allowed.left), ..allowed },
        _ => RECT { left: (m.right - t).min(allowed.right), ..allowed },
    }
}

/// Bands wanted by the last layout (any thread writes, the sentinel thread applies).
static DESIRED: Lazy<Mutex<Vec<Band>>> = Lazy::new(|| Mutex::new(Vec::new()));
/// Window of each slot whose appbar the shell knows, 0 = none. Atomics so `release_all` never waits on a lock.
static REGISTERED: [AtomicIsize; MAX_BANDS] = [const { AtomicIsize::new(0) }; MAX_BANDS];
static CLASS_READY: AtomicBool = AtomicBool::new(false);

/// Sentinel-thread state: each slot's window and the rect last set for it.
struct Slot {
    hwnd: HWND,
    applied: Option<RECT>,
}

thread_local! {
    static SLOTS: RefCell<Vec<Slot>> = const { RefCell::new(Vec::new()) };
}

/// Ask for these bands (none = give the whole screen back). Applied on the sentinel thread.
pub fn set_bands(bands: Vec<Band>) {
    let bands = if super::taskbar::quitting() { Vec::new() } else { bands.into_iter().take(MAX_BANDS).collect() };
    {
        let mut desired = DESIRED.lock();
        if *desired == bands {
            return;
        }
        *desired = bands;
    }
    super::sentinel::post_appbar_sync();
}

/// Explorer restarted: it forgot every appbar. Register them again.
pub fn explorer_restarted() {
    for slot in &REGISTERED {
        slot.store(0, Ordering::SeqCst);
    }
    super::sentinel::post_appbar_sync();
}

fn appbar_data(hwnd: HWND) -> APPBARDATA {
    APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, hWnd: hwnd, ..Default::default() }
}

fn remove(hwnd: isize) {
    let mut abd = appbar_data(HWND(hwnd as *mut core::ffi::c_void));
    super::tray_host::bypass_for_shell(|| unsafe {
        SHAppBarMessage(ABM_REMOVE, &mut abd);
    });
}

/// Some band reserves screen space right now (« Réserver l'espace »).
pub fn reserving() -> bool {
    REGISTERED.iter().any(|s| s.load(Ordering::SeqCst) != 0)
}

/// Give the whole screen back now (every exit path, via `taskbar::restore`). Lock-free and idempotent.
pub fn release_all() {
    // Forget what was asked too, or the same bands asked again later were taken as already applied and nothing was
    // reserved any more (« the reserve space settings loose it's function »). Never waits: this runs in the panic hook.
    if let Some(mut d) = DESIRED.try_lock() {
        d.clear();
    }
    let mut any = false;
    for slot in &REGISTERED {
        let hwnd = slot.swap(0, Ordering::SeqCst);
        if hwnd != 0 {
            remove(hwnd);
            any = true;
        }
    }
    if any {
        clear_persisted();
    }
}

/// Guardian / next launch: remove the appbars a killed Lucent left behind.
pub fn repair_from_persisted() {
    let Some(path) = state_file() else { return };
    let Ok(text) = std::fs::read_to_string(&path) else { return };
    for hwnd in serde_json::from_str::<Vec<isize>>(&text).unwrap_or_default() {
        remove(hwnd);
    }
    let _ = std::fs::remove_file(path);
}

fn state_file() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|appdata| PathBuf::from(appdata).join("lucent").join("appbars.json"))
}

fn persist() {
    let live: Vec<isize> = REGISTERED.iter().map(|s| s.load(Ordering::SeqCst)).filter(|h| *h != 0).collect();
    if live.is_empty() {
        return clear_persisted();
    }
    if let (Some(path), Ok(json)) = (state_file(), serde_json::to_string(&live)) {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, json);
    }
}

fn clear_persisted() {
    if let Some(path) = state_file() {
        let _ = std::fs::remove_file(path);
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        // Another appbar (the Windows taskbar) moved: check ours on the next turn of the loop, never from inside a
        // shell call that is dispatching this message to us.
        WM_APPBAR_NOTIFY => {
            if wparam.0 as u32 == ABN_POSCHANGED {
                super::sentinel::post_appbar_sync();
            }
            LRESULT(0)
        }
        // A graceful `taskkill` closes every window: the sentinel quits the app, this one just stays until then.
        WM_CLOSE => LRESULT(0),
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// A 1x1, fully transparent, click-through window that is never activated: the shell's handle for one appbar.
fn create_window() -> Option<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None).ok()?;
        let class = w!("LucentAppBarWindow");
        if !CLASS_READY.swap(true, Ordering::SeqCst) {
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(wnd_proc), hInstance: instance.into(), lpszClassName: class, ..Default::default() });
        }
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE,
            class,
            w!("lucent appbar"),
            WS_POPUP,
            -32000,
            -32000,
            1,
            1,
            None,
            None,
            Some(instance.into()),
            None,
        )
        .ok()?;
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 0, LWA_ALPHA);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        Some(hwnd)
    }
}

fn work_area_reserves(band: &Band, rect: RECT) -> bool {
    let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    let monitor = unsafe { MonitorFromRect(&band.monitor, MONITOR_DEFAULTTONEAREST) };
    if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        return true;
    }
    let w = info.rcWork;
    match band.edge {
        ABE_BOTTOM => w.bottom <= rect.top,
        ABE_TOP => w.top >= rect.bottom,
        ABE_LEFT => w.left >= rect.right,
        _ => w.right <= rect.left,
    }
}

/// Re-sync if Explorer dropped any reserved work-area band (e.g. after the taskbar switches to ABS_AUTOHIDE).
pub fn verify_reserved() {
    if super::taskbar::quitting() {
        return;
    }
    let desired = DESIRED.lock();
    if desired.is_empty() {
        return;
    }
    let missing = desired.iter().any(|band| !work_area_reserves(band, band.proposed()));
    drop(desired);
    if missing {
        super::sentinel::post_appbar_sync();
    }
}

/// Sentinel thread only: register / move / remove appbars until they match the wanted bands. Each rect is set only when
/// it changes (or Explorer dropped the work-area reservation), so a re-check is cheap and loop-free.
pub(crate) fn sync() {
    let desired = DESIRED.lock().clone();
    let mut changed = false;
    let icons = std::cell::OnceCell::new();
    SLOTS.with(|slots| {
        let mut slots = slots.borrow_mut();
        while slots.len() < desired.len() {
            let Some(hwnd) = create_window() else { break };
            slots.push(Slot { hwnd, applied: None });
        }
        for (i, slot) in slots.iter_mut().enumerate() {
            let Some(band) = desired.get(i) else {
                let hwnd = REGISTERED[i].swap(0, Ordering::SeqCst);
                if hwnd != 0 {
                    icons.get_or_init(super::desktop_icons::snapshot);
                    remove(hwnd);
                    changed = true;
                }
                slot.applied = None;
                continue;
            };
            let proposed = band.proposed();
            // Position on the target monitor *before* ABM_NEW / ABM_QUERYPOS / ABM_SETPOS: the shell looks up
            // an appbar's monitor from its window, and create_window starts off-screen at (-32000, -32000).
            unsafe {
                let _ = SetWindowPos(
                    slot.hwnd,
                    None,
                    proposed.left,
                    proposed.top,
                    (proposed.right - proposed.left).max(1),
                    (proposed.bottom - proposed.top).max(1),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            let mut abd = appbar_data(slot.hwnd);
            let mut rect = proposed;
            super::tray_host::bypass_for_shell(|| {
                if REGISTERED[i].load(Ordering::SeqCst) == 0 {
                    abd.uCallbackMessage = WM_APPBAR_NOTIFY;
                    unsafe {
                        SHAppBarMessage(ABM_NEW, &mut abd);
                    }
                    REGISTERED[i].store(slot.hwnd.0 as isize, Ordering::SeqCst);
                    slot.applied = None;
                }
                abd.uEdge = band.edge;
                abd.rc = proposed;
                unsafe {
                    SHAppBarMessage(ABM_QUERYPOS, &mut abd);
                }
                rect = band_rect(band, abd.rc);
                if (rect.right <= rect.left || rect.bottom <= rect.top) && !work_area_reserves(band, proposed) {
                    rect = proposed;
                }
            });
            if slot.applied == Some(rect) && work_area_reserves(band, rect) {
                continue;
            }
            icons.get_or_init(super::desktop_icons::snapshot);
            abd.rc = rect;
            super::tray_host::bypass_for_shell(|| unsafe {
                SHAppBarMessage(ABM_SETPOS, &mut abd);
                if !work_area_reserves(band, rect) {
                    SHAppBarMessage(ABM_REMOVE, &mut abd);
                    abd.uCallbackMessage = WM_APPBAR_NOTIFY;
                    SHAppBarMessage(ABM_NEW, &mut abd);
                    abd.uEdge = band.edge;
                    abd.rc = rect;
                    SHAppBarMessage(ABM_SETPOS, &mut abd);
                }
            });
            unsafe {
                let _ = SetWindowPos(
                    slot.hwnd,
                    None,
                    rect.left,
                    rect.top,
                    (rect.right - rect.left).max(1),
                    (rect.bottom - rect.top).max(1),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            slot.applied = Some(rect);
            changed = true;
        }
    });
    if changed {
        persist();
        // A smaller work area re-flows the desktop icons (« mes raccourcis se mélangent »): put them back.
        if let Some(Some(icons)) = icons.into_inner() {
            let _ = std::thread::Builder::new().name("lucent-icons-settle".into()).spawn(move || icons.settle(&[250, 800, 2000]));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const QHD: MonitorRect = MonitorRect { x: 0, y: 0, width: 2560, height: 1440 };

    #[test]
    fn a_band_is_measured_from_the_monitor_edge_at_its_dpi() {
        let b = Band::new(QHD, DockEdge::Bottom, 58.0, 1.0);
        assert_eq!(b.proposed(), RECT { left: 0, top: 1382, right: 2560, bottom: 1440 });
        let second = MonitorRect { x: -2560, y: 0, width: 2560, height: 1440 };
        let t = Band::new(second, DockEdge::Top, 58.0, 1.5);
        assert_eq!(t.proposed(), RECT { left: -2560, top: 0, right: 0, bottom: 87 });
        let l = Band::new(QHD, DockEdge::Left, 70.0, 1.0);
        assert_eq!(l.proposed(), RECT { left: 0, top: 0, right: 70, bottom: 1440 });
    }

    #[test]
    fn alone_on_its_edge_the_band_is_what_was_proposed() {
        let b = Band::new(QHD, DockEdge::Bottom, 58.0, 1.0);
        assert_eq!(band_rect(&b, b.proposed()), b.proposed());
        let r = Band::new(QHD, DockEdge::Right, 70.0, 1.0);
        assert_eq!(band_rect(&r, r.proposed()), RECT { left: 2490, top: 0, right: 2560, bottom: 1440 });
    }

    #[test]
    fn a_visible_taskbar_below_shrinks_the_band_to_the_part_above_it() {
        let b = Band::new(QHD, DockEdge::Bottom, 58.0, 1.0);
        // The shell lifted the proposed band above a 48 px taskbar.
        let allowed = RECT { left: 0, top: 1334, right: 2560, bottom: 1392 };
        assert_eq!(band_rect(&b, allowed), RECT { left: 0, top: 1382, right: 2560, bottom: 1392 }, "windows stop at the dock's top");
        // A taskbar thicker than the dock already keeps windows above it: nothing left to reserve.
        let tall = RECT { left: 0, top: 1310, right: 2560, bottom: 1368 };
        let rect = band_rect(&b, tall);
        assert_eq!(rect.bottom - rect.top, 0);
    }
}
