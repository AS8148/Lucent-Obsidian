//! Live notification-area icons: what each app shows *now* (UniKey's V / E, a mail count, a mute state).
//!
//! Windows keeps no readable copy of a tray icon once it changed: `NotifyIconSettings\IconSnapshot` is the first
//! picture only. The icon travels in the `WM_COPYDATA` message `Shell_NotifyIcon` sends to the window of class
//! `Shell_TrayWnd`, so Lucent owns an invisible window of that class kept above Explorer's:
//! * every message is forwarded to Explorer's taskbar and its answer returned, so the Windows tray stays exact and
//!   takes over seamlessly the moment Lucent exits (the window dies with the process);
//! * the icon, its callback message and its version are noted on the way, which also gives real clicks and the app's
//!   own right-click menu (`click`).
//!
//! Safety: the window exists only while Lucent replaces the taskbar and Explorer's taskbar is there. Explorer gone
//! (crash, restart) = the window goes at the next tick, so a starting Explorer never finds a taskbar that is not its
//! own. Its thread does nothing else, and forwarding gives up on a hung Explorer.
//! Nothing is read from another process: the data is what the app itself sent.

use std::ffi::c_void;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, ChangeWindowMessageFilterEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, EnumWindows,
    FindWindowW, GetCursorPos, GetMessageW, GetWindowRect, HICON, HWND_TOPMOST, InSendMessage, IsWindow, MSG, MSGFLT_ALLOW, PostMessageW,
    RegisterClassW, RegisterWindowMessageW, SC_TASKLIST, SMTO_ABORTIFHUNG, SWP_NOACTIVATE, SendMessageTimeoutW, SendNotifyMessageW,
    SetTimer, SetWindowPos, WM_CLOSE, WM_COMMAND, WM_CONTEXTMENU, WM_COPYDATA, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSCOMMAND, WM_TIMER, WM_USER, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{BOOL, w};

use super::{apps_enum, from_wide, taskbar};
use crate::host::HostRef;

/// Back above Explorer's taskbar within this long when Windows raised it.
const TICK_MS: u32 = 250;
const FORWARD_TIMEOUT_MS: u32 = 3000;
const NOTIFY_MAGIC: u32 = 0x3475_3423;
const NIM_ADD: u32 = 0;
const NIM_MODIFY: u32 = 1;
const NIM_DELETE: u32 = 2;
const NIM_SETVERSION: u32 = 4;
const NIN_SELECT: u32 = WM_USER;

/// One `Shell_NotifyIcon` call. `None` = the call does not touch that field.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Notify {
    pub message: u32,
    pub hwnd: u32,
    pub uid: u32,
    pub guid: Option<[u8; 16]>,
    pub callback: Option<u32>,
    pub icon: Option<u32>,
    /// Live tooltip string (`szTip`, parsed when `NIF_TIP` is set).
    pub tip: Option<String>,
    pub hidden: Option<bool>,
    pub version: u32,
}

/// Snapshot of an active notification icon tracked in real time by `tray_host`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveIcon {
    pub id: String,
    pub exe: String,
    pub tip: Option<String>,
    pub png: Option<String>,
    pub hidden: bool,
    pub clickable: bool,
}

/// The `WM_COPYDATA` payload: magic, NIM_* message, then NOTIFYICONDATAW with 32-bit handles (same layout for 32 and
/// 64-bit apps). Any process can send one, so every field is bounds-checked.
pub fn parse(blob: &[u8]) -> Option<Notify> {
    let at = |offset: usize| blob.get(offset..offset + 4).and_then(|b| b.try_into().ok()).map(u32::from_le_bytes);
    if at(0)? != NOTIFY_MAGIC {
        return None;
    }
    let flags = at(20)?;
    let has = |flag: u32| flags & flag != 0;
    // Parse `szTip` (up to 128 UTF-16 code units at byte offsets 32..288) when `NIF_TIP` (0x04) is set.
    let tip = if has(0x04) {
        blob.get(32..288).map(|raw| {
            let units: Vec<u16> = raw.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            from_wide(&units).trim().to_string()
        })
    } else {
        None
    };
    Some(Notify {
        message: at(4)?,
        hwnd: at(12)?,
        uid: at(16)?,
        guid: has(0x20).then(|| blob.get(944..960).and_then(|b| b.try_into().ok())).flatten(),
        callback: has(0x01).then(|| at(24)).flatten(),
        icon: has(0x02).then(|| at(28)).flatten(),
        tip,
        // NIS_HIDDEN, when the mask covers it.
        hidden: if has(0x08) && at(292).unwrap_or(0) & 1 != 0 { at(288).map(|s| s & 1 != 0) } else { None },
        version: at(808).unwrap_or(0),
    })
}

