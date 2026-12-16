//! « La touche Windows ouvre le menu Lucent » (`winKeyMenu`) / « … la recherche » (`winKeySearch`): a
//! `WH_KEYBOARD_LL` hook on its own thread turns every *lone* Windows key press-and-release into a toggle of Lucent's
//! Start menu (or search) instead of Windows' Start (`winkey:press`; the menu wins when both are on). Press 1 opens
//! it, press 2 closes it, press 3 opens it again: the dock flips its own open state, so a menu closed by a click
//! outside or Esc is never out of step. Windows Start never opens from a lone press.
//! The Win key press is held back until it is clear what it is for: released alone, Windows never saw it, so Start
//! cannot open (masking the release behind another key, vk 0xE8 or Ctrl, did not stop the Windows 11 shell); any
//! other key first (Win+E, Win+Shift+S…), and the held Win press is injected right there, inside the hook, before
//! that key goes on, so every shortcut still works. Injected events (ours included) are never looked at.
//! Start keeps working whenever the hook is absent or steps aside: setting off, no Start button / Search widget on
//! the dock (the dock decides, `set_win_key_search`), app quit (unhooked at exit, and Windows drops LL hooks with
//! the process), or an elevated foreground window (UIPI would drop the
//! replayed Win press there). Ctrl+Alt+Shift+R and the tray menu stay the escapes if the dock stops answering.
//!
//! **The hook lives in a helper process** (`lucent.exe --lucent-winkey`, no window, exits with Lucent): Windows
//! never calls a low-level keyboard hook of the process that owns the foreground window (measured 2026-12-04: with
//! the dock focused our in-process hook saw no Win press, another process's hook saw it), so the press that should
//! close the open menu went to Windows Start. The helper posts each toggle to the dock process's `lucent-winkey`
//! thread, which brings the dock forward and calls the app's press handler (`set_handler`: the Tauri app emits
//! `winkey:press`, lucent-obsidian toggles its native Start menu).
//!
//! **Native Start already open** (`native_start_open`): the hook never takes the press over while Windows' own Start
//! (or its search box) is the foreground window, so a second Win press closes it as usual and the Lucent menu never
//! opens on top of it. That is the case after a press over a fullscreen app (the dock is hidden there, Windows gets
//! the key and opens Start).

//!
//! **Alt+Tab** (`altTab`) uses the same helper. Alt always reaches Windows; only Tab is taken, and while the switcher is
//! open the keys that drive it. Lucent must answer (`alt_ack`, from its UI loop) within `ALT_WAIT`, else the helper gives
//! this Alt+Tab, and the next ones until Lucent answers again, to Windows. Windows keeps it over a fullscreen game, with
//! a screen reader running, over an elevated window (the hook is not called there) and once its own switcher is open.
//!
//! **Administrator apps** (`adminKeys`): the same helper, started elevated by `admin_keys`, is called over them too. It
//! brings the dock forward itself (`let_dock_forward`): the dock's own input is dropped there.

use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Accessibility::HWINEVENTHOOK;

/// What the hook does with one key event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Pass,
    /// A Win press (or its auto-repeat) held back: Windows does not see it.
    Swallow,
    /// First other key while Win is held back: inject the Win press, then let this key through.
    ReplayWin,
    /// The release of a lone Win press Windows never saw: swallowed, the Lucent menu toggles.
    Toggle,
    /// Win + a digit: that app of the bar (1 to 10). Windows sees neither key.
    Number(u32),
}

pub const VK_LWIN: u32 = 0x5B;
pub const VK_RWIN: u32 = 0x5C;

/// Pure lone-Win state machine (unit tested). `down` = the Win vk held (0: none), `chord` = Windows has that
/// Win press (replayed for a shortcut, or never held back), so its release is Windows' too. `take_over`, read
/// only on a fresh Win press: the hook may hold it back.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct WinKey {
    pub down: u32,
    pub chord: bool,
    /// The digit held with Win (0: none), and that this Win press was for one: its release opens nothing.
    pub digit: u32,
    pub used: bool,
}

impl WinKey {
    /// Win + digit while the Windows taskbar, whose apps these keys open, is hidden. None: not such a key.
    fn number(self, vk: u32, pressed: bool) -> Option<(WinKey, Verdict)> {
        if self.down == 0 || self.chord {
            return None;
        }
        if vk == self.digit && vk != 0 {
            return Some((WinKey { digit: if pressed { vk } else { 0 }, ..self }, Verdict::Swallow));
        }
        (pressed && (0x30..=0x39).contains(&vk)).then(|| (WinKey { digit: vk, used: true, ..self }, Verdict::Number(if vk == 0x30 { 10 } else { vk - 0x30 })))
    }

    pub fn key(self, vk: u32, pressed: bool, take_over: bool) -> (WinKey, Verdict) {
        let is_win = vk == VK_LWIN || vk == VK_RWIN;
        if is_win && pressed && self.down == 0 {
            // A new press: `chord` resets here only, never on auto-repeat.
            return (WinKey { down: vk, chord: !take_over, ..WinKey::default() }, if take_over { Verdict::Swallow } else { Verdict::Pass });
        }
        if is_win && self.down == vk {
            return match (pressed, self.chord) {
                (true, false) => (self, Verdict::Swallow), // auto-repeat, still held back
                (true, true) => (self, Verdict::Pass),
                (false, false) => (WinKey::default(), if self.used { Verdict::Swallow } else { Verdict::Toggle }),
                (false, true) => (WinKey::default(), Verdict::Pass),
            };
        }
        // Any other key (or the other Win key) pressed while Win is held back: a shortcut.
        if pressed && self.down != 0 && !self.chord {
            return (WinKey { chord: true, ..self }, Verdict::ReplayWin);
        }
        (self, Verdict::Pass)
    }

    /// One hook event: injected ones (our replayed Win press and VK_MASK tap, other apps' SendInput) pass untouched.
    pub fn event(self, vk: u32, pressed: bool, flags: u32, take_over: bool) -> (WinKey, Verdict) {
        use windows::Win32::UI::WindowsAndMessaging::LLKHF_INJECTED;
        if flags & LLKHF_INJECTED.0 != 0 {
            return (self, Verdict::Pass);
        }
        self.key(vk, pressed, take_over)
    }
}

/// What the Alt+Tab switcher is told to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AltKey {
    /// Open, or the next window (`back`: the previous one).
    Tab { back: bool },
    /// An arrow key (columns, rows).
    Move(i8, i8),
    Cancel,
    /// Alt released, Enter or Space: switch.
    Commit,
}

