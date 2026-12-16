//! Raw Win32 for the dock window: overlay styles, capture exclusion, monitor work areas, placement.
//! Same rule as the Tauri dock (`window_manager::prepare_overlay`): styles are set once with raw calls and
//! never through the toolkit's flag setters afterwards (winit, like tao, rewrites styles from its own flags).

use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, HMONITOR, MONITORINFO};
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetCursorPos, GetWindowLongPtrW, HWND_TOPMOST, LWA_ALPHA, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOZORDER, SetForegroundWindow, SetLayeredWindowAttributes, SetWindowDisplayAffinity,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, WDA_EXCLUDEFROMCAPTURE, WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
};

/// Never in Alt+Tab or the taskbar, never activated by a click, click-through. Layered + LWA_ALPHA 255 is what
/// makes WS_EX_TRANSPARENT pass clicks to other processes' windows; the content is still the DirectComposition
/// swapchain (no UpdateLayeredWindow anywhere).
pub fn overlay_ex_style(ex: isize) -> isize {
    (ex | (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0 | WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0) as isize) & !(WS_EX_APPWINDOW.0 as isize)
}

/// A bare popup: winit keeps WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX on an undecorated window
/// (it only hides the frame through WM_NCCALCSIZE), which is what lets Windows paint a caption on it.
pub fn overlay_style(style: u32) -> u32 {
    use windows::Win32::UI::WindowsAndMessaging::{WS_CAPTION, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_THICKFRAME};
    (style & !(WS_CAPTION.0 | WS_SYSMENU.0 | WS_THICKFRAME.0 | WS_MINIMIZEBOX.0 | WS_MAXIMIZEBOX.0)) | WS_POPUP.0
}

pub fn prepare(hwnd: HWND, exclude_from_capture: bool) {
    use windows::Win32::UI::Shell::SetWindowSubclass;
    use windows::Win32::UI::WindowsAndMessaging::{GWL_STYLE, SWP_FRAMECHANGED, SWP_NOMOVE, SWP_NOSIZE};
    unsafe {
        // Before anything else: the subclass that keeps Windows from painting a caption band (see `overlay_proc`).
        let _ = SetWindowSubclass(hwnd, Some(overlay_proc), OVERLAY_SUBCLASS, 0);
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        if overlay_style(style) != style {
            SetWindowLongPtrW(hwnd, GWL_STYLE, overlay_style(style) as i32 as isize);
            let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let wanted = overlay_ex_style(ex);
        if wanted != ex {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, wanted);
        }
        let _ = SetLayeredWindowAttributes(hwnd, Default::default(), 255, LWA_ALPHA);
        // A theming tool sets its blur whenever it notices the window: cleared again every second (`overlay_proc`).
        let _ = windows::Win32::UI::WindowsAndMessaging::SetTimer(Some(hwnd), OVERLAY_SUBCLASS, 1000, None);
        // Right away, before the first present: DXGI must see the desktop behind the glass, never the glass.
        if exclude_from_capture {
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        }
    }
}

pub fn is_visible(hwnd: HWND) -> bool {
    unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(hwnd) }.as_bool()
}

pub fn show_no_activate(hwnd: HWND) {
    show_at_level(hwnd, true);
}

pub fn show_at_level(hwnd: HWND, topmost: bool) {
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        // STARTF_USESHOWWINDOW can override the first ShowWindow on a hidden launch.
        if !is_visible(hwnd) {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
    }
    set_topmost(hwnd, topmost);
}

pub fn set_topmost(hwnd: HWND, topmost: bool) {
    use windows::Win32::UI::WindowsAndMessaging::{HWND_NOTOPMOST, SWP_NOMOVE, SWP_NOSIZE};
    let order = if topmost { HWND_TOPMOST } else { HWND_NOTOPMOST };
    unsafe { let _ = SetWindowPos(hwnd, Some(order), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE); }
}

/// Windows' own taskbar on Windows auto-hide (`--hide-taskbar` off) raises itself to the top of the topmost band
/// as it slides in, then stays over the dock. When a visible `Shell_TrayWnd` / `Shell_SecondaryTrayWnd` overlapping
/// `dock_rect` sits above the dock, the dock goes back right above it (still under a Lucent panel or toast above the
/// tray). Async: the watcher thread never waits on the UI thread. True when the dock moved.
pub fn keep_above_taskbar(dock: HWND, dock_rect: RECT) -> bool {
    if lucent_core::win32::dock::gaming() {
        return false;
    }
    use windows::Win32::UI::WindowsAndMessaging::{GW_HWNDPREV, GetClassNameW, GetWindow, GetWindowRect, IsWindowVisible, SWP_ASYNCWINDOWPOS, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE};
    let is_tray = |w: HWND| {
        let mut buf = [0u16; 32];
        let n = unsafe { GetClassNameW(w, &mut buf) } as usize;
        matches!(String::from_utf16_lossy(&buf[..n]).as_str(), "Shell_TrayWnd" | "Shell_SecondaryTrayWnd")
    };
    let overlaps = |w: HWND| {
        let mut r = RECT::default();
        unsafe { GetWindowRect(w, &mut r) }.is_ok() && r.left < dock_rect.right && dock_rect.left < r.right && r.top < dock_rect.bottom && dock_rect.top < r.bottom
    };
    let prev = |w: HWND| unsafe { GetWindow(w, GW_HWNDPREV) }.ok().filter(|h| !h.is_invalid());
    // The topmost band above a dock holds a handful of windows; 32 is plenty.
    let mut w = dock;
    for _ in 0..32 {
        let Some(above) = prev(w) else { return false };
        w = above;
        if is_tray(w) && unsafe { IsWindowVisible(w) }.as_bool() && overlaps(w) {
            let after = prev(w).unwrap_or(HWND_TOPMOST);
            let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_ASYNCWINDOWPOS;
            let _ = unsafe { SetWindowPos(dock, Some(after), 0, 0, 0, 0, flags) };
            return true;
        }
    }
    false
}

