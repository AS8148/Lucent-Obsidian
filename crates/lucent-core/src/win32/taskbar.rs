//! Non-destructive Windows taskbar replacement.
//!
//! Safety invariants:
//! * The original AppBar state is captured once, before any modification, and mirrored to
//!   `%APPDATA%\lucent\taskbar_state.json` so a hard-killed session can be repaired on next launch.
//! * `restore()` is idempotent, lock-free on the hot path and safe to call from panic hooks,
//!   console handlers and session-end messages.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::UI::Shell::{
    ABM_GETSTATE, ABM_SETSTATE, ABS_ALWAYSONTOP, ABS_AUTOHIDE, APPBARDATA, SHAppBarMessage,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, GW_OWNER, GetShellWindow, GetWindow, IsWindowVisible, PostMessageW, SW_HIDE, SW_SHOWNA, ShowWindow, WM_CLOSE,
};
use windows::core::{BOOL, w};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskbarMode {
    /// Leave the Windows taskbar untouched.
    Native,
    /// Force ABS_AUTOHIDE so the native taskbar collapses off-screen.
    AutoHide,
    /// ABS_AUTOHIDE (reclaims the work area) + SW_HIDE on every tray window.
    CompletelyHidden,
}

impl TaskbarMode {
    pub fn parse(value: &str) -> TaskbarMode {
        match value {
            "native" => TaskbarMode::Native,
            "completely_hidden" => TaskbarMode::CompletelyHidden,
            _ => TaskbarMode::AutoHide,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct PersistedState {
    original_state: u32,
}

/// `u32::MAX` means "not captured yet".
static ORIGINAL_STATE: AtomicU32 = AtomicU32::new(u32::MAX);
static MODIFIED: AtomicBool = AtomicBool::new(false);
/// 0 = native, 1 = auto_hide, 2 = completely_hidden
static CURRENT_MODE: AtomicI64 = AtomicI64::new(0);
/// Latched by `restore_for_exit`: once lucent is quitting nothing may hide the taskbar again
/// (the state file is already gone, so a later hard kill could not repair it).
static QUITTING: AtomicBool = AtomicBool::new(false);

fn state_file() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|appdata| PathBuf::from(appdata).join("lucent").join("taskbar_state.json"))
}

fn persist_original(state: u32) {
    if let Some(path) = state_file() {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(json) = serde_json::to_string(&PersistedState { original_state: state }) {
            let _ = std::fs::write(path, json);
        }
    }
}

fn clear_persisted() {
    if let Some(path) = state_file() {
        let _ = std::fs::remove_file(path);
    }
}

fn read_persisted() -> Option<u32> {
    let path = state_file()?;
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str::<PersistedState>(&text).ok().map(|p| p.original_state)
}

/// Explorer's own `Shell_TrayWnd`. Lucent's tray host (`tray_host`) and other shells own windows of that class too,
/// above it: the real one belongs to the desktop's process.
pub fn primary() -> Option<HWND> {
    let shell = unsafe { GetShellWindow() };
    let shell_pid = if shell.is_invalid() { 0 } else { super::apps_enum::window_pid(shell) };
    let mut after: Option<HWND> = None;
    // Bounded like the loop below.
    for _ in 0..16 {
        let hwnd = unsafe { FindWindowExW(None, after, w!("Shell_TrayWnd"), None) }.ok().filter(|h| !h.is_invalid())?;
        if shell_pid != 0 && super::apps_enum::window_pid(hwnd) == shell_pid {
            return Some(hwnd);
        }
        after = Some(hwnd);
    }
    None
}

/// Lucent stands in for the taskbar (hidden or auto-hidden) and is not quitting.
pub fn replaced() -> bool {
    !QUITTING.load(Ordering::SeqCst) && CURRENT_MODE.load(Ordering::SeqCst) != 0
}

/// Primary `Shell_TrayWnd` followed by every `Shell_SecondaryTrayWnd`.
pub fn find_taskbars() -> Vec<HWND> {
    let mut out = Vec::new();
    unsafe {
        out.extend(primary());
        let mut after: Option<HWND> = None;
        // Bounded loop: no machine has more than a few dozen monitors.
        for _ in 0..64 {
            match FindWindowExW(None, after, w!("Shell_SecondaryTrayWnd"), None) {
                Ok(hwnd) if !hwnd.is_invalid() => {
                    out.push(hwnd);
                    after = Some(hwnd);
                }
                _ => break,
            }
        }
    }
    out
}

fn appbar_data() -> APPBARDATA {
    let primary = primary().unwrap_or_default();
    APPBARDATA {
        cbSize: std::mem::size_of::<APPBARDATA>() as u32,
        hWnd: primary,
        uCallbackMessage: 0,
        uEdge: 0,
        rc: RECT::default(),
        lParam: LPARAM(0),
    }
}

pub fn get_state() -> u32 {
    let mut abd = appbar_data();
    unsafe { SHAppBarMessage(ABM_GETSTATE, &mut abd) as u32 }
}

fn set_state(state: u32) {
    let mut abd = appbar_data();
    abd.lParam = LPARAM(state as isize);
    unsafe {
        SHAppBarMessage(ABM_SETSTATE, &mut abd);
    }
}

/// Auto-hide on / off as asked, sent only when it really changes: each ABM_SETSTATE resizes the work area and
/// Explorer re-flows the desktop icons (« mes raccourcis se mélangent »). The icons are put back where they were,
/// on a short thread, or before returning when `wait` (quit, guardian: the process ends right after).
fn change_state(state: u32, wait: bool) {
    if get_state() & ABS_AUTOHIDE == state & ABS_AUTOHIDE {
        return;
    }
    let icons = super::desktop_icons::snapshot();
    set_state(state);
    let Some(icons) = icons else { return };
    if wait {
        icons.settle(&[150, 450]);
    } else {
        let _ = std::thread::Builder::new().name("lucent-icons-settle".into()).spawn(move || icons.settle(&[250, 800, 2000]));
    }
}

fn show_all() {
    for hwnd in find_taskbars() {
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNA);
        }
    }
}