const ALT_KEYS: [AltKey; 8] = [
    AltKey::Tab { back: false },
    AltKey::Tab { back: true },
    AltKey::Move(-1, 0),
    AltKey::Move(1, 0),
    AltKey::Move(0, -1),
    AltKey::Move(0, 1),
    AltKey::Cancel,
    AltKey::Commit,
];

/// Who has the Alt press being held.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Alt {
    #[default]
    Idle,
    Ours,
    /// Windows' switcher has it until Alt is released.
    Windows,
}

/// One key event seen by the switcher's state machine (pure, tested).
#[derive(Debug, Clone, Copy)]
pub struct AltEvent {
    pub vk: u32,
    pub pressed: bool,
    /// Modifiers held.
    pub alt: bool,
    pub shift: bool,
    pub ctrl: bool,
}

impl Alt {
    /// The next state, what to tell the switcher, and whether Windows must not see the key. Releases always reach
    /// Windows: the key may have been pressed before the switcher opened.
    pub fn key(self, e: AltEvent, take_over: impl FnOnce() -> bool) -> (Alt, Option<AltKey>, bool) {
        if matches!(e.vk, 0x12 | 0xA4 | 0xA5) {
            return match (e.pressed, self) {
                (false, Alt::Ours) => (Alt::Idle, Some(AltKey::Commit), false),
                (false, _) => (Alt::Idle, None, false),
                _ => (self, None, false),
            };
        }
        // Its release was missed (an elevated window came to the front): never hold the keyboard.
        if !e.alt {
            return (Alt::Idle, (self == Alt::Ours).then_some(AltKey::Cancel), false);
        }
        match self {
            Alt::Windows => (self, None, false),
            // Ctrl+Alt+Tab stays Windows' own, and so does AltGr+Tab.
            Alt::Idle if e.vk == 0x09 && e.pressed && !e.ctrl => {
                if take_over() { (Alt::Ours, Some(AltKey::Tab { back: e.shift }), true) } else { (Alt::Windows, None, false) }
            }
            Alt::Idle => (self, None, false),
            Alt::Ours if !e.pressed || matches!(e.vk, 0x10 | 0x11 | 0xA0..=0xA3) => (self, None, false),
            Alt::Ours => match e.vk {
                0x09 => (self, Some(AltKey::Tab { back: e.shift }), true),
                0x25 => (self, Some(AltKey::Move(-1, 0)), true),
                0x26 => (self, Some(AltKey::Move(0, -1)), true),
                0x27 => (self, Some(AltKey::Move(1, 0)), true),
                0x28 => (self, Some(AltKey::Move(0, 1)), true),
                0x1B => (Alt::Idle, Some(AltKey::Cancel), true),
                0x0D | 0x20 => (Alt::Idle, Some(AltKey::Commit), true),
                // Alt+F4 and the like would reach the window behind the switcher.
                _ => (self, None, true),
            },
        }
    }
}

/// `dwExtraInfo` on our own injected events (the hook skips every injected event anyway).
const OWN_INPUT: usize = 0x5747_4C53; // "WGLS"
/// Unassigned key tapped before the dock takes the foreground (Windows lets the sender of the last input do it).
const VK_MASK: u16 = 0xE8;
/// Helper -> the dock process's `lucent-winkey` thread: a lone Win press, toggle the menu.
const WM_OPEN_SEARCH: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 0x31;
/// Re-register the hook so it is called first again (posted 150 ms after a foreground change).
const WM_REHOOK: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 0x33;
/// Helper -> the dock process: index in `ALT_KEYS` (WPARAM) and the helper's thread id (LPARAM). Back: answered.
const WM_ALT: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 0x34;
const WM_ALT_ACK: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 0x35;
/// Without an answer after this long, Alt+Tab goes to Windows.
const ALT_WAIT: std::time::Duration = std::time::Duration::from_millis(400);
/// Helper -> the dock process: Win + a digit, the app's place on the bar (WPARAM).
const WM_NUMBER: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 0x36;
/// What the helper hooks (`KEYS`).
const KEYS_WIN: u32 = 1;
const KEYS_ALT: u32 = 2;
/// Start the helper as administrator when `admin_keys` is set up.
const KEYS_ADMIN: u32 = 4;
/// Win + 1 to 0 open the bar's apps.
const KEYS_NUMBERS: u32 = 8;
/// Delays between a foreground change and the re-registrations: WebView2 installs its hook as it takes focus,
/// sometimes a few hundred ms late.
const REHOOK_DELAYS: [u64; 2] = [150, 600];

/// Command-line flag of the helper process: `--lucent-winkey <dock process thread id> <dock hwnd> <dock pid>`.
pub const WINKEY_FLAG: &str = "--lucent-winkey";

/// Helper: foreground changed. Windows calls the most recently installed low-level keyboard hook first, and a
/// focused WebView2 (the dock with the Lucent menu open) installs its own, which took the Windows key before ours.
/// Re-registering ours after each foreground change keeps it first.
unsafe extern "system" fn foreground_changed(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
    let tid = HOOK_THREAD.load(Ordering::SeqCst);
    let _ = std::thread::Builder::new().name("lucent-winkey-rehook".into()).spawn(move || {
        let mut slept = 0;
        for at in REHOOK_DELAYS {
            std::thread::sleep(std::time::Duration::from_millis(at - slept));
            slept = at;
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW(tid, WM_REHOOK, WPARAM(0), LPARAM(0));
            }
        }
    });
}