/// Minimized by « Show desktop » / Win+M / minimize-all: a dock never stays minimized, it comes back where it was.
pub fn restore_if_minimized(hwnd: HWND, r: RECT) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::IsIconic;
    if !unsafe { IsIconic(hwnd) }.as_bool() {
        return false;
    }
    show_no_activate(hwnd);
    place(hwnd, r);
    true
}

const OVERLAY_SUBCLASS: usize = 0x4C44; // "LD"

/// Takes off any blur Windows paints behind this window. Lucent never asks for one, but theming tools give acrylic to
/// every window, and the dock's is screen-wide and mostly empty: half the screen was blurred. Cutting the window with
/// SetWindowRgn does not help, acrylic ignores the region (measured on build 26300).
fn clear_foreign_blur(hwnd: HWND) {
    use windows::Win32::Graphics::Dwm::{DWM_BB_ENABLE, DWM_BLURBEHIND, DWMSBT_NONE, DWMWA_SYSTEMBACKDROP_TYPE, DwmEnableBlurBehindWindow, DwmExtendFrameIntoClientArea, DwmSetWindowAttribute};
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    use windows::Win32::UI::Controls::MARGINS;
    use windows::core::{BOOL, s, w};
    /// WINDOWCOMPOSITIONATTRIBDATA (undocumented, hence resolved at run time).
    #[repr(C)]
    struct Attribute {
        id: u32,
        data: *mut core::ffi::c_void,
        size: usize,
    }
    type SetAttribute = unsafe extern "system" fn(HWND, *mut Attribute) -> BOOL;
    static SET: std::sync::OnceLock<Option<SetAttribute>> = std::sync::OnceLock::new();
    const WCA_ACCENT_POLICY: u32 = 19;
    unsafe {
        let set = SET.get_or_init(|| {
            let f = GetProcAddress(GetModuleHandleW(w!("user32.dll")).ok()?, s!("SetWindowCompositionAttribute"))?;
            Some(std::mem::transmute::<unsafe extern "system" fn() -> isize, SetAttribute>(f))
        });
        if let Some(set) = set {
            // ACCENT_POLICY, all zero = ACCENT_DISABLED.
            let mut accent = [0u32; 4];
            let _ = set(hwnd, &mut Attribute { id: WCA_ACCENT_POLICY, data: accent.as_mut_ptr().cast(), size: std::mem::size_of_val(&accent) });
        }
        // Refused before Windows 11 22H2 (build 22621), which has no such backdrop.
        if lucent_core::win32::os::version().build >= 22621 {
            let none = DWMSBT_NONE;
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, (&raw const none).cast(), std::mem::size_of_val(&none) as u32);
        }
        let _ = DwmExtendFrameIntoClientArea(hwnd, &MARGINS::default());
        let _ = DwmEnableBlurBehindWindow(hwnd, &DWM_BLURBEHIND { dwFlags: DWM_BB_ENABLE, ..Default::default() });
    }
}

/// Every overlay window's subclass. The dark « band » over the dock (Step 3a, 400 x 12 px) was Windows' classic
/// caption: activating the dock (a keyboard flyout, the Start menu) or losing activation sent WM_NCACTIVATE, and
/// DefWindowProc painted the title bar on the layered window. lParam -1 = « do not repaint the non-client area »
/// (the Tauri dock's fix for #36 / #23); winit still sees the message for its focus state.
unsafe extern "system" fn overlay_proc(hwnd: HWND, msg: u32, wparam: windows::Win32::Foundation::WPARAM, lparam: windows::Win32::Foundation::LPARAM, _id: usize, _data: usize) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::UI::Shell::DefSubclassProc;
    if msg == windows::Win32::UI::WindowsAndMessaging::WM_NCACTIVATE {
        return unsafe { DefSubclassProc(hwnd, msg, wparam, windows::Win32::Foundation::LPARAM(-1)) };
    }
    use windows::Win32::UI::WindowsAndMessaging::{IsWindowVisible, WM_SHOWWINDOW, WM_TIMER};
    if msg == WM_TIMER && wparam.0 == OVERLAY_SUBCLASS {
        if unsafe { IsWindowVisible(hwnd) }.as_bool() {
            clear_foreign_blur(hwnd);
        }
        return Default::default();
    }
    if msg == WM_SHOWWINDOW && wparam.0 != 0 {
        clear_foreign_blur(hwnd);
    }
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

/// A bar is not closed by Alt+F4 (like the shell's own taskbar): only that keyboard path (WM_SYSCOMMAND / SC_CLOSE) is
/// swallowed, so a plain WM_CLOSE (graceful `taskkill`, the installer) still quits. Panels keep closing on Alt+F4.
pub fn ignore_alt_f4(hwnd: HWND) {
    unsafe {
        let _ = windows::Win32::UI::Shell::SetWindowSubclass(hwnd, Some(no_alt_f4_proc), NO_ALT_F4_SUBCLASS, 0);
    }
}

