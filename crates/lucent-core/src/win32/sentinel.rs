//! Hidden top-level "sentinel" window running its own message loop.
//!
//! It owns everything that must react even when the webviews are wedged:
//! * global emergency hotkey Ctrl+Alt+Shift+R (RegisterHotKey)
//! * WM_QUERYENDSESSION / WM_ENDSESSION (logoff / shutdown) -> restore taskbar
//! * "TaskbarCreated" broadcast (Explorer restart) -> re-apply taskbar mode
//! * EVENT_SYSTEM_FOREGROUND WinEvent hook -> last external foreground window
//! * opt-in Alt+Space search hotkey (`searchHotkey`), registered and released on this thread
//! * the work-area appbars of « Réserver l'espace » (appbar.rs), which need a thread that pumps messages

use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU8, AtomicU32, AtomicU64, Ordering};

use once_cell::sync::OnceCell;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey, UnregisterHotKey, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, EVENT_OBJECT_LOCATIONCHANGE,
    EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART,
    EVENT_SYSTEM_MOVESIZEEND, GetForegroundWindow, GetMessageW, IsZoomed, MSG, RegisterClassW,
    RegisterWindowMessageW, TranslateMessage, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
    WM_ENDSESSION, WM_HOTKEY, WM_QUERYENDSESSION, WNDCLASSW, WM_CLOSE, WS_EX_TOOLWINDOW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TRANSPARENT, WS_POPUP, LWA_ALPHA,
    SetLayeredWindowAttributes, ShowWindow, SW_SHOWNOACTIVATE, DestroyWindow, PostThreadMessageW,
    WM_QUIT, WM_DEVICECHANGE, DEVICE_NOTIFY_WINDOW_HANDLE, PBT_POWERSETTINGCHANGE,
    WM_POWERBROADCAST, PostMessageW, SendMessageTimeoutW, SMTO_ABORTIFHUNG, WM_APP,
};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Power::{POWERBROADCAST_SETTING, RegisterPowerSettingNotification, UnregisterPowerSettingNotification};

use super::brightness;

/// `dbt.h`: a device (here a volume, broadcast to every top-level window) arrived / was removed.
const DBT_DEVICEARRIVAL: u32 = 0x8000;
const DBT_DEVICEREMOVECOMPLETE: u32 = 0x8004;
use windows::core::w;

use super::taskbar;

pub const HOTKEY_RESTORE_ID: i32 = 0x4C42; // "LB"
pub const HOTKEY_SEARCH_ID: i32 = 0x4C53; // "LS"
pub const HOTKEY_REPORT_ID: i32 = 0x4C52; // "LR"
/// Apply the wanted appbars (`appbar::sync`) on this thread.
const WM_APP_APPBARS: u32 = WM_APP + 0x30;
/// Register (wParam 1) or release (0) Alt+Space on this thread: a hotkey belongs to the thread of its window.
const WM_APP_SEARCH_HOTKEY: u32 = WM_APP + 0x32;

#[derive(Debug, Clone, Copy)]
pub enum SentinelEvent {
    EmergencyRestore,
    SessionEnding,
    /// WM_CLOSE (e.g. a graceful `taskkill`): restore and quit the whole app.
    CloseRequested,
    TaskbarRecreated,
    /// The screens changed (WM_DISPLAYCHANGE) or the session came back to this PC after Remote Desktop or a lock: the
    /// docks are placed again and their bands registered again.
    DisplayReturned,
    /// A volume arrived or left (WM_DEVICECHANGE): the USB widget re-lists its drives.
    DevicesChanged,
    /// The laptop panel's brightness changed outside Lucent (Fn keys, Windows' slider), in percent.
    BrightnessChanged(u32),
    ForegroundChanged(isize),
    /// The foreground window maximized, unmaximized, minimized, or finished moving/resizing.
    WindowStateChanged,
    /// Alt+Space (`searchHotkey`): open Lucent search.
    SearchHotkey,
    /// Ctrl+Alt+Shift+B: snapshot Lucent's state, then open the bug report.
    BugReportHotkey,
    /// The PC woke from sleep or hibernation.
    Resumed,
}

type Callback = Box<dyn Fn(SentinelEvent) + Send + Sync>;