struct Live {
    /// Names this icon among those of its app (`icon_id`).
    id: String,
    hwnd: isize,
    uid: u32,
    guid: Option<[u8; 16]>,
    pid: u32,
    exe: String,
    callback: u32,
    version: u32,
    hidden: bool,
    tip: Option<String>,
    png: Option<String>,
    changed: Instant,
}

impl Live {
    fn is(&self, n: &Notify) -> bool {
        match n.guid {
            Some(_) => self.guid == n.guid,
            None => self.hwnd == n.hwnd as isize && self.uid == n.uid,
        }
    }

}

/// The same from one run of the app to the next (no window handle, no version folder), so a pin on the bar still finds it.
/// A second copy of the app with the same icon number gets the next suffix.
fn icon_id(exe: &str, uid: u32, guid: Option<[u8; 16]>, taken: &[Live]) -> String {
    let base = match guid {
        Some(g) => format!("live:guid:{:032x}", u128::from_be_bytes(g)),
        None => format!("live:{}:{uid:x}", exe.rsplit('\\').next().unwrap_or(exe)),
    };
    let free = |id: &String| !taken.iter().any(|l| l.id == *id);
    std::iter::once(base.clone()).chain((2..).map(|n| format!("{base}:{n}"))).find(free).unwrap_or(base)
}

static LIVE: Lazy<Mutex<Vec<Live>>> = Lazy::new(|| Mutex::new(Vec::new()));
static APP: std::sync::OnceLock<HostRef> = std::sync::OnceLock::new();
static HOST: AtomicIsize = AtomicIsize::new(0);

/// `tray:icon:<lower-case exe path>` and `tray:icon:<stable id>`: the app changed its icon (a PNG data URL), or took it away (null).
fn announce_change(id: &str, exe: &str, png: Option<&str>) {
    if let Some(app) = APP.get() {
        app.emit(&format!("tray:icon:{exe}"), serde_json::json!(png));
        app.emit(&format!("tray:icon:{id}"), serde_json::json!(png));
    }
}

fn record(n: &Notify) {
    if n.message == NIM_DELETE {
        let removed = {
            let mut live = LIVE.lock();
            live.iter().position(|l| l.is(n)).map(|i| live.remove(i))
        };
        if let Some(l) = removed {
            announce_change(&l.id, &l.exe, None);
        }
        return;
    }
    if !matches!(n.message, NIM_ADD | NIM_MODIFY | NIM_SETVERSION) {
        return;
    }
    // The sender waits for our answer, so its icon is still valid here.
    let png = n
        .icon
        .filter(|h| *h != 0)
        .and_then(|h| apps_enum::native_icon_png(HICON(h as usize as *mut c_void)))
        .map(|bytes| format!("data:image/png;base64,{}", STANDARD.encode(bytes)));
    let known = LIVE.lock().iter().any(|l| l.is(n));
    // Looked up outside the lock: a new icon only.
    let owner = if known {
        None
    } else {
        let hwnd = HWND(n.hwnd as usize as *mut c_void);
        let pid = apps_enum::window_pid(hwnd);
        // An elevated app never hears `TaskbarCreated` from us: its first change is how it gets known.
        let Some(exe) = apps_enum::process_image_path(pid) else { return };
        Some((pid, exe.to_ascii_lowercase()))
    };
    let event = {
        let mut live = LIVE.lock();
        if let Some((pid, exe)) = owner {
            let id = icon_id(&exe, n.uid, n.guid, &live);
            live.push(Live {
                id,
                hwnd: n.hwnd as isize,
                uid: n.uid,
                guid: n.guid,
                pid,
                exe,
                callback: 0,
                version: 0,
                hidden: false,
                tip: None,
                png: None,
                changed: Instant::now(),
            });
        }
        let Some(l) = live.iter_mut().find(|l| l.is(n)) else { return };
        // An icon added again by GUID may come from a new window.
        if n.hwnd != 0 {
            l.hwnd = n.hwnd as isize;
        }
        if let Some(callback) = n.callback {
            l.callback = callback;
        }
        if n.message == NIM_SETVERSION {
            l.version = n.version;
        }
        if let Some(hidden) = n.hidden {
            l.hidden = hidden;
        }
        if let Some(tip) = &n.tip {
            l.tip = (!tip.is_empty()).then(|| tip.clone());
        }
        if png.is_some() && png != l.png {
            l.png = png;
            l.changed = Instant::now();
            Some((l.id.clone(), l.exe.clone(), l.png.clone()))
        } else {
            None
        }
    };
    if let Some((id, exe, png)) = event {
        announce_change(&id, &exe, png.as_deref());
    }
}