const NO_ALT_F4_SUBCLASS: usize = 0x4C46_3446;

unsafe extern "system" fn no_alt_f4_proc(hwnd: HWND, msg: u32, wparam: windows::Win32::Foundation::WPARAM, lparam: windows::Win32::Foundation::LPARAM, _id: usize, _data: usize) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::UI::WindowsAndMessaging::{SC_CLOSE, WM_SYSCOMMAND};
    if msg == WM_SYSCOMMAND && (wparam.0 & 0xFFF0) == SC_CLOSE as usize {
        return Default::default();
    }
    unsafe { windows::Win32::UI::Shell::DefSubclassProc(hwnd, msg, wparam, lparam) }
}

/// Move + size in physical px, then move again: on a monitor with another scale the first move triggers
/// WM_DPICHANGED, whose suggested rect would otherwise win (same as `window_manager::place`).
pub fn place(hwnd: HWND, r: RECT) {
    unsafe {
        for _ in 0..2 {
            let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOACTIVATE | SWP_NOZORDER);
        }
    }
}

/// Where the window really is (physical px): Windows moves top-level windows by itself on a resolution change.
pub fn actual_rect(hwnd: HWND) -> Option<RECT> {
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsIconic};
    let mut r = RECT::default();
    (!unsafe { IsIconic(hwnd) }.as_bool() && unsafe { GetWindowRect(hwnd, &mut r) }.is_ok()).then_some(r)
}

/// (work area = the monitor minus the taskbar and appbars, the whole monitor), physical px.
pub fn areas(monitor: HMONITOR) -> Option<(RECT, RECT)> {
    let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool().then_some((info.rcWork, info.rcMonitor))
}

/// Hidden for real (fullscreen app, auto-hide finished): no present, no hit test, and an extra dock's capture parks.
pub fn hide(hwnd: HWND) {
    unsafe {
        let _ = ShowWindow(hwnd, windows::Win32::UI::WindowsAndMessaging::SW_HIDE);
    }
}

pub fn cursor() -> Option<(i32, i32)> {
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p) }.ok().map(|_| (p.x, p.y))
}

/// The dock window (physical px): the whole width of `work`, `height` CSS px tall, its bottom `offset - pad` CSS px
/// above the work area's bottom so that a pill sitting `pad` above the window's bottom is `offset` above the work area.
/// Full width so the capsule can grow, and menus open anywhere, without ever resizing the swapchain.
/// The dock window on its edge (`position`: bottom / top / left / right). A left / right window is `height` wide
/// (the column and the popups beside it) and as tall as the work area; it sits flush with its edge.
pub fn bar_rect(work: RECT, scale: f64, height: f64, pad: f64, offset: f64, position: &str) -> RECT {
    let across = (height * scale).round() as i32;
    match position {
        "left" => RECT { left: work.left, top: work.top, right: work.left + across, bottom: work.bottom },
        "right" => RECT { left: work.right - across, top: work.top, right: work.right, bottom: work.bottom },
        _ => window_rect(work, scale, height, pad, offset, position == "top"),
    }
}

pub fn window_rect(work: RECT, scale: f64, height: f64, pad: f64, offset: f64, top: bool) -> RECT {
    let h = (height * scale).round() as i32;
    // A dock dragged far from its edge stays on its screen (the pad may still hang past the far edge).
    let room = ((work.bottom - work.top - h) as f64 / scale + pad).max(0.0);
    let off = ((offset.min(room) - pad) * scale).round() as i32;
    if top {
        // Mirrored: the pill sits `offset` below the work area's top, the window grows downward.
        let t = work.top + off;
        return RECT { left: work.left, top: t, right: work.right, bottom: t + h };
    }
    // The transparent pad may hang below the work area (over the taskbar): the pill itself sits `offset` above it.
    let bottom = work.bottom - off;
    RECT { left: work.left, top: bottom - h, right: work.right, bottom }
}

/// Selective click-through: off while the cursor is over the capsule (or an open menu), on everywhere else so the
/// desktop and the windows behind the transparent part stay clickable. Writes only when the bit changes.
pub fn set_click_through(hwnd: HWND, on: bool) {
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let bit = WS_EX_TRANSPARENT.0 as isize;
        let wanted = if on { ex | bit } else { ex & !bit };
        if wanted != ex {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, wanted);
        }
    }
}

pub fn is_click_through(hwnd: HWND) -> bool {
    unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & WS_EX_TRANSPARENT.0 as isize != 0 }
}

/// A flyout that takes the keyboard (search) lets the dock be activated while it is open, and only then:
/// WS_EX_NOACTIVATE comes back the moment it closes, so a click on the dock never steals the focus otherwise.
pub fn set_focusable(hwnd: HWND, on: bool) {
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let bit = WS_EX_NOACTIVATE.0 as isize;
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, if on { ex & !bit } else { ex | bit });
        if on {
            take_foreground(hwnd);
        }
    }
}