static CALLBACK: OnceCell<Callback> = OnceCell::new();
static TASKBAR_CREATED_MSG: AtomicU32 = AtomicU32::new(0);
/// Sentinel thread id (0 = not running), for `stop`.
static THREAD_ID: AtomicU32 = AtomicU32::new(0);
/// The sentinel window (0 = not running yet), for messages from other threads.
static HWND_SENTINEL: AtomicIsize = AtomicIsize::new(0);
/// `searchHotkey` as last set, applied by the sentinel once it runs.
static SEARCH_WANTED: AtomicBool = AtomicBool::new(false);
/// 0 off, 1 registered, 2 another program holds Alt+Space (PowerToys Run, a launcher).
static SEARCH_STATE: AtomicU8 = AtomicU8::new(0);

/// Let the sentinel thread apply the wanted appbars (no-op until it runs; it syncs once at start).
pub fn post_appbar_sync() {
    let hwnd = HWND_SENTINEL.load(Ordering::SeqCst);
    if hwnd != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(hwnd as *mut core::ffi::c_void)), WM_APP_APPBARS, WPARAM(0), LPARAM(0));
        }
    }
}

/// Register or release Alt+Space now (waits up to a second for the sentinel thread). See `search_hotkey_status`.
pub fn set_search_hotkey(on: bool) {
    SEARCH_WANTED.store(on, Ordering::SeqCst);
    let hwnd = HWND_SENTINEL.load(Ordering::SeqCst);
    if hwnd != 0 {
        unsafe {
            let _ = SendMessageTimeoutW(HWND(hwnd as *mut core::ffi::c_void), WM_APP_SEARCH_HOTKEY, WPARAM(on as usize), LPARAM(0), SMTO_ABORTIFHUNG, 1000, None);
        }
    }
}

/// "off" | "on" | "taken" (another program registered Alt+Space first).
pub fn search_hotkey_status() -> &'static str {
    match SEARCH_STATE.load(Ordering::SeqCst) {
        1 => "on",
        2 => "taken",
        _ => "off",
    }
}

/// Sentinel thread: (re-)register Alt+Space, or release it. NOREPEAT: holding the keys opens search once.
fn apply_search_hotkey(hwnd: HWND, on: bool) {
    unsafe {
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_SEARCH_ID);
    }
    let state = match on {
        false => 0,
        true if unsafe { RegisterHotKey(Some(hwnd), HOTKEY_SEARCH_ID, MOD_ALT | MOD_NOREPEAT, VK_SPACE.0 as u32) }.is_ok() => 1,
        true => 2,
    };
    SEARCH_STATE.store(state, Ordering::SeqCst);
}

/// Last foreground window that does not belong to lucent.
pub fn last_external_foreground() -> isize {
    super::last_external_foreground()
}

