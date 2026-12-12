//! Raw Win32 for the dock window: overlay styles, capture exclusion, monitor work areas, placement.
//! Same rule as the Tauri dock (`window_manager::prepare_overlay`): styles are set once with raw calls and
//! never through the toolkit's flag setters afterwards (winit, like tao, rewrites styles from its own flags).

use windows::Win32::Foundation::{HWND, POINT, RECT};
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

pub fn prepare(hwnd: HWND, exclude_from_capture: bool, dock: bool) {
    use windows::Win32::UI::Shell::SetWindowSubclass;
    use windows::Win32::UI::WindowsAndMessaging::{GWL_STYLE, SWP_FRAMECHANGED, SWP_NOMOVE, SWP_NOSIZE};
    unsafe {
        // Before anything else: the subclass that keeps Windows from painting a caption band (see `overlay_proc`).
        let _ = SetWindowSubclass(hwnd, Some(overlay_proc), OVERLAY_SUBCLASS, usize::from(dock));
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

pub fn show_no_activate(hwnd: HWND) {
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE | windows::Win32::UI::WindowsAndMessaging::SWP_NOSIZE | SWP_NOACTIVATE);
    }
}

/// Windows' own taskbar on Windows auto-hide (`--hide-taskbar` off) raises itself to the top of the topmost band
/// as it slides in, then stays over the dock. When a visible `Shell_TrayWnd` / `Shell_SecondaryTrayWnd` overlapping
/// `dock_rect` sits above the dock, the dock goes back right above it (still under a Lucent panel or toast above the
/// tray). Async: the watcher thread never waits on the UI thread. True when the dock moved.
pub fn keep_above_taskbar(dock: HWND, dock_rect: RECT) -> bool {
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
const DOCK_CLICK_WINDOW: windows::core::PCWSTR = windows::core::w!("LucentObsidian.DockClickWindow");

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
unsafe extern "system" fn overlay_proc(hwnd: HWND, msg: u32, wparam: windows::Win32::Foundation::WPARAM, lparam: windows::Win32::Foundation::LPARAM, _id: usize, dock: usize) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::UI::Shell::DefSubclassProc;
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetPropW, HTCLIENT, IsIconic, IsWindowVisible, MA_ACTIVATE, MA_NOACTIVATE, RemovePropW, WM_LBUTTONDOWN, WM_MOUSEACTIVATE, WM_NCDESTROY};
    if dock != 0 && msg == WM_MOUSEACTIVATE {
        let target = HWND(unsafe { GetPropW(hwnd, DOCK_CLICK_WINDOW) }.0);
        let left_click = lparam.0 as u16 == HTCLIENT as u16 && (lparam.0 >> 16) as u16 == WM_LBUTTONDOWN as u16;
        if !target.is_invalid() {
            use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_SHIFT};
            let front = unsafe { GetForegroundWindow() };
            let take_focus = left_click
                && unsafe { target != front && IsWindowVisible(target).as_bool() && !IsIconic(target).as_bool()
                    && GetAsyncKeyState(VK_CONTROL.0 as i32) >= 0 && GetAsyncKeyState(VK_SHIFT.0 as i32) >= 0 }
                && needs_dock_mouse_activation(hwnd, front);
            return windows::Win32::Foundation::LRESULT(if take_focus { MA_ACTIVATE } else { MA_NOACTIVATE } as isize);
        }
        if left_click && lucent_core::win32::win_key::native_start_open() {
            return windows::Win32::Foundation::LRESULT(MA_ACTIVATE as isize);
        }
    }
    if dock != 0 && msg == WM_NCDESTROY {
        let _ = unsafe { RemovePropW(hwnd, DOCK_CLICK_WINDOW) };
    }
    if msg == windows::Win32::UI::WindowsAndMessaging::WM_NCACTIVATE {
        return unsafe { DefSubclassProc(hwnd, msg, wparam, windows::Win32::Foundation::LPARAM(-1)) };
    }
    use windows::Win32::UI::WindowsAndMessaging::{WM_SHOWWINDOW, WM_TIMER};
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

fn needs_dock_mouse_activation(dock: HWND, foreground: HWND) -> bool {
    use lucent_core::win32::dock::{d3d_fullscreen, foreground_info, monitor_rect_of, should_hide_for};
    if lucent_core::win32::win_key::native_start_open() {
        return true;
    }
    // Start can dismiss itself just before the mouse press, leaving the game foreground again.
    let (Some(front), Some(monitor)) = (foreground_info(foreground), monitor_rect_of(dock)) else { return false };
    should_hide_for(Some(&front), monitor, true) && (front.game || d3d_fullscreen())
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
    set_activation_style(hwnd, on);
    if on {
        take_foreground(hwnd);
    }
}

/// Arm native mouse activation where an app can be selected. With WS_EX_NOACTIVATE set,
/// Windows may never send the WM_MOUSEACTIVATE that lets the dock receive the foreground.
pub fn set_dock_click_window(hwnd: HWND, target: Option<i64>, keyboard: bool) {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::UI::WindowsAndMessaging::{GetPropW, RemovePropW, SetPropW};
    let target_handle = HANDLE(target.unwrap_or(0) as isize as *mut _);
    unsafe {
        let current = GetPropW(hwnd, DOCK_CLICK_WINDOW);
        if current != target_handle {
            if target.is_some() {
                let _ = SetPropW(hwnd, DOCK_CLICK_WINDOW, Some(target_handle));
            } else {
                let _ = RemovePropW(hwnd, DOCK_CLICK_WINDOW);
            }
        }
    }
    set_activation_style(hwnd, target.is_some() || keyboard);
}

fn set_activation_style(hwnd: HWND, on: bool) {
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let bit = WS_EX_NOACTIVATE.0 as isize;
        let wanted = if on { ex & !bit } else { ex | bit };
        if ex != wanted {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, wanted);
        }
    }
}

/// Windows refuses SetForegroundWindow when no click of ours came first (Start opened with the Windows key):
/// the keys then go to the previous window, which beeps at each one. Sharing that window's input state for the
/// call lets it through.
pub fn take_foreground(hwnd: HWND) {
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
    use windows::Win32::UI::WindowsAndMessaging::{BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId};
    unsafe {
        if SetForegroundWindow(hwnd).as_bool() && GetForegroundWindow() == hwnd {
            return;
        }
        let fg = GetForegroundWindow();
        let (me, them) = (GetCurrentThreadId(), GetWindowThreadProcessId(fg, None));
        let attached = them != 0 && them != me && AttachThreadInput(me, them, true).as_bool();
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
        if attached {
            let _ = AttachThreadInput(me, them, false);
        }
    }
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
            prepare(over, false, true);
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

/// A 150 ms watch of the foreground window: any change (an app, the Start menu, another topmost window) puts the
/// floating windows back on top; once a second anyway.
pub fn start_float_keeper() {
    let _ = std::thread::Builder::new().name("lucent-float-top".into()).spawn(|| {
        let mut last = 0isize;
        let mut n = 0u32;
        loop {
            std::thread::sleep(std::time::Duration::from_millis(150));
            let fg = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() }.0 as isize;
            n += 1;
            if fg != last || n >= 7 {
                last = fg;
                n = 0;
                raise_floats();
            }
        }
    });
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