fn hide_all() {
    for hwnd in find_taskbars() {
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
}

/// Used by the guardian process after lucent died: if the state file still exists, lucent never
/// restored, so put the taskbar back exactly as it was. Returns true when a repair happened.
pub fn repair_from_persisted() -> bool {
    match read_persisted() {
        Some(previous) => {
            show_all();
            change_state(previous, true);
            // Explorer already gone (shutdown): it never got the state, the next launch's `init` applies it.
            if shell_running() {
                clear_persisted();
            }
            true
        }
        None => false,
    }
}

/// Must run before any modification. If a previous session crashed without restoring,
/// repair the taskbar using the persisted original and keep that as the true original.
pub fn init() {
    if let Some(previous) = read_persisted() {
        show_all();
        change_state(previous, false);
        ORIGINAL_STATE.store(previous, Ordering::SeqCst);
    } else {
        let state = get_state();
        ORIGINAL_STATE.store(state & (ABS_AUTOHIDE | ABS_ALWAYSONTOP), Ordering::SeqCst);
    }
}

fn capture_original_once() -> u32 {
    let mut original = ORIGINAL_STATE.load(Ordering::SeqCst);
    if original == u32::MAX {
        original = get_state() & (ABS_AUTOHIDE | ABS_ALWAYSONTOP);
        ORIGINAL_STATE.store(original, Ordering::SeqCst);
    }
    original
}

pub fn apply(mode: TaskbarMode) {
    if QUITTING.load(Ordering::SeqCst) && mode != TaskbarMode::Native {
        return;
    }
    match mode {
        TaskbarMode::Native => {
            restore();
            CURRENT_MODE.store(0, Ordering::SeqCst);
        }
        TaskbarMode::AutoHide => {
            let original = capture_original_once();
            persist_original(original);
            MODIFIED.store(true, Ordering::SeqCst);
            CURRENT_MODE.store(1, Ordering::SeqCst);
            show_all();
            change_state(ABS_AUTOHIDE | (original & ABS_ALWAYSONTOP), false);
        }
        TaskbarMode::CompletelyHidden => {
            let original = capture_original_once();
            persist_original(original);
            MODIFIED.store(true, Ordering::SeqCst);
            CURRENT_MODE.store(2, Ordering::SeqCst);
            change_state(ABS_AUTOHIDE | (original & ABS_ALWAYSONTOP), false);
            hide_all();
        }
    }
}

/// Re-apply the current mode (Explorer restarted, or the shell re-showed a hidden tray).
pub fn reapply() {
    match CURRENT_MODE.load(Ordering::SeqCst) {
        1 => apply(TaskbarMode::AutoHide),
        2 => apply(TaskbarMode::CompletelyHidden),
        _ => {}
    }
}

/// In `completely_hidden` mode Windows re-shows the tray when Start opens; hide it again.
pub fn enforce_hidden() {
    if QUITTING.load(Ordering::SeqCst) || CURRENT_MODE.load(Ordering::SeqCst) != 2 {
        return;
    }
    for hwnd in find_taskbars() {
        unsafe {
            if IsWindowVisible(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
        }
    }
}

/// Explorer turned auto-hide off by itself while the mode Lucent holds wants it on. It does that as it re-docks its
/// taskbars after the screens changed (DisplayPort screens drop out for a few seconds when they wake up): back on its
/// screen, the main taskbar finds a secondary one still registered as that edge's auto-hide bar from where it stood in
/// between, gives auto-hide up and says so in a box (« Une barre d'outils est déjà masquée sur ce côté de l'écran »,
/// measured 2026-12-15). The hidden taskbar then keeps its space reserved.
pub fn auto_hide_dropped() -> bool {
    !QUITTING.load(Ordering::SeqCst) && matches!(CURRENT_MODE.load(Ordering::SeqCst), 1 | 2) && get_state() & ABS_AUTOHIDE == 0
}

/// Closes that box, as its only button (OK) would: a dialog of Explorer's owned by one of its taskbars. Only meant for
/// right after Explorer gave auto-hide up (`auto_hide_dropped`). True when one was closed.
pub fn close_auto_hide_box() -> bool {
    struct Ctx {
        trays: Vec<isize>,
        closed: bool,
    }
    unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lparam.0 as *mut Ctx) };
        let owner = unsafe { GetWindow(hwnd, GW_OWNER) }.map_or(0, |o| o.0 as isize);
        if owner != 0 && ctx.trays.contains(&owner) && unsafe { IsWindowVisible(hwnd) }.as_bool() && super::dock::class_name(hwnd) == "#32770" {
            ctx.closed |= unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) }.is_ok();
        }
        BOOL(1)
    }
    let mut ctx = Ctx { trays: find_taskbars().iter().map(|h| h.0 as isize).collect(), closed: false };
    if ctx.trays.is_empty() {
        return false;
    }
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut ctx as *mut Ctx as isize));
    }
    ctx.closed
}