/// Windows refuses SetForegroundWindow when no click of ours came first (Start opened with the Windows key):
/// the keys then go to the previous window, which beeps at each one. Sharing that window's input state for the
/// call lets it through; a key tap of our own before asking again covers the windows that cannot be shared with.
pub fn take_foreground(hwnd: HWND) {
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
    use windows::Win32::UI::WindowsAndMessaging::{BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId};
    unsafe {
        if !SetForegroundWindow(hwnd).as_bool() || GetForegroundWindow() != hwnd {
            let fg = GetForegroundWindow();
            let (me, them) = (GetCurrentThreadId(), GetWindowThreadProcessId(fg, None));
            let attached = them != 0 && them != me && AttachThreadInput(me, them, true).as_bool();
            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);
            let _ = SetFocus(Some(hwnd));
            if attached {
                let _ = AttachThreadInput(me, them, false);
            }
            if GetForegroundWindow() != hwnd {
                lucent_core::win32::win_key::take_foreground(hwnd);
            }
        }
        // In front is not enough: without the focus the keys are system keys, and Windows beeps at them.
        if GetFocus() != hwnd {
            let _ = SetFocus(Some(hwnd));
        }
    }
}

/// The keys typed now reach `hwnd` (a window of the calling thread).
pub fn has_keyboard(hwnd: HWND) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
    unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() == hwnd && GetFocus() == hwnd }
}

/// The clipboard's text (Ctrl+V in a text field).
/// Puts `text` on the clipboard (a text field's Ctrl+C / Ctrl+X).
pub fn set_clipboard_text(text: &str) {
    use windows::Win32::Foundation::{GlobalFree, HANDLE};
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    use windows::Win32::System::Ole::CF_UNICODETEXT;
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        if OpenClipboard(None).is_err() {
            return;
        }
        let _ = EmptyClipboard();
        if let Ok(g) = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2) {
            let p = GlobalLock(g) as *mut u16;
            let placed = !p.is_null() && {
                std::ptr::copy_nonoverlapping(wide.as_ptr(), p, wide.len());
                let _ = GlobalUnlock(g);
                SetClipboardData(u32::from(CF_UNICODETEXT.0), Some(HANDLE(g.0))).is_ok()
            };
            // Once placed, the clipboard owns the memory.
            if !placed {
                let _ = GlobalFree(Some(g));
            }
        }
        let _ = CloseClipboard();
    }
}

pub fn clipboard_text() -> Option<String> {
    use windows::Win32::Foundation::HGLOBAL;
    use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
    use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
    use windows::Win32::System::Ole::CF_UNICODETEXT;
    unsafe {
        OpenClipboard(None).ok()?;
        let text = GetClipboardData(u32::from(CF_UNICODETEXT.0)).ok().and_then(|h| {
            let g = HGLOBAL(h.0);
            let p = GlobalLock(g) as *const u16;
            if p.is_null() {
                return None;
            }
            let mut n = 0;
            while *p.add(n) != 0 && n < 1 << 20 {
                n += 1;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, n));
            let _ = GlobalUnlock(g);
            Some(s)
        });
        let _ = CloseClipboard();
        text
    }
}

/// Windows' own Open dialog for a GIF / PNG / JPG / WebP, owned by `owner` (it stays above that topmost window).
/// Blocks: call it on a thread of its own (it runs its own modal loop in a fresh STA). None when cancelled.
pub fn pick_image(owner: isize, title: &str) -> Result<Option<std::path::PathBuf>, String> {
    pick_file(owner, title, "GIF, PNG, JPG, WebP", "*.gif;*.png;*.jpg;*.jpeg;*.webp")
}

/// The same dialog for a program or a shortcut (the shortcut itself, not what it points to: it keeps its arguments).
pub fn pick_program(owner: isize, title: &str) -> Result<Option<std::path::PathBuf>, String> {
    pick_file(owner, title, "EXE, LNK, URL", "*.exe;*.lnk;*.url")
}

fn pick_file(owner: isize, title: &str, kinds: &str, spec: &str) -> Result<Option<std::path::PathBuf>, String> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize};
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_NODEREFERENCELINKS, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH};
    use windows::core::{HSTRING, PCWSTR};
    let (kinds, spec) = (HSTRING::from(kinds), HSTRING::from(spec));
    unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let picked = (|| -> windows::core::Result<Option<std::path::PathBuf>> {
            let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            dialog.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: PCWSTR(kinds.as_ptr()), pszSpec: PCWSTR(spec.as_ptr()) }])?;
            dialog.SetOptions(dialog.GetOptions()? | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM | FOS_NODEREFERENCELINKS)?;
            dialog.SetTitle(&HSTRING::from(title))?;
            // Cancel answers ERROR_CANCELLED: not an error for the caller.
            if dialog.Show(Some(HWND(owner as *mut core::ffi::c_void))).is_err() {
                return Ok(None);
            }
            let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
            let path = name.to_string().map(std::path::PathBuf::from).ok();
            CoTaskMemFree(Some(name.0 as *const core::ffi::c_void));
            Ok(path)
        })();
        if com.is_ok() {
            CoUninitialize();
        }
        picked.map_err(|e| e.to_string())
    }
}

/// Windows' Open dialog for a portable layout `.json` bundle, owned by `owner`. None when cancelled.
pub fn pick_json(owner: isize, title: &str) -> Result<Option<std::path::PathBuf>, String> {
    pick_file(owner, title, "JSON", "*.json")
}