fn dispatch(event: SentinelEvent) {
    if let Some(cb) = CALLBACK.get() {
        cb(event);
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_HOTKEY if wparam.0 as i32 == HOTKEY_RESTORE_ID => {
            taskbar::restore();
            dispatch(SentinelEvent::EmergencyRestore);
            LRESULT(0)
        }
        WM_HOTKEY if wparam.0 as i32 == HOTKEY_REPORT_ID => {
            dispatch(SentinelEvent::BugReportHotkey);
            LRESULT(0)
        }
        WM_HOTKEY if wparam.0 as i32 == HOTKEY_SEARCH_ID => {
            dispatch(SentinelEvent::SearchHotkey);
            LRESULT(0)
        }
        WM_APP_APPBARS => {
            super::appbar::sync();
            LRESULT(0)
        }
        WM_APP_SEARCH_HOTKEY => {
            apply_search_hotkey(hwnd, wparam.0 != 0);
            LRESULT(0)
        }
        WM_QUERYENDSESSION => {
            taskbar::restore();
            dispatch(SentinelEvent::SessionEnding);
            LRESULT(1)
        }
        WM_ENDSESSION => {
            taskbar::restore();
            LRESULT(0)
        }
        WM_DEVICECHANGE if matches!(wparam.0 as u32, DBT_DEVICEARRIVAL | DBT_DEVICEREMOVECOMPLETE) => {
            dispatch(SentinelEvent::DevicesChanged);
            LRESULT(1)
        }
        // PBT_APMRESUMEAUTOMATIC (0x12): every wake, with or without a user at the keyboard.
        WM_POWERBROADCAST if wparam.0 as u32 == 0x12 => {
            dispatch(SentinelEvent::Resumed);
            LRESULT(1)
        }
        WM_POWERBROADCAST if wparam.0 as u32 == PBT_POWERSETTINGCHANGE && lparam.0 != 0 => {
            let setting = unsafe { &*(lparam.0 as *const POWERBROADCAST_SETTING) };
            if setting.PowerSetting == brightness::VIDEO_CURRENT_BRIGHTNESS && setting.DataLength >= 4 {
                let value = unsafe { std::ptr::read_unaligned(setting.Data.as_ptr() as *const u32) };
                dispatch(SentinelEvent::BrightnessChanged(value.min(100)));
            }
            LRESULT(1)
        }
        // WM_DISPLAYCHANGE, and WM_WTSSESSION_CHANGE for console connect (1), remote connect (3) and unlock (8).
        0x007E => {
            dispatch(SentinelEvent::DisplayReturned);
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        0x02B1 if matches!(wparam.0, 1 | 3 | 8) => {
            dispatch(SentinelEvent::DisplayReturned);
            LRESULT(0)
        }
        WM_CLOSE => {
            taskbar::restore();
            dispatch(SentinelEvent::CloseRequested);
            LRESULT(0)
        }
        _ => {
            let created = TASKBAR_CREATED_MSG.load(Ordering::SeqCst);
            if created != 0 && msg == created {
                dispatch(SentinelEvent::TaskbarRecreated);
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    }
}

unsafe extern "system" fn foreground_hook(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    // OBJID_WINDOW == 0; WINEVENT_SKIPOWNPROCESS already filters lucent's own windows.
    if id_object == 0 && !hwnd.is_invalid() {
        super::set_last_external_foreground(hwnd.0 as isize);
        dispatch(SentinelEvent::ForegroundChanged(hwnd.0 as isize));
    }
}

/// Wakes the dock watcher right away on maximize / restore / minimize / snap without polling lag.
unsafe extern "system" fn window_state_hook(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    time: u32,
) {
    static LAST_HWND: AtomicIsize = AtomicIsize::new(0);
    static LAST_ZOOMED: AtomicBool = AtomicBool::new(false);
    static LAST_POKE_MS: AtomicU64 = AtomicU64::new(0);

    if id_object != 0 || id_child != 0 || hwnd.is_invalid() {
        return;
    }
    if event == EVENT_OBJECT_LOCATIONCHANGE {
        if hwnd != unsafe { GetForegroundWindow() } {
            return;
        }
        let raw = hwnd.0 as isize;
        let zoomed = unsafe { IsZoomed(hwnd).as_bool() };
        let prev_hwnd = LAST_HWND.swap(raw, Ordering::Relaxed);
        let prev_zoomed = LAST_ZOOMED.swap(zoomed, Ordering::Relaxed);
        let state_flipped = prev_hwnd != raw || prev_zoomed != zoomed;
        let now_ms = u64::from(time);
        let prev_ms = LAST_POKE_MS.load(Ordering::Relaxed);
        if !state_flipped && now_ms.wrapping_sub(prev_ms) < 50 {
            return;
        }
        LAST_POKE_MS.store(now_ms, Ordering::Relaxed);
    }
    dispatch(SentinelEvent::WindowStateChanged);
}

/// End the sentinel's message loop (app exit). Restoration never depends on it: every exit path
/// restores the taskbar itself.
pub fn stop() {
    let tid = THREAD_ID.swap(0, Ordering::SeqCst);
    if tid != 0 {
        unsafe {
            let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
}

/// Spawn the sentinel thread. If the hotkey is already owned by another program the failure is
/// logged and the rest of the sentinel (session-end + Explorer restart handling) still runs.
pub fn start(callback: Callback) {
    let _ = CALLBACK.set(callback);
    if let Err(err) = std::thread::Builder::new()
        .name("lucent-sentinel".into())
        .spawn(|| unsafe {
            let instance = GetModuleHandleW(None).unwrap_or_default();
            let class_name = w!("LucentSentinelWindow");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wnd_proc),
                hInstance: instance.into(),
                lpszClassName: class_name,
                ..Default::default()
            };
            RegisterClassW(&wc);
            TASKBAR_CREATED_MSG.store(RegisterWindowMessageW(w!("TaskbarCreated")), Ordering::SeqCst);

            // A real top-level window: HWND_MESSAGE windows do not receive WM_QUERYENDSESSION or
            // broadcast messages such as TaskbarCreated. It is *visible* (1x1, fully transparent,
            // off-screen, click-through, never activated) so a graceful `taskkill` still has a
            // window to send WM_CLOSE to while the dock and toast are hidden behind a fullscreen app.
            let hwnd = match CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE,
                class_name,
                w!("lucent sentinel"),
                WS_POPUP,
                -32000,
                -32000,
                1,
                1,
                None,
                None,
                Some(instance.into()),
                None,
            ) {
                Ok(h) => h,
                Err(err) => {
                    eprintln!("[lucent] sentinel window creation failed: {err}");
                    return;
                }
            };

            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 0, LWA_ALPHA);
            // Remote Desktop and lock/unlock: without it a dock that lost its band while the session was away stays off.
            let _ = windows::Win32::System::RemoteDesktop::WTSRegisterSessionNotification(hwnd, windows::Win32::System::RemoteDesktop::NOTIFY_FOR_THIS_SESSION);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);

            if let Err(err) = RegisterHotKey(
                Some(hwnd),
                HOTKEY_RESTORE_ID,
                MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_NOREPEAT,
                u32::from(b'R'),
            ) {
                eprintln!("[lucent] could not register Ctrl+Alt+Shift+R: {err}");
            }
            // Bug report: snapshot taken on the press, before anything opens (a glitch is still on screen).
            if let Err(err) = RegisterHotKey(Some(hwnd), HOTKEY_REPORT_ID, MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_NOREPEAT, u32::from(b'B')) {
                eprintln!("[lucent] could not register Ctrl+Alt+Shift+B: {err}");
            }

            // Out of context: Windows posts the event to this thread's queue, nothing is loaded
            // into other processes.
            let hooks = [
                SetWinEventHook(
                    EVENT_SYSTEM_FOREGROUND,
                    EVENT_SYSTEM_FOREGROUND,
                    None,
                    Some(foreground_hook),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                ),
                SetWinEventHook(
                    EVENT_SYSTEM_MOVESIZEEND,
                    EVENT_SYSTEM_MOVESIZEEND,
                    None,
                    Some(window_state_hook),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                ),
                SetWinEventHook(
                    EVENT_SYSTEM_MINIMIZESTART,
                    EVENT_SYSTEM_MINIMIZEEND,
                    None,
                    Some(window_state_hook),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                ),
                SetWinEventHook(
                    EVENT_OBJECT_LOCATIONCHANGE,
                    EVENT_OBJECT_LOCATIONCHANGE,
                    None,
                    Some(window_state_hook),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                ),
            ];
            THREAD_ID.store(GetCurrentThreadId(), Ordering::SeqCst);
            HWND_SENTINEL.store(hwnd.0 as isize, Ordering::SeqCst);
            // Whatever was asked before this thread ran: Alt+Space and the reserved bands.
            apply_search_hotkey(hwnd, SEARCH_WANTED.load(Ordering::SeqCst));
            super::appbar::sync();
            // Laptop panel brightness pushed by Windows (Fn keys): no polling. Desktops never send it.
            let brightness_note = RegisterPowerSettingNotification(HANDLE(hwnd.0), &brightness::VIDEO_CURRENT_BRIGHTNESS, DEVICE_NOTIFY_WINDOW_HANDLE).ok();

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            // `stop` (app exit): the hook, the hotkey and the window are released on this thread.
            if let Some(note) = brightness_note {
                let _ = UnregisterPowerSettingNotification(note);
            }
            for hook in hooks {
                if !hook.is_invalid() {
                    let _ = UnhookWinEvent(hook);
                }
            }
            HWND_SENTINEL.store(0, Ordering::SeqCst);
            let _ = UnregisterHotKey(Some(hwnd), HOTKEY_RESTORE_ID);
            let _ = UnregisterHotKey(Some(hwnd), HOTKEY_SEARCH_ID);
            let _ = UnregisterHotKey(Some(hwnd), HOTKEY_REPORT_ID);
            let _ = DestroyWindow(hwnd);
        })
    {
        super::exit_log(&format!("[lucent] spawn sentinel thread failed: {err}"));
    }
}