/// Restore for good: the process is exiting.
pub fn restore_for_exit() {
    QUITTING.store(true, Ordering::SeqCst);
    if MODIFIED.load(Ordering::SeqCst) {
        // A normal quit has time to keep the desktop icons in place; restore() below stays the plain, instant path.
        show_all();
        let original = ORIGINAL_STATE.load(Ordering::SeqCst);
        if original != u32::MAX {
            change_state(original, true);
        }
    }
    restore();
}

/// Lucent is exiting: nothing may hide the taskbar or reserve screen space again.
pub fn quitting() -> bool {
    QUITTING.load(Ordering::SeqCst)
}

/// The exit was called off (an update whose installer never started): `apply` works again.
pub fn cancel_quit() {
    QUITTING.store(false, Ordering::SeqCst);
}

/// Unconditional, idempotent restoration of the native taskbar (and of the full work area: « Réserver l'espace »).
pub fn restore() {
    let reserved = super::appbar::reserving();
    let modified = MODIFIED.load(Ordering::SeqCst);
    let original = ORIGINAL_STATE.load(Ordering::SeqCst);
    // Only when it differs: a needless ABM_SETSTATE still makes Explorer re-flow the desktop icons.
    let flips = modified && original != u32::MAX && get_state() & ABS_AUTOHIDE != original & ABS_AUTOHIDE;
    // Both change the work area and Explorer re-flows the desktop icons: read where they are first (« Lucent is
    // messing up my desktop icons »). Not on the way out, where `restore_for_exit` already kept them.
    let icons = if (reserved || flips) && !QUITTING.load(Ordering::SeqCst) { super::desktop_icons::snapshot() } else { None };
    super::appbar::release_all();
    show_all();
    let mut applied = true;
    if MODIFIED.swap(false, Ordering::SeqCst) {
        if flips {
            set_state(original);
        }
        // No shell to take it (Explorer already closed at shutdown, or crashed): it keeps auto-hide on and the next
        // launch would read "on" as the user's own setting, so Windows' « Automatically hide the taskbar » came back
        // on after every restart (#19). The file stays and the next launch's `init` restores the real original.
        applied = shell_running();
    }
    CURRENT_MODE.store(0, Ordering::SeqCst);
    if applied {
        clear_persisted();
    }
    if let Some(icons) = icons {
        let _ = std::thread::Builder::new().name("lucent-icons-settle".into()).spawn(move || icons.settle(&[250, 800, 2000]));
    }
}