/// Dock process: its `lucent-winkey` thread. Helper: the hook thread.
static HOOK_THREAD: AtomicU32 = AtomicU32::new(0);
const HOOK_STARTING: u32 = u32::MAX;
/// Helper: the dock process's thread that toggles the menu.
static TARGET_THREAD: AtomicU32 = AtomicU32::new(0);
/// `WinKey`, lock-free: only the helper's hook thread touches them.
static WIN_DOWN: AtomicU32 = AtomicU32::new(0);
static WIN_CHORD: AtomicBool = AtomicBool::new(false);
static WIN_DIGIT: AtomicU32 = AtomicU32::new(0);
static WIN_USED: AtomicBool = AtomicBool::new(false);
/// Scan code of the Win press held back, for an exact replay.
static WIN_SCAN: AtomicU32 = AtomicU32::new(0);
/// Replays in a row that Windows never got (another program's keyboard hook keeps them).
static REPLAY_LOST: AtomicU32 = AtomicU32::new(0);
const REPLAY_TRIES: u32 = 2;
static DOCK: AtomicIsize = AtomicIsize::new(0);
/// Helper: the dock's process, and that this copy runs as administrator (it must not write files: the user's folders are
/// not safe for it).
static DOCK_PID: AtomicU32 = AtomicU32::new(0);
static ADMIN: AtomicBool = AtomicBool::new(false);
/// `KEYS_*` the helper was started for.
static KEYS: AtomicU32 = AtomicU32::new(0);
/// Helper, hook thread only: `Alt`, the answer timer (0: none), and that Lucent stopped answering.
static ALT: AtomicU8 = AtomicU8::new(0);
static ALT_TIMER: AtomicUsize = AtomicUsize::new(0);
static ALT_DEAD: AtomicBool = AtomicBool::new(false);
/// Dock process: the helper's thread, for `alt_ack`.
static HELPER_THREAD: AtomicU32 = AtomicU32::new(0);
type AltHandler = Box<dyn Fn(AltKey) + Send + Sync>;
static ALT_HANDLER: std::sync::OnceLock<AltHandler> = std::sync::OnceLock::new();
/// Dock process: what a lone Win press does (gets the press number, answered with `answered`).
type Handler = Box<dyn Fn(u64) + Send + Sync>;
static HANDLER: std::sync::OnceLock<Handler> = std::sync::OnceLock::new();
type NumberHandler = Box<dyn Fn(usize) + Send + Sync>;
static NUMBER_HANDLER: std::sync::OnceLock<NumberHandler> = std::sync::OnceLock::new();
/// Dock process: lone Win presses handed to the handler (each carries its number), and the last one answered.
static PRESSES: AtomicU64 = AtomicU64::new(0);
static ANSWERED: AtomicU64 = AtomicU64::new(0);
/// A dock page that has not answered a press after this long is gone (renderer crashed or hung).
const ANSWER_WAIT: std::time::Duration = std::time::Duration::from_millis(1500);
const VK_CONTROL: u16 = 0x11;
const VK_ESCAPE: u16 = 0x1B;

/// What a lone Win press does in this process (set once, before `set_enabled`; later calls are ignored).
pub fn set_handler(handler: impl Fn(u64) + Send + Sync + 'static) {
    let _ = HANDLER.set(Box::new(handler));
}

/// What Win + a digit does (set once): gets the place on the bar, from 1. This process may then set the foreground.
pub fn set_number_handler(handler: impl Fn(usize) + Send + Sync + 'static) {
    let _ = NUMBER_HANDLER.set(Box::new(handler));
}

/// What an Alt+Tab key does (set once): called in order on the `lucent-winkey` thread. The UI loop must then call
/// `alt_ack`.
pub fn set_alt_handler(handler: impl Fn(AltKey) + Send + Sync + 'static) {
    let _ = ALT_HANDLER.set(Box::new(handler));
}

/// The UI loop got the Alt+Tab key: it is alive.
pub fn alt_ack() {
    if super::admin_keys::ack() {
        return;
    }
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW(HELPER_THREAD.load(Ordering::SeqCst), WM_ALT_ACK, WPARAM(0), LPARAM(0));
    }
}

/// Start the helper process for the lone Win key (`numbers`: and Win + digit) and / or Alt+Tab, or stop it (neither, or
/// no dock). Idempotent, and restarted when the dock window or the keys changed; the helper is killed by the thread that
/// started it, and exits on its own when Lucent does.
pub fn set_enabled(dock: Option<HWND>, win: bool, numbers: bool, alt_tab: bool, admin: bool) {
    let keys = if win { KEYS_WIN } else { 0 } | if alt_tab { KEYS_ALT } else { 0 };
    let dock = dock.filter(|_| keys != 0);
    let keys = keys | if admin { KEYS_ADMIN } else { 0 } | if win && numbers { KEYS_NUMBERS } else { 0 };
    if let Some(d) = dock {
        if DOCK.load(Ordering::SeqCst) != d.0 as isize || KEYS.load(Ordering::SeqCst) != keys {
            start_or_stop(None);
        }
        KEYS.store(keys, Ordering::SeqCst);
    }
    start_or_stop(dock);
}

fn start_or_stop(dock: Option<HWND>) {
    use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_QUIT};
    let Some(dock) = dock else {
        let tid = HOOK_THREAD.swap(0, Ordering::SeqCst);
        if tid != 0 && tid != HOOK_STARTING {
            unsafe {
                let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
        return;
    };
    let dock = dock.0 as isize;
    DOCK.store(dock, Ordering::SeqCst);
    if HOOK_THREAD.compare_exchange(0, HOOK_STARTING, Ordering::SeqCst, Ordering::SeqCst).is_err() {
        return;
    }
    let spawned = std::thread::Builder::new().name("lucent-winkey".into()).spawn(move || unsafe {
        use std::os::windows::process::CommandExt;
        use windows::Win32::System::Threading::{CREATE_NO_WINDOW, DETACHED_PROCESS, GetCurrentThreadId};
        use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, TranslateMessage, WM_USER};
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, None, WM_USER, WM_USER, PM_NOREMOVE);
        let tid = GetCurrentThreadId();
        if HOOK_THREAD.compare_exchange(HOOK_STARTING, tid, Ordering::SeqCst, Ordering::SeqCst).is_err() {
            return; // turned off before it started
        }
        let keys = KEYS.load(Ordering::SeqCst);
        let args = [tid as i64, DOCK.load(Ordering::SeqCst) as i64, std::process::id() as i64, keys as i64];
        // The administrator copy, else the normal helper (it only misses the keys pressed over administrator apps).
        let admin = if keys & KEYS_ADMIN != 0 { super::admin_keys::start(args) } else { None };
        let helper = match &admin {
            Some(_) => Ok(None),
            None => std::env::current_exe().and_then(|exe| {
                std::process::Command::new(exe).arg(WINKEY_FLAG).args(args.map(|a| a.to_string())).creation_flags(CREATE_NO_WINDOW.0 | DETACHED_PROCESS.0).spawn().map(Some)
            }),
        };
        match helper {
            Ok(helper) => {
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    if msg.message == WM_OPEN_SEARCH {
                        let _ = std::thread::Builder::new().name("lucent-winkey-open".into()).spawn(open_search);
                        continue;
                    }
                    if msg.message == WM_NUMBER {
                        may_take_foreground();
                        if let Some(h) = NUMBER_HANDLER.get() {
                            h(msg.wParam.0);
                        }
                        continue;
                    }
                    if msg.message == WM_ALT {
                        HELPER_THREAD.store(msg.lParam.0 as u32, Ordering::SeqCst);
                        if let (Some(h), Some(k)) = (ALT_HANDLER.get(), ALT_KEYS.get(msg.wParam.0)) {
                            h(*k);
                        }
                        continue;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                // Windows drops the helper's hook with its process: Start is back at once.
                drop(admin);
                if let Some(mut helper) = helper {
                    let _ = helper.kill();
                    let _ = helper.wait();
                }
            }
            Err(err) => eprintln!("[lucent] could not start the Windows key helper: {err}"),
        }
        let _ = HOOK_THREAD.compare_exchange(tid, 0, Ordering::SeqCst, Ordering::SeqCst);
    });
    if spawned.is_err() {
        HOOK_THREAD.store(0, Ordering::SeqCst);
    }
}