/// Windows' Save dialog for a JSON file, owned by `owner`, starting at `name` in Downloads. Blocks like
/// `pick_image` (own thread, own STA). None when cancelled.
pub fn pick_save(owner: isize, title: &str, name: &str) -> Result<Option<std::path::PathBuf>, String> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize};
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{FOLDERID_Downloads, FOS_FORCEFILESYSTEM, FOS_OVERWRITEPROMPT, FileSaveDialog, IFileSaveDialog, IShellItem, KF_FLAG_DEFAULT, SHCreateItemFromParsingName, SHGetKnownFolderPath, SIGDN_FILESYSPATH};
    use windows::core::{HSTRING, PCWSTR, w};
    unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let picked = (|| -> windows::core::Result<Option<std::path::PathBuf>> {
            let dialog: IFileSaveDialog = CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER)?;
            dialog.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: w!("JSON"), pszSpec: w!("*.json") }])?;
            dialog.SetDefaultExtension(w!("json"))?;
            dialog.SetOptions(dialog.GetOptions()? | FOS_FORCEFILESYSTEM | FOS_OVERWRITEPROMPT)?;
            dialog.SetTitle(&HSTRING::from(title))?;
            dialog.SetFileName(&HSTRING::from(name))?;
            if let Ok(dir) = SHGetKnownFolderPath(&FOLDERID_Downloads, KF_FLAG_DEFAULT, None) {
                if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(dir.0), None) {
                    let _ = dialog.SetFolder(&item);
                }
                CoTaskMemFree(Some(dir.0 as *const core::ffi::c_void));
            }
            if dialog.Show(Some(HWND(owner as *mut core::ffi::c_void))).is_err() {
                return Ok(None);
            }
            let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
            let path = name.to_string().map(std::path::PathBuf::from).ok();
            CoTaskMemFree(Some(name.0 as *const core::ffi::c_void));
            Ok(path)
        })();
        if com.is_ok() {
            CoUninitialize();
        }
        picked.map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlays_lose_every_frame_style() {
        // The style winit left on the live dock (measured: 0x16CB0000) becomes a bare visible popup.
        assert_eq!(overlay_style(0x16CB_0000), 0x9600_0000);
        assert_eq!(overlay_style(overlay_style(0x16CB_0000)), 0x9600_0000);
    }

    /// Live: draws two small windows for 4 s. Windows 11 22H2+ (the backdrop it forces).
    #[test]
    #[ignore]
    fn live_foreign_blur_is_cleared() {
        use windows::Win32::Graphics::Dwm::{DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE, DwmExtendFrameIntoClientArea, DwmSetWindowAttribute};
        use windows::Win32::Graphics::Gdi::{GetDC, GetPixel, ReleaseDC};
        use windows::Win32::UI::Controls::MARGINS;
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, WINDOW_STYLE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOPMOST, WS_POPUP};
        use windows::core::w;
        let pump = |ms: u64| {
            let end = std::time::Instant::now() + std::time::Duration::from_millis(ms);
            while std::time::Instant::now() < end {
                let mut m = MSG::default();
                while unsafe { PeekMessageW(&mut m, None, 0, 0, PM_REMOVE) }.as_bool() {
                    unsafe { DispatchMessageW(&m) };
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        let pixel = || unsafe {
            let dc = GetDC(None);
            let c = GetPixel(dc, 300, 300).0;
            ReleaseDC(None, dc);
            c
        };
        unsafe {
            // SS_WHITERECT: what is behind the overlay is plain white.
            let back = CreateWindowExW(WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, w!("Static"), w!(""), WS_POPUP | WINDOW_STYLE(6), 200, 200, 200, 200, None, None, None, None).unwrap();
            show_no_activate(back);
            let over = CreateWindowExW(WS_EX_TOPMOST | WS_EX_NOREDIRECTIONBITMAP, w!("Static"), w!(""), WS_POPUP, 200, 200, 200, 200, None, None, None, None).unwrap();
            prepare(over, false);
            show_no_activate(over);
            pump(500);
            let clear = pixel();
            let (dark, acrylic) = (1i32, DWMSBT_TRANSIENTWINDOW);
            let _ = DwmSetWindowAttribute(over, windows::Win32::Graphics::Dwm::DWMWA_USE_IMMERSIVE_DARK_MODE, (&raw const dark).cast(), 4);
            DwmSetWindowAttribute(over, DWMWA_SYSTEMBACKDROP_TYPE, (&raw const acrylic).cast(), 4).unwrap();
            DwmExtendFrameIntoClientArea(over, &MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 }).unwrap();
            // Not pumped: the overlay's own timer cannot run yet.
            std::thread::sleep(std::time::Duration::from_millis(400));
            let blurred = pixel();
            pump(2000);
            let after = pixel();
            let _ = DestroyWindow(over);
            let _ = DestroyWindow(back);
            eprintln!("clear {clear:06X}, blurred {blurred:06X}, after {after:06X}");
            assert_ne!(blurred, clear, "the backdrop did not show: the check proves nothing");
            assert_eq!(after, clear);
        }
    }

    #[test]
    fn the_notch_goes_over_a_borderless_game_only_once_it_settled() {
        let t0 = std::time::Instant::now();
        let at = |s: u64| t0 + std::time::Duration::from_secs(s);
        let mut since = None;
        assert!(!notch_may_cover(true, false, &mut since, at(0)));
        assert!(!notch_may_cover(true, false, &mut since, at(4)));
        assert!(notch_may_cover(true, false, &mut since, at(5)));
        // It switches to exclusive: down at once, and the wait starts over.
        assert!(!notch_may_cover(true, true, &mut since, at(6)));
        assert!(!notch_may_cover(true, false, &mut since, at(7)));
        assert!(notch_may_cover(true, false, &mut since, at(12)));
        assert!(!notch_may_cover(false, false, &mut since, at(13)), "a fullscreen video keeps its screen");
    }

    #[test]
    fn the_dock_spans_the_work_area_and_hangs_its_pad_below_it() {
        // 2560x1440 at 150 %, taskbar 72 px tall: work area ends at 1368. 226 css px tall, pad 23, gap 10.
        let work = RECT { left: 0, top: 0, right: 2560, bottom: 1368 };
        let r = window_rect(work, 1.5, 226.0, 23.0, 10.0, false);
        assert_eq!((r.left, r.right, r.bottom - r.top), (0, 2560, 339));
        // The pad (23 px) is larger than the gap (10 px): the window hangs 13 css px below the work area.
        assert_eq!(r.bottom, 1388);
        // A second monitor left of the primary (negative x) keeps its own origin.
        let r = window_rect(RECT { left: -2560, top: 0, right: 0, bottom: 1440 }, 1.0, 226.0, 23.0, 10.0, false);
        assert_eq!((r.left, r.right, r.bottom), (-2560, 0, 1453));
        // A top dock mirrors it: the pill 10 px under the top edge, the window growing downward.
        let r = window_rect(work, 1.0, 226.0, 23.0, 10.0, true);
        assert_eq!((r.top, r.bottom), (-13, 213));
        // Dragged far up: the window stays on its screen.
        let r = window_rect(work, 1.0, 226.0, 23.0, 4000.0, false);
        assert_eq!(r.top, 0);
        assert!(overlay_ex_style(WS_EX_APPWINDOW.0 as isize) & WS_EX_APPWINDOW.0 as isize == 0);
    }
}

