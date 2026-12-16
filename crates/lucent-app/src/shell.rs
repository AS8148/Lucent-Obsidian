//! Process-level safety, all of it lucent-core's (the Tauri app's) code: the guardian entry point, the single-instance
//! mutex, the sentinel (Ctrl+Alt+Shift+R, session end, graceful `taskkill`, Explorer restarts, foreground changes) and
//! the taskbar engine with its crash-proof restore.
//!
//! The Windows taskbar is touched only with `--hide-taskbar` (and never while the Tauri Lucent runs: both would fight
//! over it). Then: the original state is captured and persisted before any change (`taskbar::init`), the guardian
//! process repairs it after a hard kill, the panic hook and console handler restore it, and `TaskbarGuard` restores it
//! on every way out of `main` (normal exit, error, unwinding).

use std::sync::Arc;
use std::time::{Duration, Instant};

use lucent_core::win32::dock::{DockEdge, MonitorRect};
use lucent_core::win32::guardian::{self, GUARDIAN_FLAG, OPTIMIZED_MUTEX, SingleInstanceGuard, TAURI_MUTEX};
use lucent_core::win32::sentinel::{self, SentinelEvent};
use lucent_core::win32::taskbar::{self, TaskbarMode};
use lucent_core::win32::{appbar, exit_log};
use parking_lot::Mutex;
use winit::event_loop::EventLoopProxy;

/// What the sentinel tells the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// Restore and quit: the emergency hotkey (the sentinel already restored), session end, WM_CLOSE on the sentinel.
    Quit,
    /// Explorer came back: hide its new taskbar again, register the bands again.
    TaskbarRecreated,
    /// The session moved to or back from Remote Desktop: the bars and their bands are made again.
    SessionReturned,
    /// Another window took the foreground: the fullscreen check runs now.
    Foreground,
    /// A window changed size/zoom/minimize state: the dock watcher checks now.
    WindowState,
    /// The PC woke from sleep: the bars are made again.
    Resumed,
    /// Opt-in Alt+Space hotkey (`searchHotkey`): toggle Lucent search on the cursor's screen.
    SearchHotkey,
    /// A volume arrived or left (`WM_DEVICECHANGE`): refresh the USB widget immediately when active.
    DevicesChanged,
    /// Laptop panel brightness changed outside Lucent (`PBT_POWERSETTINGCHANGE`): refresh brightness when active.
    BrightnessChanged,
}

/// `lucent-obsidian --lucent-guardian <pid>`: the guardian copy of this exe (started by `guardian::spawn`). Runs it and
/// returns true when this process is one.
pub fn run_guardian() -> bool {
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() != Some(GUARDIAN_FLAG) {
        return false;
    }
    if let Some(pid) = args.next().and_then(|p| p.parse().ok()) {
        guardian::run(pid);
    }
    true
}

/// One native dock per session: `None` when another lucent-obsidian holds the mutex (the caller exits quietly).
pub fn single_instance() -> Option<SingleInstanceGuard> {
    guardian::acquire_single_instance(OPTIMIZED_MUTEX)
}

/// `lucent-obsidian --quit`: close the copy that is running (the installer runs it before replacing the exe).
pub const QUIT_FLAG: &str = "--quit";
/// What this app replaces: `--quit` closes those too (Lucent 2.x, then this exe's own former name).
const FORMER_EXES: [&str; 2] = ["lucent.exe", "lucent-optimized.exe"];