/// Snapshot all active notification icons registered through the tray host window.
pub fn live_icons() -> Vec<LiveIcon> {
    let live = LIVE.lock();
    live.iter()
        .map(|l| LiveIcon {
            id: l.id.clone(),
            exe: l.exe.clone(),
            tip: l.tip.clone(),
            png: l.png.clone(),
            hidden: l.hidden,
            clickable: l.callback != 0,
        })
        .collect()
}

/// Whether the live icon identified by `id` registered a callback message.
pub fn clickable_id(id: &str) -> bool {
    LIVE.lock().iter().find(|l| l.id == id && !l.hidden).is_some_and(|l| l.callback != 0)
}

/// The icon an app shows: the one it changed last when it has several.
fn with_icon<T>(exe_lower: &str, f: impl FnOnce(&Live) -> T) -> Option<T> {
    let live = LIVE.lock();
    live.iter().filter(|l| l.exe == exe_lower && !l.hidden).max_by_key(|l| l.changed).map(f)
}

/// Executables (lower case) that show a tray icon now, as the apps told the host.
pub fn shown_exes() -> Vec<String> {
    let mut out: Vec<String> = LIVE.lock().iter().filter(|l| !l.hidden).map(|l| l.exe.clone()).collect();
    out.sort();
    out.dedup();
    out
}

/// PNG data URL of the app's current tray icon.
pub fn icon_of(exe_lower: &str) -> Option<String> {
    with_icon(exe_lower, |l| l.png.clone()).flatten()
}

/// The app told us where its clicks go: `click` reaches its own handler.
pub fn clickable(exe_lower: &str) -> bool {
    with_icon(exe_lower, |l| l.callback != 0).unwrap_or(false)
}

/// When the app last changed its icon: the answer of an app that shows no window (UniKey switching V / E).
pub fn changed_at(exe_lower: &str) -> Option<Instant> {
    with_icon(exe_lower, |l| l.changed)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Click {
    Left,
    Double,
    Right,
}

/// (wParam, lParam) of each callback message Explorer would send for `click`, per NOTIFYICON_VERSION.
pub fn click_params(version: u32, uid: u32, click: Click, x: i32, y: i32) -> Vec<(usize, isize)> {
    let mut messages = match click {
        Click::Left => vec![WM_LBUTTONDOWN, WM_LBUTTONUP],
        // The second press of a double click: the first one was already sent as `Left`.
        Click::Double => vec![WM_LBUTTONDBLCLK, WM_LBUTTONUP],
        Click::Right => vec![WM_RBUTTONDOWN, WM_RBUTTONUP],
    };
    if version >= 3 {
        match click {
            Click::Left => messages.push(NIN_SELECT),
            Click::Right => messages.push(WM_CONTEXTMENU),
            Click::Double => {}
        }
    }
    messages
        .into_iter()
        .map(|m| {
            if version >= 4 {
                (((y as u16 as usize) << 16) | x as u16 as usize, (((uid as u16 as u32) << 16) | m) as isize)
            } else {
                (uid as usize, m as isize)
            }
        })
        .collect()
}

/// Shared helper forwarding mouse/context messages to an icon's owner HWND at the cursor.
fn send_click(hwnd: isize, pid: u32, callback: u32, version: u32, uid: u32, click: Click) -> bool {
    if callback == 0 {
        return false;
    }
    let target = HWND(hwnd as *mut c_void);
    let mut cursor = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut cursor);
        // The click on the dock was ours: pass the right to come to the front (a menu that cannot never closes).
        let _ = AllowSetForegroundWindow(pid);
    }
    click_params(version, uid, click, cursor.x, cursor.y)
        .into_iter()
        .all(|(w, l)| unsafe { PostMessageW(Some(target), callback, WPARAM(w), LPARAM(l)) }.is_ok())
}