/// Floating windows kept over every other app (the music player): re-raised to the top of the topmost band by
/// `raise_floats` (`start_float_keeper`: on every foreground change, and once a second).
static FLOATS: std::sync::Mutex<Vec<isize>> = std::sync::Mutex::new(Vec::new());

pub fn keep_on_top(hwnd: HWND, on: bool) {
    if let Ok(mut f) = FLOATS.lock() {
        f.retain(|&h| h != hwnd.0 as isize);
        if on {
            f.push(hwnd.0 as isize);
        }
    }
}

/// The dynamic notch's window, and whether it is shown over a game right now.
static NOTCH: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
static NOTCH_OVER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn mark_notch(hwnd: HWND, on: bool) {
    use std::sync::atomic::Ordering::Relaxed;
    if on {
        NOTCH.store(hwnd.0 as isize, Relaxed);
    } else {
        let _ = NOTCH.compare_exchange(hwnd.0 as isize, 0, Relaxed, Relaxed);
    }
}

pub fn notch_over_game() -> bool {
    NOTCH_OVER.load(std::sync::atomic::Ordering::Relaxed)
}

/// A game must have been in front this long, never exclusive, before the notch goes over it: games switch to
/// exclusive fullscreen a moment after they come up, and minimize when a window is over them then.
const NOTCH_SETTLE: std::time::Duration = std::time::Duration::from_secs(5);

/// The notch goes over this game: `since` = when the last reason not to ended (`None` = still one).
fn notch_may_cover(game: bool, exclusive: bool, since: &mut Option<std::time::Instant>, now: std::time::Instant) -> bool {
    if !game || exclusive {
        *since = None;
        return false;
    }
    now.duration_since(*since.get_or_insert(now)) >= NOTCH_SETTLE
}

/// Over a game the notch only shows: clicks go through to the game. A right-click there (how one walks in League)
/// used to take its widgets off one by one, until the notch was gone and its setting off.
fn notch_lets_clicks_through(on: bool) {
    let notch = HWND(NOTCH.load(std::sync::atomic::Ordering::Relaxed) as *mut core::ffi::c_void);
    if !notch.is_invalid() {
        set_click_through(notch, on);
    }
}

/// Puts the notch over the game in front, once: a window moved again and again over a game costs it frames.
fn lift_notch(screen: RECT) {
    use windows::Win32::UI::WindowsAndMessaging::{GW_HWNDPREV, GetForegroundWindow, GetWindow, IsWindowVisible, SWP_ASYNCWINDOWPOS, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE};
    let notch = HWND(NOTCH.load(std::sync::atomic::Ordering::Relaxed) as *mut core::ffi::c_void);
    if notch.is_invalid() || !unsafe { IsWindowVisible(notch) }.as_bool() || !on_screen(notch, screen) {
        return;
    }
    let mut h = unsafe { GetForegroundWindow() };
    // Bounded: the stack can change under the walk.
    for _ in 0..500 {
        match unsafe { GetWindow(h, GW_HWNDPREV) } {
            Ok(above) if above == notch => return,
            Ok(above) if !above.is_invalid() => h = above,
            _ => break,
        }
    }
    let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_ASYNCWINDOWPOS;
    let _ = unsafe { SetWindowPos(notch, Some(HWND_TOPMOST), 0, 0, 0, 0, flags) };
}