/// Helper process entry point (`args` = what follows `WINKEY_FLAG`). Hooks the keyboard until Lucent exits.
pub fn run_helper(args: &[String]) {
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Threading::{GetCurrentThreadId, INFINITE, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
    use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent};
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, EVENT_SYSTEM_FOREGROUND, GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, SetWindowsHookExW, TranslateMessage,
        UnhookWindowsHookEx, WH_KEYBOARD_LL, WINEVENT_OUTOFCONTEXT, WM_TIMER, WM_USER,
    };
    let num = |i: usize| args.get(i).and_then(|a| a.parse::<i64>().ok());
    let (Some(target), Some(dock), Some(pid)) = (num(0), num(1), num(2)) else { return };
    unsafe {
        // Lucent gone (quit, crash, hard kill): so is the hook.
        let Ok(lucent) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid as u32) else { return };
        let lucent = lucent.0 as isize;
        let _ = std::thread::Builder::new().name("lucent-winkey-watch".into()).spawn(move || {
            WaitForSingleObject(windows::Win32::Foundation::HANDLE(lucent as *mut core::ffi::c_void), INFINITE);
            std::process::exit(0);
        });
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, None, WM_USER, WM_USER, PM_NOREMOVE);
        HOOK_THREAD.store(GetCurrentThreadId(), Ordering::SeqCst);
        TARGET_THREAD.store(target as u32, Ordering::SeqCst);
        DOCK.store(dock as isize, Ordering::SeqCst);
        KEYS.store(num(3).unwrap_or(KEYS_WIN as i64) as u32, Ordering::SeqCst);
        DOCK_PID.store(pid as u32, Ordering::SeqCst);
        // Started by the administrator task: only the dock that waits for it may use it.
        if let Some(protocol) = num(4) {
            let hook = GetCurrentThreadId();
            let ack = move || {
                let _ = PostThreadMessageW(hook, WM_ALT_ACK, WPARAM(0), LPARAM(0));
            };
            if !super::admin_keys::attach(pid as u32, protocol, ack) {
                return;
            }
            ADMIN.store(true, Ordering::SeqCst);
        }
        // Out of context: posted to this thread's queue, Lucent's own windows included.
        let events = SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(foreground_changed), 0, 0, WINEVENT_OUTOFCONTEXT);
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let Ok(mut hook) = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), Some(instance.into()), 0) else { return };
        // This thread must stay free to answer the hook at once: Windows skips (and then drops) a busy one.
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_REHOOK {
                // New hook first, then drop the old one: no gap where the key would reach Windows.
                if let Ok(fresh) = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), Some(instance.into()), 0) {
                    let _ = UnhookWindowsHookEx(hook);
                    hook = fresh;
                }
                continue;
            }
            if msg.message == WM_ALT_ACK {
                stop_alt_timer();
                ALT_DEAD.store(false, Ordering::SeqCst);
                continue;
            }
            if msg.message == WM_TIMER && msg.hwnd.is_invalid() {
                if stop_alt_timer() {
                    give_back_alt_tab();
                }
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = UnhookWindowsHookEx(hook);
        let _ = UnhookWinEvent(events);
    }
}

/// True when an answer was still awaited.
fn stop_alt_timer() -> bool {
    let timer = ALT_TIMER.swap(0, Ordering::SeqCst);
    if timer != 0 {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::KillTimer(None, timer);
        }
    }
    timer != 0
}

/// Lucent did not answer: Windows' own switcher for this press, and from now on until Lucent answers again.
fn give_back_alt_tab() {
    const VK_TAB: u16 = 0x09;
    const VK_MENU: u16 = 0x12;
    if !ADMIN.load(Ordering::SeqCst) {
        super::exit_log("the dock did not answer Alt+Tab: handed back to Windows");
    }
    ALT_DEAD.store(true, Ordering::SeqCst);
    let tab = [(VK_TAB, 0, false, false), (VK_TAB, 0, true, false)];
    if held(VK_MENU) {
        ALT.store(Alt::Windows as u8, Ordering::SeqCst);
        send(&tab);
    } else {
        ALT.store(Alt::Idle as u8, Ordering::SeqCst);
        send(&[(VK_MENU, 0, false, false), tab[0], tab[1], (VK_MENU, 0, true, false)]);
    }
}

fn held(vk: u16) -> bool {
    unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(vk as i32) as u16 & 0x8000 != 0 }
}

fn can_take_alt_tab() -> bool {
    use super::dock::{ForegroundInfo, class_name, foreground_info};
    use windows::Win32::UI::Shell::{QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState};
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, SPI_GETSCREENREADER, SystemParametersInfoW};
    if ALT_DEAD.load(Ordering::SeqCst) {
        return false;
    }
    let fg = unsafe { GetForegroundWindow() };
    if matches!(class_name(fg).as_str(), "XamlExplorerHostIslandWindow" | "MultitaskingViewFrame" | "TaskSwitcherWnd") {
        return false;
    }
    let mut reader = windows::core::BOOL(0);
    let _ = unsafe { SystemParametersInfoW(SPI_GETSCREENREADER, 0, Some(&mut reader as *mut _ as *mut _), Default::default()) };
    let covers = |i: &ForegroundInfo| i.rect.left <= i.monitor.left && i.rect.top <= i.monitor.top && i.rect.right >= i.monitor.right && i.rect.bottom >= i.monitor.bottom;
    let game = foreground_info(fg).is_some_and(|i| i.game && covers(&i)) || unsafe { SHQueryUserNotificationState() }.is_ok_and(|s| s == QUNS_RUNNING_D3D_FULL_SCREEN);
    !reader.as_bool() && !game
}