/// Click a specific live icon by its stable `tray_host` ID.
pub fn click_by_id(id: &str, click: Click) -> bool {
    let found = {
        let live = LIVE.lock();
        live.iter().find(|l| l.id == id && !l.hidden).map(|l| (l.hwnd, l.pid, l.callback, l.version, l.uid))
    };
    let Some((hwnd, pid, callback, version, uid)) = found else { return false };
    send_click(hwnd, pid, callback, version, uid, click)
}

/// Click the app's icon as the taskbar would, at the cursor. False when it is unknown or Windows refused the message.
pub fn click(exe_lower: &str, click: Click) -> bool {
    let Some((hwnd, pid, callback, version, uid)) = with_icon(exe_lower, |l| (l.hwnd, l.pid, l.callback, l.version, l.uid)) else { return false };
    send_click(hwnd, pid, callback, version, uid, click)
}

/// Hand a message to Explorer's taskbar and return its answer (0 when it is gone or hung).
fn forward(msg: u32, wparam: WPARAM, lparam: LPARAM) -> isize {
    let Some(real) = taskbar::primary() else { return 0 };
    let mut answer = 0usize;
    unsafe {
        SendMessageTimeoutW(real, msg, wparam, lparam, SMTO_ABORTIFHUNG, FORWARD_TIMEOUT_MS, Some(&mut answer));
    }
    answer as isize
}