/// A 150 ms watch of the foreground window: any change (an app, the Start menu, another topmost window) puts the
/// floating windows back on top; once a second anyway. While a game or a fullscreen app is in front, Lucent's
/// floating windows on its screen go behind it instead and stay there: a window forced over a fullscreen game made
/// Valorant and Roblox minimize themselves about a second after they came up. The dynamic notch alone goes over a
/// borderless game (`notch_may_cover`).
pub fn start_float_keeper() {
    let _ = std::thread::Builder::new().name("lucent-float-top".into()).spawn(|| {
        let mut last = 0isize;
        let mut n = 0u32;
        let mut game: Option<(RECT, bool)> = None;
        let mut since = None;
        loop {
            std::thread::sleep(std::time::Duration::from_millis(150));
            let fg = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() }.0 as isize;
            n += 1;
            let exclusive = game.is_some() && lucent_core::win32::dock::exclusive_fullscreen();
            // Gone exclusive under the notch: down at once.
            if fg != last || n >= 7 || (exclusive && notch_over_game()) {
                last = fg;
                n = 0;
                let now = game_screen();
                if now != game {
                    restore();
                    game = now;
                }
                let over = notch_may_cover(game.is_some_and(|g| g.1), exclusive, &mut since, std::time::Instant::now());
                NOTCH_OVER.store(over, std::sync::atomic::Ordering::Relaxed);
                // Before it goes up, and off again as soon as the game leaves the front.
                notch_lets_clicks_through(over);
                match game {
                    // Every tick: a card or toast shown since then steps behind too (it is still topmost).
                    Some((m, _)) => {
                        remember(bury_floats(m, over));
                        if over {
                            lift_notch(m);
                        }
                    }
                    None => raise_floats(),
                }
            }
        }
    });
}

/// Lucent's windows that float over apps (player, pinned cards and notch, toasts); the docks hide by themselves.
const FLOAT_CLASSES: &[&str] = &["LucentObsidianIsland", "LucentObsidianPinned", "LucentObsidianToast"];

/// The screen of the game or fullscreen app in front (the rule the docks hide by), if any; true = a game.
pub fn game_screen() -> Option<(RECT, bool)> {
    use lucent_core::win32::dock::{foreground_info, should_hide_for};
    let f = foreground_info(unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() })?;
    let shell = matches!(f.class.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd");
    (!f.own_process && !shell && (f.game || should_hide_for(Some(&f), f.monitor, false))).then_some((f.monitor, f.game))
}

/// Sends this process's visible always-on-top floating windows on `screen` to the bottom of the stack (that also
/// drops their topmost flag); returns them, to be put back once the game leaves the front. `keep_notch`: not the notch.
fn bury_floats(screen: RECT, keep_notch: bool) -> Vec<isize> {
    use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetClassNameW, GetWindowThreadProcessId, HWND_BOTTOM, IsWindowVisible, SWP_ASYNCWINDOWPOS, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, WS_EX_TOPMOST};
    unsafe extern "system" fn each(hwnd: HWND, out: LPARAM) -> windows::core::BOOL {
        let out = unsafe { &mut *(out.0 as *mut Vec<isize>) };
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid == std::process::id() && unsafe { IsWindowVisible(hwnd) }.as_bool() && unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } & WS_EX_TOPMOST.0 as isize != 0 {
            let mut buf = [0u16; 64];
            let len = unsafe { GetClassNameW(hwnd, &mut buf) } as usize;
            if FLOAT_CLASSES.contains(&String::from_utf16_lossy(&buf[..len]).as_str()) {
                out.push(hwnd.0 as isize);
            }
        }
        true.into()
    }
    let mut mine: Vec<isize> = Vec::new();
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&mut mine as *mut _ as isize)) };
    let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_ASYNCWINDOWPOS;
    let notch = NOTCH.load(std::sync::atomic::Ordering::Relaxed);
    mine.retain(|&h| {
        let hwnd = HWND(h as *mut core::ffi::c_void);
        let on = on_screen(hwnd, screen) && !(keep_notch && h == notch);
        if on {
            let _ = unsafe { SetWindowPos(hwnd, Some(HWND_BOTTOM), 0, 0, 0, 0, flags) };
        }
        on
    });
    mine
}

/// Floating windows sent behind a game, made always-on-top again once it leaves the front.
static BURIED: std::sync::Mutex<Vec<isize>> = std::sync::Mutex::new(Vec::new());

fn remember(list: Vec<isize>) {
    if let Ok(mut b) = BURIED.lock() {
        for h in list {
            if !b.contains(&h) {
                b.push(h);
            }
        }
    }
}

/// A floating card shown while a game or fullscreen app is in front on its screen: shown behind it, never over it.
pub fn show_float(hwnd: HWND) {
    use windows::Win32::UI::WindowsAndMessaging::{HWND_BOTTOM, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, ShowWindow};
    match game_screen().filter(|&(m, _)| on_screen(hwnd, m)) {
        Some(_) => unsafe {
            // Down the stack (topmost flag dropped) before it shows: never a frame over the game.
            let _ = SetWindowPos(hwnd, Some(HWND_BOTTOM), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            remember(vec![hwnd.0 as isize]);
        },
        None => show_no_activate(hwnd),
    }
}

/// The window's centre lies on `screen`.
fn on_screen(hwnd: HWND, screen: RECT) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
    let mut r = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut r) }.is_err() {
        return false;
    }
    let (cx, cy) = ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
    cx >= screen.left && cx < screen.right && cy >= screen.top && cy < screen.bottom
}

/// The game left the front: the buried windows are always-on-top again (the music player and notch on top of it all).
fn restore() {
    let buried = BURIED.lock().map(|mut b| std::mem::take(&mut *b)).unwrap_or_default();
    use windows::Win32::UI::WindowsAndMessaging::{IsWindow, SWP_ASYNCWINDOWPOS, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE};
    let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_ASYNCWINDOWPOS;
    for h in buried {
        let hwnd = HWND(h as *mut core::ffi::c_void);
        if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
            let _ = unsafe { SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, flags) };
        }
    }
}