/// One key for the Alt+Tab machine. True: Windows must not see it.
fn alt_tab(vk: u32, pressed: bool, alt: bool) -> bool {
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, SetTimer};
    let state = match ALT.load(Ordering::SeqCst) {
        1 => Alt::Ours,
        2 => Alt::Windows,
        _ => Alt::Idle,
    };
    let (next, key, swallow) = state.key(AltEvent { vk, pressed, alt, shift: held(0x10), ctrl: held(VK_CONTROL) }, can_take_alt_tab);
    ALT.store(next as u8, Ordering::SeqCst);
    let Some(key) = key else { return swallow };
    if let AltKey::Tab { .. } = key {
        // Windows never sees this Tab: without another key, releasing Alt would open the window's menu bar, and
        // Alt+Shift would switch the keyboard layout.
        send(&[(VK_MASK, 0, false, false), (VK_MASK, 0, true, false)]);
    }
    let code = ALT_KEYS.iter().position(|k| *k == key).unwrap_or(0);
    unsafe {
        let hook = GetCurrentThreadId() as isize;
        if key == AltKey::Commit && ADMIN.load(Ordering::SeqCst) {
            let _ = std::thread::Builder::new().name("lucent-keys-front".into()).spawn(move || {
                let_dock_forward(false);
                let _ = PostThreadMessageW(TARGET_THREAD.load(Ordering::SeqCst), WM_ALT, WPARAM(code), LPARAM(hook));
            });
            return swallow;
        }
        let _ = PostThreadMessageW(TARGET_THREAD.load(Ordering::SeqCst), WM_ALT, WPARAM(code), LPARAM(hook));
        if state == Alt::Idle && next == Alt::Ours {
            stop_alt_timer();
            ALT_TIMER.store(SetTimer(None, 0, ALT_WAIT.as_millis() as u32, None), Ordering::SeqCst);
        }
    }
    swallow
}

unsafe extern "system" fn keyboard_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    use windows::Win32::UI::WindowsAndMessaging::{CallNextHookEx, HC_ACTION, KBDLLHOOKSTRUCT, LLKHF_ALTDOWN, LLKHF_INJECTED, PostThreadMessageW, WM_KEYDOWN, WM_SYSKEYDOWN};
    let keys = KEYS.load(Ordering::SeqCst);
    if code == HC_ACTION as i32 && keys & KEYS_ALT != 0 && WIN_DOWN.load(Ordering::SeqCst) == 0 {
        let info = unsafe { &*(lp.0 as *const KBDLLHOOKSTRUCT) };
        let down = matches!(wp.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
        // Other programs' injected keys count (a mouse button mapped to Alt+Tab, the on-screen keyboard), never ours.
        if info.dwExtraInfo != OWN_INPUT && alt_tab(info.vkCode, down, info.flags.0 & LLKHF_ALTDOWN.0 != 0) {
            return LRESULT(1);
        }
    }
    if code == HC_ACTION as i32 && keys & KEYS_WIN != 0 {
        let info = unsafe { &*(lp.0 as *const KBDLLHOOKSTRUCT) };
        let pressed = matches!(wp.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
        let is_win = info.vkCode == VK_LWIN || info.vkCode == VK_RWIN;
        let state = WinKey {
            down: WIN_DOWN.load(Ordering::SeqCst),
            chord: WIN_CHORD.load(Ordering::SeqCst),
            digit: WIN_DIGIT.load(Ordering::SeqCst),
            used: WIN_USED.load(Ordering::SeqCst),
        };
        // Only a fresh Win press asks whether the hook may take over (the checks open a process handle).
        let fresh = info.flags.0 & LLKHF_INJECTED.0 == 0 && is_win && pressed && state.down == 0;
        let take_over = fresh && can_take_over();
        // Win+Shift+1 and the like stay Windows' own.
        let numbers = keys & KEYS_NUMBERS != 0 && state.down != 0 && info.flags.0 & LLKHF_INJECTED.0 == 0 && ![0x10, VK_CONTROL, 0x12].into_iter().any(held);
        let number = if numbers { state.number(info.vkCode, pressed) } else { None };
        let (next, verdict) = number.unwrap_or_else(|| state.event(info.vkCode, pressed, info.flags.0, take_over));
        WIN_DOWN.store(next.down, Ordering::SeqCst);
        WIN_CHORD.store(next.chord, Ordering::SeqCst);
        WIN_DIGIT.store(next.digit, Ordering::SeqCst);
        WIN_USED.store(next.used, Ordering::SeqCst);
        if fresh {
            WIN_SCAN.store(info.scanCode, Ordering::SeqCst);
        }
        #[cfg(debug_assertions)]
        if (is_win || verdict != Verdict::Pass) && !ADMIN.load(Ordering::SeqCst) {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(std::env::temp_dir().join("lucent-winkey-probe.log")) {
                let fg = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() }.0 as isize;
                let _ = writeln!(f, "{:?} helper vk {:#x} down {pressed} fresh {fresh} take_over {take_over} fg {fg:#x} -> {verdict:?}", std::time::SystemTime::now(), info.vkCode);
            }
        }
        match verdict {
            Verdict::Pass => {}
            Verdict::Swallow => return LRESULT(1),
            // Injected from inside the hook, so Windows has the Win press before this key; the injected
            // event comes back through this hook flagged LLKHF_INJECTED and passes.
            Verdict::ReplayWin => {
                send(&[(state.down as u16, WIN_SCAN.load(Ordering::SeqCst) as u16, false, true)]);
                replayed(held(state.down as u16));
            }
            Verdict::Number(n) => {
                let post = move || {
                    let _ = unsafe { PostThreadMessageW(TARGET_THREAD.load(Ordering::SeqCst), WM_NUMBER, WPARAM(n as usize), LPARAM(0)) };
                };
                if ADMIN.load(Ordering::SeqCst) {
                    let _ = std::thread::Builder::new().name("lucent-keys-front".into()).spawn(move || {
                        let_dock_forward(false);
                        post();
                    });
                } else {
                    post();
                }
                return LRESULT(1);
            }
            Verdict::Toggle => {
                // Never block here: a posted message to the dock process, which does the work on a short thread.
                let tid = TARGET_THREAD.load(Ordering::SeqCst);
                let open = move || {
                    let _ = unsafe { PostThreadMessageW(tid, WM_OPEN_SEARCH, WPARAM(0), LPARAM(0)) };
                };
                if ADMIN.load(Ordering::SeqCst) {
                    let _ = std::thread::Builder::new().name("lucent-keys-front".into()).spawn(move || {
                        let_dock_forward(true);
                        open();
                    });
                } else {
                    open();
                }
                return LRESULT(1);
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

/// Did Windows get the replayed Win press? On some PCs another program's keyboard hook keeps it, and no Windows key
/// shortcut works (#143): after a few in a row the key is left to Windows, shortcuts and Start both.
fn replayed(arrived: bool) {
    if arrived {
        REPLAY_LOST.store(0, Ordering::SeqCst);
    } else if REPLAY_LOST.fetch_add(1, Ordering::SeqCst) + 1 == REPLAY_TRIES && !ADMIN.load(Ordering::SeqCst) {
        let _ = std::thread::Builder::new().name("lucent-winkey-log".into()).spawn(|| {
            super::exit_log("another program keeps the replayed Windows key: the key is left to Windows");
        });
    }
}

/// Administrator helper: give the dock the right to set the foreground window, and for the Start menu put the dock there.
/// The key being handled must reach Windows first: any later input takes the right back.
fn let_dock_forward(front: bool) {
    use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, SetForegroundWindow};
    std::thread::sleep(std::time::Duration::from_millis(20));
    may_take_foreground();
    unsafe {
        if front {
            let _ = SetForegroundWindow(HWND(DOCK.load(Ordering::SeqCst) as *mut core::ffi::c_void));
        }
        let _ = AllowSetForegroundWindow(DOCK_PID.load(Ordering::SeqCst));
    }
}

/// Not while Windows' own Start is open (the press closes it), and only when our replayed Win press can reach the
/// foreground window (UIPI drops input into an elevated one). Over a fullscreen app too: the dock comes forward
/// over it (lucent-obsidian shows its hidden bar for the menu).
fn can_take_over() -> bool {
    REPLAY_LOST.load(Ordering::SeqCst) < REPLAY_TRIES && !native_start_open() && foreground_accepts_input()
}

/// The processes that draw Windows' Start menu and its search box (Windows 11 shows an open Start as foreground
/// `SearchHost` « Rechercher »; Windows 10 as `StartMenuExperienceHost` / `SearchApp`). `exe`: a path or a file name.
pub fn is_start_host(exe: &str) -> bool {
    let name = exe.rsplit(['\\', '/']).next().unwrap_or(exe).to_ascii_lowercase();
    matches!(name.as_str(), "startmenuexperiencehost.exe" | "searchhost.exe" | "searchapp.exe")
}

/// Windows' own Start menu (or its search box) is the foreground window.
pub fn native_start_open() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    let fg = unsafe { GetForegroundWindow() };
    if fg.0.is_null() {
        return false;
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(fg, Some(&mut pid)) };
    super::apps_enum::process_image_path(pid).is_some_and(|p| is_start_host(&p))
}

/// Open Windows' own Start: an injected Win tap (the hook lets injected keys through). The Lucent menu's second-press
/// fallback.
pub fn open_native_start() {
    send(&[(VK_LWIN as u16, 0, false, true), (VK_LWIN as u16, 0, true, true)]);
}

unsafe fn elevated(process: windows::Win32::Foundation::HANDLE) -> Option<bool> {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
    use windows::Win32::System::Threading::OpenProcessToken;
    let mut token = HANDLE::default();
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }.ok()?;
    let mut info = TOKEN_ELEVATION::default();
    let mut len = 0u32;
    let ok = unsafe { GetTokenInformation(token, TokenElevation, Some(&mut info as *mut _ as _), size_of::<TOKEN_ELEVATION>() as u32, &mut len) };
    let _ = unsafe { CloseHandle(token) };
    ok.ok().map(|_| info.TokenIsElevated != 0)
}

/// This process runs as administrator.
pub fn elevated_self() -> bool {
    unsafe { elevated(windows::Win32::System::Threading::GetCurrentProcess()) == Some(true) }
}

fn foreground_accepts_input() -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    if elevated_self() {
        return true;
    }
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return true; // desktop / Start transition: nothing above us
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return false };
        // An elevated process's token cannot be opened from a normal one: that is the answer too.
        let answer = elevated(process) == Some(false);
        let _ = CloseHandle(process);
        answer
    }
}