fn on_copy_data(wparam: WPARAM, lparam: LPARAM) -> isize {
    let mut answer = forward(WM_COPYDATA, wparam, lparam);
    // Windows marshals the structure and its buffer into this process for the duration of the message.
    let Some(data) = (unsafe { (lparam.0 as *const COPYDATASTRUCT).as_ref() }) else { return answer };
    // 1 = Shell_NotifyIcon; 0 (app bars) and 3 (icon position) are Explorer's alone.
    if data.dwData != 1 || data.lpData.is_null() {
        return answer;
    }
    let blob = unsafe { std::slice::from_raw_parts(data.lpData as *const u8, data.cbData as usize) };
    let Some(n) = parse(blob) else { return answer };
    if n.message == NIM_ADD && answer == 0 {
        // Explorer already has the icon of an app that adds it again on our `TaskbarCreated`: update it instead, so the
        // app is not told that its icon failed.
        let mut again = blob.to_vec();
        again[4..8].copy_from_slice(&NIM_MODIFY.to_le_bytes());
        let copy = COPYDATASTRUCT { dwData: 1, cbData: again.len() as u32, lpData: again.as_mut_ptr() as *mut c_void };
        answer = forward(WM_COPYDATA, wparam, LPARAM(&copy as *const COPYDATASTRUCT as isize));
    }
    record(&n);
    answer
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_COPYDATA => LRESULT(on_copy_data(wparam, lparam)),
        // Asked to close with the app (taskkill): the sentinel answers, this window lives as long as its thread.
        WM_CLOSE => LRESULT(0),
        // Commands programs send to "the taskbar" (Show desktop, Run…, open Start). Registered messages (0xC000+) are
        // broadcasts Explorer gets on its own.
        _ if matches!(msg, WM_COMMAND | WM_USER..0xC000) || (msg == WM_SYSCOMMAND && wparam.0 as u32 & 0xFFF0 == SC_TASKLIST) => {
            if unsafe { InSendMessage() }.as_bool() {
                return LRESULT(forward(msg, wparam, lparam));
            }
            if let Some(real) = taskbar::primary() {
                let _ = unsafe { PostMessageW(Some(real), msg, wparam, lparam) };
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Ask every app to add its tray icon again (what Explorer does when it restarts), so the icons that were already
/// there reach us. Explorer and Lucent are left out.
fn ask_for_icons(real: HWND) {
    struct Ctx {
        msg: u32,
        skip: [u32; 2],
    }
    unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &*(lparam.0 as *const Ctx) };
        if !ctx.skip.contains(&apps_enum::window_pid(hwnd)) {
            let _ = unsafe { SendNotifyMessageW(hwnd, ctx.msg, WPARAM(0), LPARAM(0)) };
        }
        BOOL(1)
    }
    unsafe {
        let ctx = Ctx { msg: RegisterWindowMessageW(w!("TaskbarCreated")), skip: [std::process::id(), apps_enum::window_pid(real)] };
        let _ = EnumWindows(Some(cb), LPARAM(&ctx as *const Ctx as isize));
    }
}

/// When each process may be asked (again) (`ask_again`).
static ASK_AT: Lazy<Mutex<std::collections::HashMap<u32, Instant>>> = Lazy::new(|| Mutex::new(std::collections::HashMap::new()));

/// Left alone this long first: a program that is still starting adds its icon by itself, and « the taskbar is new »
/// in the middle of that can break its start.
const ASK_AFTER: Duration = Duration::from_secs(15);
const ASK_EVERY: Duration = Duration::from_secs(60);

/// The processes to ask now.
fn due(ask_at: &mut std::collections::HashMap<u32, Instant>, pids: &std::collections::HashSet<u32>, now: Instant) -> Vec<u32> {
    // Forgotten a while after their last turn: the process ended or got its icon.
    ask_at.retain(|_, at| now.duration_since(*at) < 5 * ASK_EVERY);
    pids.iter()
        .copied()
        .filter(|pid| {
            let at = ask_at.entry(*pid).or_insert(now + ASK_AFTER);
            let due = now >= *at;
            if due {
                *at = now + ASK_EVERY;
            }
            due
        })
        .collect()
}

/// A running app whose icon the host never heard (it missed the first ask): its own windows are asked again, at most
/// once a minute per process, so its right-click menu becomes reachable.
pub fn ask_again(pids: &std::collections::HashSet<u32>) {
    if HOST.load(Ordering::SeqCst) == 0 || pids.is_empty() {
        return;
    }
    let due = due(&mut ASK_AT.lock(), pids, Instant::now());
    if due.is_empty() {
        return;
    }
    struct Ctx {
        msg: u32,
        pids: Vec<u32>,
    }
    unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &*(lparam.0 as *const Ctx) };
        if ctx.pids.contains(&apps_enum::window_pid(hwnd)) {
            let _ = unsafe { SendNotifyMessageW(hwnd, ctx.msg, WPARAM(0), LPARAM(0)) };
        }
        BOOL(1)
    }
    unsafe {
        let ctx = Ctx { msg: RegisterWindowMessageW(w!("TaskbarCreated")), pids: due };
        let _ = EnumWindows(Some(cb), LPARAM(&ctx as *const Ctx as isize));
    }
}

fn create_host(real: HWND) {
    let rect = rect_of(real);
    let made = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            w!("Shell_TrayWnd"),
            w!("Lucent tray host"),
            WS_POPUP,
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
            None,
            None,
            GetModuleHandleW(None).ok().map(Into::into),
            None,
        )
    };
    match made {
        Ok(hwnd) => {
            unsafe {
                // Lucent running as administrator still hears ordinary apps.
                let _ = ChangeWindowMessageFilterEx(hwnd, WM_COPYDATA, MSGFLT_ALLOW, None);
            }
            HOST.store(hwnd.0 as isize, Ordering::SeqCst);
            raise(hwnd, real);
            ask_for_icons(real);
        }
        Err(err) => eprintln!("[lucent] could not create the tray host: {err}"),
    }
}

fn rect_of(hwnd: HWND) -> RECT {
    let mut r = RECT::default();
    unsafe {
        let _ = GetWindowRect(hwnd, &mut r);
    }
    r
}

/// Above Explorer's taskbar, at its place: apps that line a flyout up with "the taskbar" still get the right spot.
fn raise(host: HWND, real: HWND) {
    let r = rect_of(real);
    unsafe {
        let _ = SetWindowPos(host, Some(HWND_TOPMOST), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOACTIVATE);
    }
}