/// Desktop widgets: kept at the bottom of the window stack (on the desktop, under every app), pushed back there by
/// the same watch (clicking the desktop raises it above them otherwise).
static DESKS: std::sync::Mutex<Vec<isize>> = std::sync::Mutex::new(Vec::new());

// shortcut: Win+D (Show desktop) still covers these cards; parent them to the WorkerW behind the icons if users ask.
pub fn keep_on_desktop(hwnd: HWND, on: bool) {
    if let Ok(mut d) = DESKS.lock() {
        d.retain(|&h| h != hwnd.0 as isize);
        if on {
            d.push(hwnd.0 as isize);
        }
    }
    if on {
        use windows::Win32::UI::WindowsAndMessaging::{HWND_NOTOPMOST, SWP_NOMOVE, SWP_NOSIZE};
        // Out of the topmost band first.
        let _ = unsafe { SetWindowPos(hwnd, Some(HWND_NOTOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) };
        place_on_desktop(hwnd);
    }
}

/// Right above the desktop, under every app. Never HWND_BOTTOM: that is under the desktop window itself (Progman, or
/// the WorkerW holding the icons), which covers the whole screen, so the card vanished.
fn place_on_desktop(hwnd: HWND) {
    use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, FindWindowExW, FindWindowW, GW_HWNDPREV, GetWindow, HWND_TOP, SWP_ASYNCWINDOWPOS, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, WS_EX_TOPMOST};
    use windows::core::{BOOL, w};
    unsafe extern "system" fn holds_icons(h: HWND, out: LPARAM) -> BOOL {
        if unsafe { FindWindowExW(Some(h), None, w!("SHELLDLL_DefView"), None) }.is_ok_and(|d| !d.is_invalid()) {
            unsafe { *(out.0 as *mut isize) = h.0 as isize };
            return false.into();
        }
        true.into()
    }
    let mut desk: isize = 0;
    let _ = unsafe { EnumWindows(Some(holds_icons), LPARAM(&mut desk as *mut isize as isize)) };
    let desk = if desk != 0 { HWND(desk as *mut core::ffi::c_void) } else { unsafe { FindWindowW(w!("Progman"), None) }.unwrap_or_default() };
    if desk.is_invalid() {
        return;
    }
    let above = unsafe { GetWindow(desk, GW_HWNDPREV) }.ok().filter(|h| !h.is_invalid());
    if above == Some(hwnd) {
        return;
    }
    // Under the window just above the desktop; when that one is topmost (desktop in front), top of the normal band.
    let topmost = above.is_some_and(|h| unsafe { GetWindowLongPtrW(h, GWL_EXSTYLE) } as u32 & WS_EX_TOPMOST.0 != 0);
    let after = match above {
        Some(h) if !topmost => h,
        _ => HWND_TOP,
    };
    let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_ASYNCWINDOWPOS;
    let _ = unsafe { SetWindowPos(hwnd, Some(after), 0, 0, 0, 0, flags) };
}

pub fn raise_floats() {
    use windows::Win32::UI::WindowsAndMessaging::{IsWindowVisible, SWP_ASYNCWINDOWPOS, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE};
    let list = FLOATS.lock().map(|f| f.clone()).unwrap_or_default();
    let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_ASYNCWINDOWPOS;
    for h in list {
        let hwnd = HWND(h as *mut core::ffi::c_void);
        // Always on top, games and fullscreen apps included.
        if unsafe { IsWindowVisible(hwnd) }.as_bool() {
            let _ = unsafe { SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, flags) };
        }
    }
    for h in DESKS.lock().map(|d| d.clone()).unwrap_or_default() {
        place_on_desktop(HWND(h as *mut core::ffi::c_void));
    }
}

/// `drag_window` that gives a game its cursor lock back: Windows' move loop clips the cursor to the screen while
/// it runs and frees it at the end, which dropped League of Legends' own clip (the mouse left its screen). When a
/// clip narrower than the whole desktop was set, it is put back once the button is released.
pub fn drag_keeping_clip(window: &winit::window::Window) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
    use windows::Win32::UI::WindowsAndMessaging::{ClipCursor, GetClipCursor, GetForegroundWindow, GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN};
    let mut clip = RECT::default();
    let had = unsafe { GetClipCursor(&mut clip) }.is_ok();
    let before = unsafe { GetForegroundWindow() }.0 as isize;
    let _ = window.drag_window();
    let (vx, vy) = unsafe { (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN)) };
    let (vw, vh) = unsafe { (GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN)) };
    let clipped = had && (clip.left > vx || clip.top > vy || clip.right < vx + vw || clip.bottom < vy + vh);
    let _ = std::thread::Builder::new().name("lucent-clip".into()).spawn(move || {
        // At most 30 s: the move loop ends with the button.
        for _ in 0..3000 {
            std::thread::sleep(std::time::Duration::from_millis(10));
            if unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) } as u16 & 0x8000 == 0 {
                break;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(40));
        // The move loop activated the card: the game lost the focus (and with it its own cursor lock). Give the
        // focus back to the window that had it; the game locks the cursor again itself.
        let prev = HWND(before as *mut core::ffi::c_void);
        if before != 0 && unsafe { GetForegroundWindow() }.0 as isize != before {
            let _ = unsafe { SetForegroundWindow(prev) };
        }
        if clipped {
            let _ = unsafe { ClipCursor(Some(&clip)) };
        }
    });
}