fn send(keys: &[(u16, u16, bool, bool)]) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY};
    let inputs: Vec<INPUT> = keys
        .iter()
        .map(|&(vk, scan, up, ext)| {
            let mut flags = KEYBD_EVENT_FLAGS(0);
            if up {
                flags |= KEYEVENTF_KEYUP;
            }
            if ext {
                flags |= KEYEVENTF_EXTENDEDKEY;
            }
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: OWN_INPUT } },
            }
        })
        .collect();
    unsafe {
        SendInput(&inputs, size_of::<INPUT>() as i32);
    }
}

/// Give `hwnd` the keyboard: an unassigned key tap first (Windows lets the sender of the last input take the
/// foreground), then SetForegroundWindow. The lone Win key and Alt+Space use it for the dock.
pub fn take_foreground(hwnd: HWND) {
    use windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow;
    may_take_foreground();
    unsafe {
        let _ = SetForegroundWindow(hwnd);
    }
}

/// This process sends the last input, so Windows lets it set the foreground window next.
pub fn may_take_foreground() {
    send(&[(VK_MASK, 0, false, false), (VK_MASK, 0, true, false)]);
}

/// Off the hook thread, after a lone Win press-and-release that Windows never saw: the dock takes the foreground
/// and its menu toggles.
fn open_search() {
    let dock = DOCK.load(Ordering::SeqCst);
    if dock != 0 {
        take_foreground(HWND(dock as *mut core::ffi::c_void));
    }
    let Some(handler) = HANDLER.get() else { return };
    let press = PRESSES.fetch_add(1, Ordering::SeqCst) + 1;
    handler(press);
    std::thread::sleep(ANSWER_WAIT);
    if ANSWERED.load(Ordering::SeqCst) < press {
        // Nothing on screen takes the key (with the taskbar hidden, the PC had no Start at all): Windows gets it back
        // until the dock asks for it again, and Start opens for this press (Ctrl+Esc, injected, so no hook holds it).
        super::exit_log("the dock did not answer the Windows key: Start handed back to Windows");
        start_or_stop(None);
        send(&[(VK_CONTROL, 0, false, false), (VK_ESCAPE, 0, false, false), (VK_ESCAPE, 0, true, false), (VK_CONTROL, 0, true, false)]);
    }
}