/// Appbar calls running now: `tick` leaves the windows in this order until they are done.
static BYPASS: AtomicU32 = AtomicU32::new(0);

/// Temporarily place the tray host below Explorer's `Shell_TrayWnd` so `SHAppBarMessage` inside this process
/// reaches Explorer directly instead of hitting our own `Shell_TrayWnd` proxy.
pub(crate) fn bypass_for_shell<T>(f: impl FnOnce() -> T) -> T {
    use windows::Win32::UI::WindowsAndMessaging::{HWND_BOTTOM, SWP_NOMOVE, SWP_NOSIZE};
    BYPASS.fetch_add(1, Ordering::SeqCst);
    let host = HWND(HOST.load(Ordering::SeqCst) as *mut c_void);
    let real = taskbar::primary();
    let lowered = if !host.is_invalid() && unsafe { IsWindow(Some(host)) }.as_bool() {
        if let Some(real) = real {
            unsafe {
                let _ = SetWindowPos(host, Some(real), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                // Behind a taskbar that is not topmost, a topmost host can still be found first.
                if FindWindowW(w!("Shell_TrayWnd"), None).ok() == Some(host) {
                    let _ = SetWindowPos(host, Some(HWND_BOTTOM), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                }
            }
            true
        } else {
            false
        }
    } else {
        false
    };
    let out = f();
    // Not while the taskbar is being given back: Explorer's own stays in front then.
    if BYPASS.fetch_sub(1, Ordering::SeqCst) == 1 && lowered && taskbar::replaced() {
        if let Some(real) = real {
            raise(host, real);
        }
    }
    out
}

fn tick() {
    let host = HWND(HOST.load(Ordering::SeqCst) as *mut c_void);
    let alive = !host.is_invalid() && unsafe { IsWindow(Some(host)) }.as_bool();
    let real = taskbar::primary().filter(|_| taskbar::replaced());
    match real {
        Some(real) if !alive => create_host(real),
        Some(real) => {
            // Not in the middle of an appbar call (`bypass_for_shell`), which needs Explorer's window first.
            if BYPASS.load(Ordering::SeqCst) == 0 && !super::dock::gaming() && unsafe { FindWindowW(w!("Shell_TrayWnd"), None) }.ok() != Some(host) {
                raise(host, real);
            }
            // Apps that died without removing their icon.
            let gone: Vec<(String, String)> = {
                let mut live = LIVE.lock();
                let dead = |l: &Live| !unsafe { IsWindow(Some(HWND(l.hwnd as *mut c_void))) }.as_bool();
                let gone = live.iter().filter(|l| dead(l)).map(|l| (l.id.clone(), l.exe.clone())).collect();
                live.retain(|l| !dead(l));
                gone
            };
            for (id, exe) in gone {
                announce_change(&id, &exe, None);
            }
        }
        None if alive => {
            unsafe {
                let _ = DestroyWindow(host);
            }
            HOST.store(0, Ordering::SeqCst);
            LIVE.lock().clear();
        }
        None => {}
    }
}

/// Start the host thread. Called once; the window itself comes and goes with the taskbar (`tick`).
pub fn start(app: HostRef) {
    let _ = APP.set(app);
    let spawned = std::thread::Builder::new().name("lucent-tray-host".into()).spawn(|| unsafe {
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
            lpszClassName: w!("Shell_TrayWnd"),
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 {
            eprintln!("[lucent] could not register the tray host class");
            return;
        }
        tick();
        SetTimer(None, 0, TICK_MS, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_TIMER && msg.hwnd.is_invalid() {
                tick();
            } else {
                DispatchMessageW(&msg);
            }
        }
    });
    if let Err(err) = spawned {
        eprintln!("[lucent] could not start the tray host: {err}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::WM_APP;

    #[test]
    fn a_starting_program_is_not_asked_for_its_icon() {
        let (mut at, pids, t0) = (Default::default(), [7].into(), Instant::now());
        let mut asked = |s: u64| due(&mut at, &pids, t0 + Duration::from_secs(s)) == [7];
        assert_eq!([0, 5, 14, 15, 20, 74, 75].map(|s| asked(s)), [false, false, false, true, false, false, true]);
    }

    fn blob(message: u32, flags: u32) -> Vec<u8> {
        let mut b = vec![0u8; 964];
        let mut put = |at: usize, v: u32| b[at..at + 4].copy_from_slice(&v.to_le_bytes());
        put(0, NOTIFY_MAGIC);
        put(4, message);
        put(8, 956);
        put(12, 0x1234);
        put(16, 7);
        put(20, flags);
        put(24, WM_APP + 1);
        put(28, 0xABCD);
        put(288, 1);
        put(292, 1);
        put(808, 4);
        b[944..960].copy_from_slice(&[9; 16]);
        b
    }

    #[test]
    fn notify_messages_parse_only_the_fields_they_set() {
        let all = parse(&blob(NIM_ADD, 0x2B)).unwrap();
        assert_eq!((all.message, all.hwnd, all.uid), (NIM_ADD, 0x1234, 7));
        assert_eq!((all.callback, all.icon, all.hidden, all.guid), (Some(WM_APP + 1), Some(0xABCD), Some(true), Some([9; 16])));
        // UniKey switching V / E: only the icon (and its tooltip) change; the callback known so far must stay.
        let icon = parse(&blob(NIM_MODIFY, 0x06)).unwrap();
        assert_eq!((icon.callback, icon.icon, icon.hidden, icon.guid), (None, Some(0xABCD), None, None));
        assert_eq!(parse(&blob(NIM_SETVERSION, 0)).unwrap().version, 4);
        // Short or foreign payloads are refused, never read past their end.
        assert!(parse(&[]).is_none());
        assert!(parse(&blob(NIM_ADD, 0x2B)[..18]).is_none());
        assert_eq!(parse(&blob(NIM_ADD, 0x2B)[..100]).unwrap().guid, None);
        assert!(parse(&[0; 964]).is_none());
    }

    #[test]
    fn notify_tooltip_and_multi_icon_ids_work() {
        let mut b = blob(NIM_ADD, 0x04 | 0x01);
        for (i, ch) in "Discord - Online\0".encode_utf16().enumerate() {
            b[32 + i * 2..32 + i * 2 + 2].copy_from_slice(&ch.to_le_bytes());
        }
        let n = parse(&b).unwrap();
        assert_eq!(n.tip.as_deref(), Some("Discord - Online"));

        let app = r"c:\x\app-1.2\app.exe";
        let first = Live {
            id: icon_id(app, 1, None, &[]),
            hwnd: 0x100,
            uid: 1,
            guid: None,
            pid: 42,
            exe: app.into(),
            callback: 0x8001,
            version: 4,
            hidden: false,
            tip: n.tip.clone(),
            png: None,
            changed: Instant::now(),
        };
        assert_eq!(first.id, "live:app.exe:1", "no window handle, no version folder");
        let live = [first];
        assert_eq!(icon_id(app, 2, None, &live), "live:app.exe:2", "its second icon");
        assert_eq!(icon_id(app, 1, None, &live), "live:app.exe:1:2", "a second copy of the app");
        assert_eq!(icon_id(app, 1, Some([0xAB; 16]), &live), format!("live:guid:{}", "ab".repeat(16)));
    }

    #[test]
    fn clicks_follow_the_icon_version() {
        // Version 0 (UniKey, WinForms): wParam = icon id, lParam = the mouse message.
        assert_eq!(click_params(0, 7, Click::Left, 10, 20), vec![(7, 0x201), (7, 0x202)]);
        assert_eq!(click_params(0, 7, Click::Double, 10, 20), vec![(7, 0x203), (7, 0x202)]);
        assert_eq!(click_params(0, 7, Click::Right, 10, 20), vec![(7, 0x204), (7, 0x205)]);
        assert_eq!(click_params(3, 7, Click::Right, 10, 20).last(), Some(&(7, 0x7B)));
        // Version 4: cursor in wParam (negative x on a left screen), icon id in lParam's high word.
        assert_eq!(click_params(4, 7, Click::Left, -5, 20).last(), Some(&((20 << 16) | 0xFFFB, (7 << 16) | 0x400)));
    }
}