/// Posts WM_CLOSE to the sentinel of every other process running this same exe (a graceful `taskkill` aimed at the
/// sentinel, so an open Settings window cannot swallow it): each one restores the taskbar and quits. One still running
/// after `wait` is ended (its guardian restores the taskbar). True once no other process of this exe is left (guardian
/// and Win key helper included, 5 s more). Lucent 2.x has the same sentinel and the same helpers.
pub fn quit_running(wait: std::time::Duration) -> bool {
    use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, WAIT_OBJECT_0, WPARAM};
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, QueryFullProcessImageNameW, WaitForSingleObject};
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetWindowThreadProcessId, PostMessageW, WM_CLOSE};
    use windows::core::{PWSTR, w};
    let own = std::env::current_exe().ok().and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()));
    let me = std::process::id();
    let mut handles = Vec::new();
    unsafe {
        let mut prev: Option<HWND> = None;
        while let Ok(hwnd) = FindWindowExW(None, prev, w!("LucentSentinelWindow"), None) {
            prev = Some(hwnd);
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == 0 || pid == me {
                continue;
            }
            let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE | PROCESS_TERMINATE, false, pid) else { continue };
            let mut buf = [0u16; 1024];
            let mut len = buf.len() as u32;
            let name = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len)
                .ok()
                .map(|_| String::from_utf16_lossy(&buf[..len as usize]).rsplit('\\').next().unwrap_or_default().to_lowercase());
            if name.is_some() && (name == own || name.as_deref().is_some_and(|n| FORMER_EXES.contains(&n))) {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                handles.push(h);
            } else {
                let _ = CloseHandle(h);
            }
        }
        let until = std::time::Instant::now() + wait;
        for h in handles {
            let left = until.saturating_duration_since(std::time::Instant::now()).as_millis() as u32;
            if WaitForSingleObject(h, left) != WAIT_OBJECT_0 {
                // Hung: end the app process only. Its guardian (same exe, no window) sees it die, restores the
                // taskbar from taskbar_state.json and exits; killing the guardian too would skip that repair.
                exit_log("lucent-obsidian: --quit timed out, ending the app process (the guardian restores)");
                let _ = windows::Win32::System::Threading::TerminateProcess(h, 1);
            }
            let _ = CloseHandle(h);
        }
    }
    // The guardian and the Win key helper end on their own once the app is gone.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let left: Vec<u32> = own.as_deref().into_iter().chain(FORMER_EXES).flat_map(|n| same_exe_pids(Some(n), me)).collect();
        if left.is_empty() {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            exit_log(&format!("lucent-obsidian: --quit, still running: {left:?}"));
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// Other processes running an exe named `name` (lower case), this one excluded.
fn same_exe_pids(name: Option<&str>, me: u32) -> Vec<u32> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS};
    let Some(name) = name else { return Vec::new() };
    let mut out = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            let exe = String::from_utf16_lossy(&e.szExeFile[..e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len())]).to_lowercase();
            if exe == name && e.th32ProcessID != me {
                out.push(e.th32ProcessID);
            }
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    out
}

/// Start the sentinel; its events reach the event loop through `proxy`.
pub fn start_sentinel<E: From<Event> + 'static + Send + std::fmt::Debug>(proxy: EventLoopProxy<E>) {
    let proxy = Arc::new(Mutex::new(proxy));
    sentinel::start(Box::new(move |event| {
        let ev = match event {
            SentinelEvent::EmergencyRestore => {
                exit_log("lucent-obsidian: Ctrl+Alt+Shift+R");
                Event::Quit
            }
            SentinelEvent::SessionEnding | SentinelEvent::CloseRequested => {
                exit_log(&format!("lucent-obsidian: sentinel {event:?}"));
                // Restored right here: the session may end before the event loop gets to it.
                if taskbar_modified() {
                    taskbar::restore_for_exit();
                }
                Event::Quit
            }
            SentinelEvent::TaskbarRecreated => Event::TaskbarRecreated,
            SentinelEvent::SessionReturned => {
                exit_log("lucent-obsidian: session moved to or back from Remote Desktop");
                Event::SessionReturned
            }
            SentinelEvent::ForegroundChanged(_) => Event::Foreground,
            SentinelEvent::WindowStateChanged => Event::WindowState,
            SentinelEvent::Resumed => {
                exit_log("lucent-obsidian: woke from sleep");
                Event::Resumed
            }
            SentinelEvent::SearchHotkey => Event::SearchHotkey,
            SentinelEvent::DevicesChanged => Event::DevicesChanged,
            SentinelEvent::BrightnessChanged(_) => Event::BrightnessChanged,
            _ => return,
        };
        let _ = proxy.lock().send_event(ev.into());
    }));
}

static HIDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn taskbar_modified() -> bool {
    HIDING.load(std::sync::atomic::Ordering::SeqCst)
}

/// After a screen changed, Explorer re-docks its taskbars and may give auto-hide up on the way
/// (`taskbar::auto_hide_dropped`): watched this long (Explorer is done within seconds).
const SCREENS_WATCH: Duration = Duration::from_secs(30);
/// Auto-hide is put back once no screen nor work area changed for this long: sooner, a taskbar still on its way to its
/// new place makes Explorer refuse again.
const SCREENS_STILL: Duration = Duration::from_secs(3);
/// Put back at most this many times per change of the screens: Explorer refusing every time must not become a stream
/// of boxes.
const MAX_PUT_BACK: u8 = 2;
/// Explorer's box can come a moment after it gave auto-hide up: still closed this long after auto-hide was put back.
const LATE_BOX: Duration = Duration::from_secs(5);