/// Bug report: helper started, lone Win presses handed to the dock page and the last one it answered. The key state
/// itself (`WIN_DOWN` / `WIN_CHORD`) lives in the helper process.
pub fn diagnostics() -> serde_json::Value {
    serde_json::json!({ "helperRunning": HOOK_THREAD.load(Ordering::SeqCst) != 0, "presses": PRESSES.load(Ordering::SeqCst), "answered": ANSWERED.load(Ordering::SeqCst) })
}

/// The dock handled press `press` (Tauri: `winkey_ack`).
pub fn answered(press: u64) {
    ANSWERED.fetch_max(press, Ordering::SeqCst);
}

#[cfg(test)]
mod tests {
    use super::*;
    use Verdict::*;

    const A: u32 = 0x41;
    const E: u32 = 0x45;
    const S: u32 = 0x53;
    const SHIFT: u32 = 0xA0;

    /// Events through one machine (`take_over` always granted); the state is kept across calls.
    fn run_from(s: &mut WinKey, events: &[(u32, bool)]) -> Vec<Verdict> {
        events
            .iter()
            .map(|&(vk, down)| {
                let (next, v) = s.key(vk, down, true);
                *s = next;
                v
            })
            .collect()
    }

    fn run(events: &[(u32, bool)]) -> Vec<Verdict> {
        run_from(&mut WinKey::default(), events)
    }

    /// Alt+Tab events (vk, pressed, alt, shift, ctrl) through one machine.
    fn alt(events: &[(u32, bool, bool, bool, bool)]) -> Vec<(Option<AltKey>, bool)> {
        let mut s = Alt::Idle;
        events
            .iter()
            .map(|&(vk, pressed, alt, shift, ctrl)| {
                let (next, key, swallow) = s.key(AltEvent { vk, pressed, alt, shift, ctrl }, || true);
                s = next;
                (key, swallow)
            })
            .collect()
    }

    const TAB: u32 = 9;
    const ALT_UP: (u32, bool, bool, bool, bool) = (0xA4, false, false, false, false);

    #[test]
    fn alt_tab_opens_steps_and_commits_on_release() {
        let fwd = Some(AltKey::Tab { back: false });
        let got = alt(&[(0xA4, true, true, false, false), (TAB, true, true, false, false), (TAB, false, true, false, false), (TAB, true, true, true, false), (0x27, true, true, false, false), (0x73, true, true, false, false), ALT_UP, (A, true, false, false, false)]);
        // Alt itself and every release reach Windows; Alt+F4 does not while the switcher is open.
        assert_eq!(got, [(None, false), (fwd, true), (None, false), (Some(AltKey::Tab { back: true }), true), (Some(AltKey::Move(1, 0)), true), (None, true), (Some(AltKey::Commit), false), (None, false)]);
        // Escape closes it: releasing Alt then switches nothing, and another Tab opens it again.
        assert_eq!(alt(&[(TAB, true, true, false, false), (0x1B, true, true, false, false), (TAB, true, true, false, false)]), [(fwd, true), (Some(AltKey::Cancel), true), (fwd, true)]);
        assert_eq!(alt(&[(TAB, true, true, false, false), (0x1B, true, true, false, false), ALT_UP])[2], (None, false));
        // A missed Alt release never holds the keyboard and closes the card; Tab alone, Ctrl+Alt+Tab and AltGr+Tab are Windows'.
        assert_eq!(alt(&[(TAB, true, true, false, false), (A, true, false, false, false), (A, true, true, false, false)])[1..], [(Some(AltKey::Cancel), false), (None, false)]);
        assert_eq!(alt(&[(TAB, true, false, false, false), (TAB, true, true, false, true)]), [(None, false), (None, false)]);
    }

    #[test]
    fn an_alt_tab_left_to_windows_stays_there_until_alt_is_released() {
        let tab = AltEvent { vk: TAB, pressed: true, alt: true, shift: false, ctrl: false };
        let s = Alt::Idle.key(tab, || false).0;
        assert_eq!(s.key(tab, || true), (Alt::Windows, None, false));
        let s = s.key(AltEvent { vk: 0xA4, pressed: false, alt: false, ..tab }, || true).0;
        assert_eq!(s.key(tab, || true).0, Alt::Ours);
    }

    #[test]
    fn a_tap_toggles_and_windows_never_sees_it() {
        assert_eq!(run(&[(VK_LWIN, true), (VK_LWIN, false)]), [Swallow, Toggle]);
        assert_eq!(run(&[(VK_RWIN, true), (VK_RWIN, false)]), [Swallow, Toggle]);
        // Press 1 opens, press 2 closes, press 3 opens: every tap is a toggle, never a pass to Windows Start.
        let mut s = WinKey::default();
        let taps = run_from(&mut s, &[(VK_LWIN, true), (VK_LWIN, false), (VK_LWIN, true), (VK_LWIN, false), (VK_LWIN, true), (VK_LWIN, false)]);
        assert_eq!(taps, [Swallow, Toggle, Swallow, Toggle, Swallow, Toggle]);
        assert_eq!(s, WinKey::default());
    }

    #[test]
    fn auto_repeat_never_resets_the_chord() {
        assert_eq!(run(&[(VK_RWIN, true), (VK_RWIN, true), (VK_RWIN, true), (VK_RWIN, false)]), [Swallow, Swallow, Swallow, Toggle]);
        // Win held, E, then Win repeats: still a chord, so the release goes to Windows (no toggle).
        assert_eq!(run(&[(VK_LWIN, true), (E, true), (E, false), (VK_LWIN, true), (VK_LWIN, true), (VK_LWIN, false)]), [Swallow, ReplayWin, Pass, Pass, Pass, Pass]);
    }