/// Explorer's taskbar exists: an ABM_SETSTATE sent now reaches the shell.
fn shell_running() -> bool {
    !find_taskbars().is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win32::desktop_icons::{Layout, snapshot};

    /// Each icon as its (column, row) cell: with « Align to grid » Explorer re-spaces the rows to the new height
    /// (149 -> 155 px seen here), so pixels change while the arrangement does not.
    fn cells(l: &Layout) -> Vec<(usize, usize)> {
        let p = l.positions();
        let rank = |v: Vec<i32>| {
            let mut u = v.clone();
            u.sort();
            u.dedup();
            v.iter().map(|x| u.binary_search(x).unwrap()).collect::<Vec<_>>()
        };
        let (xs, ys) = (rank(p.iter().map(|q| q.0).collect()), rank(p.iter().map(|q| q.1).collect()));
        xs.into_iter().zip(ys).collect()
    }

    /// Live: flips auto-hide off and back on this PC (the taskbar shows for a moment): every desktop icon keeps its
    /// cell after each flip, and a displaced icon is put back. State and icons are restored at the end.
    #[test]
    #[ignore]
    fn live_desktop_icons_survive_an_auto_hide_flip() {
        let original = get_state();
        let before = snapshot().expect("desktop icons readable");
        let wait = || std::thread::sleep(std::time::Duration::from_millis(1500));
        change_state(original ^ ABS_AUTOHIDE, true);
        wait();
        let flipped = snapshot().map(|l| cells(&l)).unwrap_or_default();
        change_state(original, true);
        wait();
        let back = snapshot().expect("readable");
        set_state(original);
        before.reapply();
        let restored = snapshot().expect("readable");
        assert_eq!(flipped, cells(&before), "icons changed cells after the first flip");
        assert_eq!(cells(&back), cells(&before), "icons changed cells after flipping back");
        assert_eq!(restored.positions(), before.positions(), "reapply puts every icon back exactly");
        println!("{} icons kept their cells through both flips", before.positions().len());
    }
}