/// Owns the Windows taskbar while lucent-obsidian hides it. Dropping it gives everything back (the taskbar, its
/// auto-hide state, the work areas).
pub struct TaskbarGuard {
    mode: TaskbarMode,
    applied: bool,
    /// The last change of a screen itself (gone, back, moved) while it is watched, the last change of anything on the
    /// screens (work areas included), and the times auto-hide was put back since that screen change (the last one).
    screens_at: Option<Instant>,
    still_since: Instant,
    put_back: u8,
    put_back_at: Option<Instant>,
}

impl TaskbarGuard {
    /// Arms the taskbar engine (repairs a previous crash's leftovers, records the original state) and the guardian,
    /// but changes nothing yet: `apply` runs once the dock is on screen. `None` when the Tauri Lucent runs.
    pub fn arm(mode: &str) -> Option<TaskbarGuard> {
        if guardian::instance_running(TAURI_MUTEX) {
            eprintln!("lucent-obsidian: Lucent (Tauri) is running and owns the taskbar: --hide-taskbar ignored");
            return None;
        }
        guardian::install_crash_guards();
        // Dropping the previous guard (the mode changed in Settings) latched « quitting », which refuses every hide.
        taskbar::cancel_quit();
        taskbar::init();
        appbar::repair_from_persisted();
        guardian::spawn();
        HIDING.store(true, std::sync::atomic::Ordering::SeqCst);
        Some(TaskbarGuard { mode: TaskbarMode::parse(mode), applied: false, screens_at: None, still_since: Instant::now(), put_back: 0, put_back_at: None })
    }

    /// The dock is up: hide / auto-hide the taskbar now (once).
    pub fn apply(&mut self) {
        if !self.applied {
            self.applied = true;
            exit_log(&format!("lucent-obsidian: taskbar mode {:?}", self.mode));
            taskbar::apply(self.mode);
        }
    }

    /// The mode was applied, « native » (which hides nothing) included.
    pub fn applied(&self) -> bool {
        self.applied
    }

    /// True while the Windows taskbar is out of the way (the docks then use the whole monitor).
    pub fn hides(&self) -> bool {
        self.applied && self.mode != TaskbarMode::Native
    }

    /// « Réserver l'espace »: one band per dock, `logical` px tall at the bottom of each monitor (none = give it back).
    /// One band per dock, each at its own edge (a screen's bar may sit elsewhere).
    pub fn set_bands(&self, bands: Vec<(MonitorRect, f64, f64, DockEdge)>) {
        appbar::set_bands(bands.into_iter().map(|(m, logical, scale, edge)| appbar::Band::new(m, edge, logical, scale)).collect());
    }

    /// Explorer restarted.
    pub fn explorer_restarted(&self) {
        if self.applied {
            taskbar::reapply();
            appbar::explorer_restarted();
        }
    }

    /// The screens changed (`screen`: a screen itself went, came back or moved; else only a work area). Explorer
    /// re-docks its taskbars meanwhile: `enforce` watches what it does to auto-hide.
    pub fn screens_changed(&mut self, screen: bool) {
        self.still_since = Instant::now();
        if screen {
            self.screens_at = Some(Instant::now());
            self.put_back = 0;
        }
    }

    /// The 500 ms watcher: Windows re-shows a hidden tray when Start opens. After a screen changed, Explorer may give
    /// auto-hide up: its box is closed at once, and auto-hide put back once the screens are still.
    pub fn enforce(&mut self) {
        if !self.applied {
            return;
        }
        // Not behind a game: a window shown or hidden there can take its cursor lock away.
        if !lucent_core::win32::dock::gaming() {
            taskbar::enforce_hidden();
        }
        appbar::verify_reserved();
        if self.screens_at.is_some_and(|at| at.elapsed() > SCREENS_WATCH) {
            self.screens_at = None;
        }
        if self.screens_at.is_none() || !self.hides() {
            return;
        }
        let dropped = taskbar::auto_hide_dropped();
        if (dropped || self.put_back_at.is_some_and(|at| at.elapsed() < LATE_BOX)) && taskbar::close_auto_hide_box() {
            exit_log("lucent-obsidian: Explorer gave auto-hide up after the screens changed, its box closed");
        }
        if dropped && self.still_since.elapsed() >= SCREENS_STILL && self.put_back < MAX_PUT_BACK {
            self.put_back += 1;
            self.put_back_at = Some(Instant::now());
            exit_log("lucent-obsidian: auto-hide put back after the screens changed");
            taskbar::reapply();
        }
    }
}

impl Drop for TaskbarGuard {
    fn drop(&mut self) {
        taskbar::restore_for_exit();
        HIDING.store(false, std::sync::atomic::Ordering::SeqCst);
        exit_log("lucent-obsidian: taskbar restored");
    }
}