    #[test]
    fn chords_replay_the_win_press_once_then_pass() {
        // Win+E, Win released last or first.
        assert_eq!(run(&[(VK_LWIN, true), (E, true), (E, false), (VK_LWIN, false)]), [Swallow, ReplayWin, Pass, Pass]);
        assert_eq!(run(&[(VK_LWIN, true), (E, true), (VK_LWIN, false), (E, false)]), [Swallow, ReplayWin, Pass, Pass]);
        // Win+Shift+S: the first other key replays Win, the rest pass.
        assert_eq!(run(&[(VK_LWIN, true), (SHIFT, true), (S, true), (S, false), (SHIFT, false), (VK_LWIN, false)]), [Swallow, ReplayWin, Pass, Pass, Pass, Pass]);
        // Shift held first, then Win+S (Win+Shift+S the other way round) and Ctrl+Win alone: Win is still ours.
        assert_eq!(run(&[(SHIFT, true), (VK_LWIN, true), (S, true), (S, false), (VK_LWIN, false), (SHIFT, false)]), [Pass, Swallow, ReplayWin, Pass, Pass, Pass]);
        // Both Win keys at once.
        assert_eq!(run(&[(VK_LWIN, true), (VK_RWIN, true), (VK_RWIN, false), (VK_LWIN, false)]), [Swallow, ReplayWin, Pass, Pass]);
        // A chord then a tap: the next press starts clean.
        assert_eq!(run(&[(VK_LWIN, true), (A, true), (A, false), (VK_LWIN, false), (VK_LWIN, true), (VK_LWIN, false)])[4..], [Swallow, Toggle]);
    }

    #[test]
    fn without_take_over_the_whole_press_is_windows() {
        let mut s = WinKey::default();
        let (s1, v1) = s.key(VK_LWIN, true, false);
        // `take_over` is only read on a fresh press: the repeat and the release follow the first answer.
        let (s2, v2) = s1.key(VK_LWIN, true, true);
        let (s3, v3) = s2.key(E, true, true);
        let (s4, v4) = s3.key(VK_LWIN, false, true);
        s = s4;
        assert_eq!([v1, v2, v3, v4], [Pass; 4]);
        assert_eq!(s, WinKey::default());
    }

    #[test]
    fn win_and_a_digit_opens_that_app_and_no_menu() {
        let mut s = WinKey::default();
        let mut feed = |vk: u32, down: bool| {
            let (next, v) = s.number(vk, down).unwrap_or_else(|| s.key(vk, down, true));
            s = next;
            v
        };
        // Win+1 held (auto-repeat), then 0 with Win still down: one app each, and the release opens nothing.
        let one = 0x31;
        let got = [(VK_LWIN, true), (one, true), (one, true), (one, false), (0x30, true), (0x30, false), (VK_LWIN, false)].map(|(vk, down)| feed(vk, down));
        assert_eq!(got, [Swallow, Number(1), Swallow, Swallow, Number(10), Swallow, Swallow]);
        // The next lone press is a tap again; Win+1 then E is still a shortcut; a digit alone is typed.
        let got = [(VK_LWIN, true), (VK_LWIN, false), (VK_LWIN, true), (one, true), (one, false), (E, true), (VK_LWIN, false), (one, true)].map(|(vk, down)| feed(vk, down));
        assert_eq!(got, [Swallow, Toggle, Swallow, Number(1), Swallow, ReplayWin, Pass, Pass]);
    }

    /// Live (sends Win + F24, which does nothing): a Win press sent from inside the hook counts as held right after.
    #[test]
    #[ignore]
    fn live_a_replayed_win_press_is_seen_at_once() {
        use windows::Win32::UI::WindowsAndMessaging::{CallNextHookEx, GetMessageW, KBDLLHOOKSTRUCT, MSG, PostQuitMessage, SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN};
        const F24: u16 = 0x87;
        static SEEN: AtomicU32 = AtomicU32::new(0);
        unsafe extern "system" fn hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
            unsafe {
                let info = &*(lp.0 as *const KBDLLHOOKSTRUCT);
                if code == 0 && info.vkCode == F24 as u32 {
                    if wp.0 as u32 == WM_KEYDOWN {
                        send(&[(VK_LWIN as u16, 0x5B, false, true)]);
                        SEEN.store(1 + held(VK_LWIN as u16) as u32, Ordering::SeqCst);
                    } else {
                        PostQuitMessage(0);
                    }
                }
                CallNextHookEx(None, code, wp, lp)
            }
        }
        unsafe {
            let h = SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook), None, 0).unwrap();
            std::thread::spawn(|| {
                std::thread::sleep(std::time::Duration::from_millis(200));
                send(&[(F24, 0, false, false), (F24, 0, true, false), (VK_LWIN as u16, 0x5B, true, true)]);
            });
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {}
            let _ = UnhookWindowsHookEx(h);
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!held(VK_LWIN as u16), "Win released");
        assert_eq!(SEEN.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn stray_events_are_untouched() {
        // Keys typed without Win, a key released while Win is held, a stray Win release.
        assert_eq!(run(&[(A, true), (A, false), (VK_LWIN, false)]), [Pass; 3]);
        assert_eq!(run(&[(A, true), (VK_LWIN, true), (A, false), (VK_LWIN, false)]), [Pass, Swallow, Pass, Toggle]);
    }

    #[test]
    fn only_the_start_and_search_hosts_count_as_native_start() {
        assert!(is_start_host(r"C:\Windows\SystemApps\Microsoft.Windows.StartMenuExperienceHost_cw5n1h2txyewy\StartMenuExperienceHost.exe"));
        assert!(is_start_host("SearchHost.exe") && is_start_host("searchapp.exe"));
        assert!(!is_start_host(r"C:\Windows\explorer.exe") && !is_start_host("lucent-obsidian.exe") && !is_start_host(""));
    }

    #[test]
    fn injected_events_are_not_fed_to_the_machine() {
        use windows::Win32::UI::WindowsAndMessaging::LLKHF_INJECTED;
        // Our own replayed Win press (and the VK_MASK tap) cannot turn a held-back press into a chord.
        let feed = |s: &mut WinKey, vk: u32, down: bool, flags: u32| -> Verdict {
            let (next, v) = s.event(vk, down, flags, true);
            *s = next;
            v
        };
        let mut s = WinKey::default();
        assert_eq!(feed(&mut s, VK_LWIN, true, 0), Swallow);
        assert_eq!(feed(&mut s, VK_MASK as u32, true, LLKHF_INJECTED.0), Pass);
        assert_eq!(feed(&mut s, VK_LWIN, true, LLKHF_INJECTED.0), Pass);
        assert_eq!(s, WinKey { down: VK_LWIN, ..WinKey::default() });
        assert_eq!(feed(&mut s, VK_LWIN, false, 0), Toggle);
        // Win+E with the replayed Win press coming back through the hook.
        assert_eq!(feed(&mut s, VK_LWIN, true, 0), Swallow);
        assert_eq!(feed(&mut s, E, true, 0), ReplayWin);
        assert_eq!(feed(&mut s, VK_LWIN, true, LLKHF_INJECTED.0), Pass);
        assert_eq!(feed(&mut s, VK_LWIN, false, 0), Pass);
    }
}
