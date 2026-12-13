//! Desktop icon positions kept across a taskbar auto-hide change. Hiding or restoring the taskbar resizes the work
//! area, and Explorer then re-flows the desktop icons into the new space (reported: shortcuts shuffled on every
//! Lucent start). The positions are read just before the change and written back once Explorer has re-flowed.
//! Optionally toggles their visibility on a double-click confirmed to be on blank Explorer desktop.
//! Through the shell's own desktop view (`IShellWindows` -> `IFolderView`), never Explorer's memory. With « Auto
//! arrange icons » on, Explorer places them itself and nothing is written.

use windows::Win32::Foundation::POINT;
use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, IServiceProvider,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    IEnumIDList, IFolderView, ILGetSize, IShellBrowser, IShellView, IShellWindows,
    SID_STopLevelBrowser, SVGIO_ALLVIEW, SVSI_POSITIONITEM, SWC_DESKTOP, SWFO_NEEDDISPATCH,
    ShellWindows,
};
use windows::core::Interface;

/// Each desktop item (its ID list, copied) and where it sat.
pub struct Layout {
    items: Vec<(Vec<u8>, POINT)>,
}

/// Resolves Explorer’s desktop view on a COM-initialized thread.
fn desktop_shell_view() -> Option<IShellView> {
    unsafe {
        let windows: IShellWindows =
            CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER).ok()?;
        let (loc, root) = (VARIANT::from(0i32), VARIANT::default()); // CSIDL_DESKTOP
        let mut hwnd = 0i32;
        let provider: IServiceProvider = windows
            .FindWindowSW(&loc, &root, SWC_DESKTOP, &mut hwnd, SWFO_NEEDDISPATCH)
            .ok()?
            .cast()
            .ok()?;
        let browser: IShellBrowser = provider.QueryService(&SID_STopLevelBrowser).ok()?;
        browser.QueryActiveShellView().ok()
    }
}

/// Runs `f` on a fresh STA thread with the desktop's folder view (COM objects never cross threads).
fn on_desktop<T: Send + 'static>(
    f: impl FnOnce(&IFolderView) -> Option<T> + Send + 'static,
) -> Option<T> {
    std::thread::Builder::new()
        .name("lucent-desktop-icons".into())
        .spawn(move || unsafe {
            if CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_err() {
                return None;
            }
            let out = desktop_shell_view()
                .and_then(|view| view.cast::<IFolderView>().ok())
                .and_then(|view| f(&view));
            CoUninitialize();
            out
        })
        .ok()?
        .join()
        .ok()
        .flatten()
}

/// S_OK = auto-arrange on. Raw HRESULT: the wrapper also counts S_FALSE (off) as success.
unsafe fn auto_arranged(view: &IFolderView) -> bool {
    unsafe {
        (Interface::vtable(view).GetAutoArrange)(view.as_raw()) == windows::Win32::Foundation::S_OK
    }
}

/// Reads every desktop icon's position; `None` when auto-arrange is on or the desktop view is unreachable.
pub fn snapshot() -> Option<Layout> {
    on_desktop(|view| unsafe {
        if auto_arranged(view) {
            return None; // Explorer owns the positions
        }
        let list: IEnumIDList = view.Items(SVGIO_ALLVIEW).ok()?;
        let mut items = Vec::new();
        loop {
            let mut one = [std::ptr::null_mut::<ITEMIDLIST>()];
            let mut fetched = 0u32;
            if list.Next(&mut one, Some(&mut fetched)).is_err()
                || fetched == 0
                || items.len() >= 10_000
            {
                break;
            }
            let pidl = one[0];
            let size = ILGetSize(Some(pidl)) as usize;
            if let (Ok(point), true) = (view.GetItemPosition(pidl), size >= 2) {
                items.push((
                    std::slice::from_raw_parts(pidl as *const u8, size).to_vec(),
                    point,
                ));
            }
            CoTaskMemFree(Some(pidl as _));
        }
        (!items.is_empty()).then_some(Layout { items })
    })
}

impl Layout {
    #[cfg(test)]
    pub fn positions(&self) -> Vec<(i32, i32)> {
        self.items.iter().map(|(_, p)| (p.x, p.y)).collect()
    }

    /// Puts every icon back where it was (items removed meanwhile are skipped by the shell), unless auto-arrange came on.
    pub fn reapply(&self) {
        let items: Vec<(Vec<u8>, POINT)> = self.items.clone();
        on_desktop(move |view| unsafe {
            if auto_arranged(view) {
                return Some(());
            }
            for (pidl, point) in &items {
                let p = pidl.as_ptr() as *const ITEMIDLIST;
                let _ = view.SelectAndPositionItems(1, &p, Some(point), SVSI_POSITIONITEM.0 as u32);
            }
            Some(())
        });
    }

    /// Explorer re-flows a moment after the work area changes, sometimes twice: write back after each `delays_ms`.
    pub fn settle(&self, delays_ms: &[u64]) {
        for &ms in delays_ms {
            std::thread::sleep(std::time::Duration::from_millis(ms));
            self.reapply();
        }
    }
}

/// Enables passive double-click detection on Explorer's blank desktop.
/// Call once with the loaded setting, then again when it changes.
/// Disabling stops detection and leaves the current Explorer visibility in place.
pub fn set_double_click_enabled(enabled: bool) {
    double_click::set_enabled(enabled);
}

mod double_click {
    use super::desktop_shell_view;
    use crate::win32::apps_enum::window_pid;
    use std::cell::RefCell;
    use std::mem::size_of;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::thread::{self, JoinHandle};
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::System::Variant::{VARIANT, VT_I4};
    use windows::Win32::UI::Accessibility::{
        AccessibleObjectFromWindow, IAccessible, ROLE_SYSTEM_LIST,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, GetDoubleClickTime, VK_CONTROL, VK_LBUTTON, VK_LWIN, VK_MBUTTON, VK_MENU,
        VK_RBUTTON, VK_RWIN, VK_SHIFT, VK_XBUTTON1, VK_XBUTTON2,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, FindWindowExW, GA_PARENT, GUI_INMENUMODE, GUI_INMOVESIZE,
        GUI_POPUPMENUMODE, GUI_SYSTEMMENUMODE, GUITHREADINFO, GetAncestor, GetClassNameW,
        GetForegroundWindow, GetGUIThreadInfo, GetMessageW, GetShellWindow, GetSystemMetrics,
        GetWindowThreadProcessId, IsWindowVisible, LLMHF_INJECTED, MSG, MSLLHOOKSTRUCT,
        OBJID_CLIENT, PM_NOREMOVE, PeekMessageW, PostMessageW, PostThreadMessageW, SM_CXDOUBLECLK,
        SM_CXDRAG, SM_CYDOUBLECLK, SM_CYDRAG, SetWindowsHookExW, UnhookWindowsHookEx, WH_MOUSE_LL,
        WM_COMMAND, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_QUIT, WindowFromPhysicalPoint,
    };
    use windows::core::{Interface, w};

    // Explorer's View > Show desktop icons menu command. Explorer owns visibility and placement.
    const TOGGLE_DESKTOP_ICONS: WPARAM = WPARAM(0x7402);
    const CHILDID_SELF: i32 = 0;
    // Explorer can take over a second to resolve an otherwise valid blank desktop at startup.
    const CANDIDATE_MAX_AGE: Duration = Duration::from_millis(1500);
    static INPUT_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    static SESSION: Mutex<Option<Session>> = Mutex::new(None);
    thread_local! {
        static HOOK_STATE: RefCell<Option<HookState>> = const { RefCell::new(None) };
    }

    struct Session {
        token: Arc<()>,
        hook_thread: JoinHandle<()>,
        hook_thread_id: u32,
    }

    pub(super) fn set_enabled(enabled: bool) {
        let mut current = SESSION.lock().unwrap();
        if enabled {
            if current.as_ref().is_none_or(|s| s.hook_thread.is_finished()) {
                *current = Session::start();
            }
        } else if let Some(session) = current.take() {
            // Never join the worker here. Explorer or an accessibility provider can be busy.
            if !session.hook_thread.is_finished()
                && unsafe {
                    PostThreadMessageW(session.hook_thread_id, WM_QUIT, WPARAM(0), LPARAM(0))
                }
                .is_ok()
            {
                let _ = session.hook_thread.join();
            }
        }
    }

    impl Session {
        fn start() -> Option<Self> {
            let (ready, started) = mpsc::sync_channel(1);
            let (candidates, pending) = mpsc::sync_channel(4);
            let token = Arc::new(());
            let worker_token = Arc::clone(&token);
            thread::Builder::new()
                .name("lucent-desktop-hit-test".into())
                .spawn(move || evaluate_candidates(pending, worker_token))
                .ok()?;
            let hook_thread = thread::Builder::new()
                .name("lucent-desktop-clicks".into())
                .spawn(move || run_hook(ready, candidates))
                .ok()?;
            let hook_thread_id = started.recv().ok()?;
            Some(Self {
                token,
                hook_thread,
                hook_thread_id,
            })
        }
    }

    struct HookState {
        gesture: Gesture,
        candidates: mpsc::SyncSender<Candidate>,
    }

    fn run_hook(ready: mpsc::SyncSender<u32>, candidates: mpsc::SyncSender<Candidate>) {
        unsafe {
            let Ok(instance) = GetModuleHandleW(None) else {
                return;
            };
            let mut msg = MSG::default();
            // Create this queue before advertising its thread ID for WM_QUIT.
            let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
            let Ok(hook) =
                SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), Some(instance.into()), 0)
            else {
                return;
            };
            HOOK_STATE.with(|state| {
                *state.borrow_mut() = Some(HookState {
                    gesture: Gesture {
                        interval: GetDoubleClickTime(),
                        // Double-click metrics describe the entire rectangle around the first down.
                        double_click_radius: (
                            (GetSystemMetrics(SM_CXDOUBLECLK).max(1) as u32).div_ceil(2),
                            (GetSystemMetrics(SM_CYDOUBLECLK).max(1) as u32).div_ceil(2),
                        ),
                        drag_radius: (
                            GetSystemMetrics(SM_CXDRAG).max(1) as u32,
                            GetSystemMetrics(SM_CYDRAG).max(1) as u32,
                        ),
                        down: None,
                        previous: None,
                    },
                    candidates,
                });
            });
            if ready.send(GetCurrentThreadId()).is_ok() {
                while GetMessageW(&mut msg, None, 0, 0).0 > 0 {}
            }
            let _ = UnhookWindowsHookEx(hook);
        }
    }

    unsafe extern "system" fn mouse_hook(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
        if code == 0 && data.0 != 0 {
            let event = unsafe { &*(data.0 as *const MSLLHOOKSTRUCT) };
            let _ = HOOK_STATE.try_with(|state| {
                let Ok(mut state) = state.try_borrow_mut() else {
                    return;
                };
                let Some(state) = state.as_mut() else { return };
                state.observe(message.0 as u32, event);
            });
        }
        unsafe { CallNextHookEx(None, code, message, data) }
    }

    impl HookState {
        fn observe(&mut self, message: u32, event: &MSLLHOOKSTRUCT) {
            // Invalidate pending checks even if this input is outside Explorer or injected.
            if interrupts_pending(message) {
                INPUT_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            }
            if event.flags & LLMHF_INJECTED != 0 {
                self.gesture.cancel();
                return;
            }
            match message {
                WM_MOUSEMOVE => self.gesture.moved(event.pt),
                WM_LBUTTONDOWN | WM_LBUTTONUP => {
                    if message == WM_LBUTTONUP && self.gesture.down.is_none() {
                        return;
                    }
                    // Record the actual surface before Windows dispatches this edge. COM hit tests
                    // happen on the worker. These user32 queries need no Explorer message round trip.
                    let window = unsafe { WindowFromPhysicalPoint(event.pt) };
                    let edge = Edge {
                        point: event.pt,
                        time: event.time,
                        window: window.0 as usize,
                    };
                    // Explorer may still own capture from the first click when the next
                    // down arrives. Only admit a continuation on the very same surface.
                    if window.is_invalid()
                        || !is_shell_window(window)
                        || modified_click()
                        || !mouse_state(window)
                            .allows(message == WM_LBUTTONUP || self.gesture.is_second_press(edge))
                    {
                        self.gesture.cancel();
                        return;
                    }
                    if message == WM_LBUTTONDOWN {
                        self.gesture.pressed(edge);
                    } else if let Some(points) = self.gesture.released(edge) {
                        let _ = self.candidates.try_send(Candidate {
                            points,
                            queued_at: Instant::now(),
                            sequence: INPUT_SEQUENCE.load(Ordering::Relaxed),
                            foreground: unsafe { GetForegroundWindow() }.0 as usize,
                        });
                    }
                }
                // A competing button or wheel gesture breaks the double click.
                _ => self.gesture.cancel(),
            }
        }
    }

    fn modified_click() -> bool {
        [
            VK_SHIFT,
            VK_CONTROL,
            VK_MENU,
            VK_LWIN,
            VK_RWIN,
            VK_RBUTTON,
            VK_MBUTTON,
            VK_XBUTTON1,
            VK_XBUTTON2,
        ]
        .into_iter()
        .any(|key| unsafe { GetAsyncKeyState(i32::from(key.0)) < 0 })
    }

    fn is_shell_window(window: HWND) -> bool {
        let pid = window_pid(unsafe { GetShellWindow() });
        pid != 0 && window_pid(window) == pid
    }

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum MouseState {
        Free,
        OwnCapture,
        Blocked,
    }

    impl MouseState {
        fn allows(self, continuation: bool) -> bool {
            self == Self::Free || (continuation && self == Self::OwnCapture)
        }

        fn include(self, window: HWND, info: &GUITHREADINFO) -> Self {
            let blocked = GUI_INMENUMODE | GUI_POPUPMENUMODE | GUI_SYSTEMMENUMODE | GUI_INMOVESIZE;
            if self == Self::Blocked || (info.flags & blocked).0 != 0 {
                Self::Blocked
            } else if info.hwndCapture.is_invalid() {
                self
            } else if info.hwndCapture == window {
                Self::OwnCapture
            } else {
                Self::Blocked
            }
        }
    }

    fn mouse_state(window: HWND) -> MouseState {
        let window_thread = unsafe { GetWindowThreadProcessId(window, None) };
        if window_thread == 0 {
            return MouseState::Blocked;
        }
        let mut state = MouseState::Free;
        for id in [0, window_thread] {
            let mut info = GUITHREADINFO {
                cbSize: size_of::<GUITHREADINFO>() as u32,
                ..Default::default()
            };
            if unsafe { GetGUIThreadInfo(id, &mut info) }.is_err() {
                return MouseState::Blocked;
            }
            state = state.include(window, &info);
            if state == MouseState::Blocked {
                break;
            }
        }
        state
    }

    #[derive(Clone, Copy)]
    struct Edge {
        point: POINT,
        time: u32,
        window: usize,
    }

    struct Gesture {
        interval: u32,
        double_click_radius: (u32, u32),
        drag_radius: (u32, u32),
        down: Option<Edge>,
        previous: Option<[Edge; 2]>,
    }

    impl Gesture {
        fn cancel(&mut self) {
            self.down = None;
            self.previous = None;
        }

        fn is_second_press(&self, edge: Edge) -> bool {
            self.down.is_none()
                && self.previous.is_some_and(|[first, _]| {
                    edge.window == first.window
                        && edge.time.wrapping_sub(first.time) <= self.interval
                        && within(edge.point, first.point, self.double_click_radius)
                })
        }

        fn pressed(&mut self, edge: Edge) {
            if self.down.is_some() {
                self.cancel();
            }
            self.down = Some(edge);
        }

        fn moved(&mut self, point: POINT) {
            if self
                .down
                .is_some_and(|down| !within(point, down.point, self.drag_radius))
            {
                self.cancel();
            }
        }

        fn released(&mut self, up: Edge) -> Option<[Edge; 4]> {
            self.moved(up.point);
            let down = self.down.take()?;
            if down.window != up.window || up.time.wrapping_sub(down.time) > self.interval {
                self.cancel();
                return None;
            }
            if !self.is_second_press(down) {
                self.previous = Some([down, up]);
                return None;
            }
            let [first_down, first_up] = self.previous.take()?;
            Some([first_down, first_up, down, up])
        }
    }

    fn within(a: POINT, b: POINT, radius: (u32, u32)) -> bool {
        a.x.abs_diff(b.x) < radius.0 && a.y.abs_diff(b.y) < radius.1
    }

    fn interrupts_pending(message: u32) -> bool {
        message != WM_MOUSEMOVE
    }

    struct Candidate {
        points: [Edge; 4],
        queued_at: Instant,
        sequence: u64,
        foreground: usize,
    }

    impl Candidate {
        fn valid(&self, age: Duration, sequence: u64, foreground: usize) -> bool {
            age <= CANDIDATE_MAX_AGE && sequence == self.sequence && foreground == self.foreground
        }

        fn current(&self) -> bool {
            let foreground = unsafe { GetForegroundWindow() }.0 as usize;
            self.valid(
                self.queued_at.elapsed(),
                INPUT_SEQUENCE.load(Ordering::Relaxed),
                foreground,
            )
        }
    }

    // Never reuse results between gestures. Each distinct down/up location must be blank.
    fn unique_points(edges: &[Edge; 4]) -> impl Iterator<Item = POINT> + '_ {
        edges.iter().enumerate().filter_map(|(index, edge)| {
            let p = edge.point;
            (!edges[..index]
                .iter()
                .any(|e| e.point.x == p.x && e.point.y == p.y))
            .then_some(p)
        })
    }

    fn evaluate_candidates(pending: mpsc::Receiver<Candidate>, token: Arc<()>) {
        unsafe {
            if CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_err() {
                return;
            }
            for candidate in pending {
                if !candidate.current() {
                    continue;
                }
                let Some(view) = blank_desktop_view(&candidate) else {
                    continue;
                };
                // Serialize the final post with disable. An old worker cannot toggle after a restart.
                let current = SESSION.lock().unwrap();
                if current
                    .as_ref()
                    .is_some_and(|s| Arc::ptr_eq(&s.token, &token))
                    && candidate.current()
                {
                    let _ = PostMessageW(Some(view), WM_COMMAND, TOGGLE_DESKTOP_ICONS, LPARAM(0));
                }
            }
            CoUninitialize();
        }
    }

    fn blank_desktop_view(candidate: &Candidate) -> Option<HWND> {
        let points = &candidate.points;
        unsafe {
            let window = HWND(points[0].window as *mut _);
            if !is_shell_window(window) {
                return None;
            }
            let view = desktop_shell_view()?.GetWindow().ok()?;
            let list =
                FindWindowExW(Some(view), None, w!("SysListView32"), w!("FolderView")).ok()?;
            let visible = IsWindowVisible(list).as_bool();
            let on_same_surface = || {
                candidate.current()
                    && unique_points(points).all(|point| WindowFromPhysicalPoint(point) == window)
            };
            if visible {
                if window != list || !on_same_surface() || !blank_list_points(list, candidate) {
                    return None;
                }
            } else {
                // When the list is hidden, uncovered clicks can land on the view or its own
                // wallpaper host. Do not treat other Progman/WorkerW windows as this desktop.
                let host = GetAncestor(view, GA_PARENT);
                if window != view && (window != host || !is_wallpaper_host(host)) {
                    return None;
                }
            }
            // Only the worker may wait for Explorer to process the last button-up.
            // Keep the global candidate deadline and require a fully released desktop.
            let started = Instant::now();
            loop {
                if !on_same_surface()
                    || !is_shell_window(view)
                    || IsWindowVisible(list).as_bool() != visible
                    || GetAsyncKeyState(i32::from(VK_LBUTTON.0)) < 0
                    || modified_click()
                {
                    return None;
                }
                match mouse_state(window) {
                    MouseState::Free => return Some(view),
                    MouseState::OwnCapture if started.elapsed() < Duration::from_millis(120) => {
                        thread::sleep(Duration::from_millis(8));
                    }
                    _ => return None,
                }
            }
        }
    }

    fn is_wallpaper_host(window: HWND) -> bool {
        let mut class = [0u16; 32];
        let len = unsafe { GetClassNameW(window, &mut class) } as usize;
        let class = &class[..len];
        // The wide literals are static and nul-terminated.
        unsafe { class == w!("Progman").as_wide() || class == w!("WorkerW").as_wide() }
    }

    fn blank_list_points(list: HWND, candidate: &Candidate) -> bool {
        unsafe {
            let mut object = std::ptr::null_mut();
            if AccessibleObjectFromWindow(
                list,
                OBJID_CLIENT.0 as u32,
                &IAccessible::IID,
                &mut object,
            )
            .is_err()
                || object.is_null()
            {
                return false;
            }
            let accessible = IAccessible::from_raw(object);
            // Require the list client, then accept only hits on the client itself. Icon images and
            // labels are children. Unknown roles/results decline the gesture without reading names.
            candidate.current()
                && is_variant_integer(
                    accessible.get_accRole(&VARIANT::from(CHILDID_SELF)).ok(),
                    ROLE_SYSTEM_LIST as i32,
                )
                && unique_points(&candidate.points).all(|point| {
                    candidate.current()
                        && is_variant_integer(
                            accessible.accHitTest(point.x, point.y).ok(),
                            CHILDID_SELF,
                        )
                })
        }
    }

    fn is_variant_integer(value: Option<VARIANT>, expected: i32) -> bool {
        value.is_some_and(|value| {
            value.vt() == VT_I4 && i32::try_from(&value).ok() == Some(expected)
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn sample_candidate() -> Candidate {
            let edge = Edge {
                point: POINT { x: -4, y: 8 },
                time: 12,
                window: 5,
            };
            Candidate {
                points: [edge; 4],
                queued_at: Instant::now(),
                sequence: 17,
                foreground: 2,
            }
        }

        #[test]
        fn startup_latency_has_a_deadline_but_no_minimum_wait() {
            let c = sample_candidate();
            for us in [0, 36450, 419629, 855130, 959091, 874489, 1184005, 1_500_000] {
                assert!(c.valid(Duration::from_micros(us), 17, 2));
            }
            assert!(!c.valid(Duration::from_micros(1_500_001), 17, 2));
        }

        #[test]
        fn a_new_action_or_changed_foreground_cancels_even_a_fast_result() {
            use windows::Win32::UI::WindowsAndMessaging::{WM_MOUSEWHEEL, WM_RBUTTONDOWN};
            let c = sample_candidate();
            assert!(!interrupts_pending(WM_MOUSEMOVE));
            for msg in [WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEWHEEL, WM_RBUTTONDOWN] {
                let sequence = c.sequence + u64::from(interrupts_pending(msg));
                assert!(!c.valid(Duration::from_millis(1), sequence, 2));
            }
            assert!(!c.valid(Duration::from_millis(1), 17, 3));
        }

        #[test]
        fn checks_every_distinct_position_once_per_gesture() {
            let mut c = sample_candidate();
            assert_eq!(unique_points(&c.points).count(), 1);
            c.points[1].point.x += 1;
            c.points[3].point.y -= 1;
            assert_eq!(
                unique_points(&c.points)
                    .map(|p| (p.x, p.y))
                    .collect::<Vec<_>>(),
                vec![(-4, 8), (-3, 8), (-4, 7)]
            );
            c.points[2].point.y += 1;
            assert_eq!(unique_points(&c.points).count(), 4);
        }

        #[test]
        fn explorer_capture_only_allows_a_matching_second_press() {
            let mut gesture = Gesture {
                interval: 500,
                double_click_radius: (2, 2),
                drag_radius: (4, 4),
                down: None,
                previous: None,
            };
            let edge = |x, time, window| Edge {
                point: POINT { x, y: 40 },
                time,
                window,
            };
            let first = edge(40, 9728, 1);
            let second = edge(40, 9896, 1);
            let wnd = HWND(1usize as *mut _);
            let held = GUITHREADINFO {
                hwndCapture: wnd,
                ..Default::default()
            };
            let state = MouseState::Free
                .include(wnd, &held)
                .include(wnd, &GUITHREADINFO::default());
            assert_eq!(state, MouseState::OwnCapture);
            assert!(!state.allows(gesture.is_second_press(first)));
            gesture.pressed(first);
            assert!(gesture.released(edge(40, 9824, 1)).is_none());
            assert!(!state.allows(gesture.is_second_press(edge(42, 9896, 1))));
            assert!(!state.allows(gesture.is_second_press(edge(40, 10229, 1))));
            assert!(!state.allows(gesture.is_second_press(edge(40, 9896, 2))));
            assert!(state.allows(gesture.is_second_press(second)));
            gesture.pressed(second);
            assert!(!state.allows(gesture.is_second_press(second)));
            assert!(gesture.released(edge(40, 9970, 1)).is_some());
            assert!(!state.allows(false));
            assert!(MouseState::Free.allows(false));
        }

        #[test]
        fn menu_drag_and_foreign_capture_always_block() {
            let wnd = HWND(1usize as *mut _);
            for flags in [
                GUI_INMENUMODE,
                GUI_POPUPMENUMODE,
                GUI_SYSTEMMENUMODE,
                GUI_INMOVESIZE,
            ] {
                let info = GUITHREADINFO {
                    flags,
                    hwndCapture: wnd,
                    ..Default::default()
                };
                assert!(!MouseState::Free.include(wnd, &info).allows(true));
            }
            let foreign = GUITHREADINFO {
                hwndCapture: HWND(2usize as *mut _),
                ..Default::default()
            };
            assert!(!MouseState::OwnCapture.include(wnd, &foreign).allows(true));
            let own = GUITHREADINFO {
                hwndCapture: wnd,
                ..Default::default()
            };
            assert!(
                !MouseState::Free
                    .include(wnd, &foreign)
                    .include(wnd, &own)
                    .allows(true)
            );
        }

        #[test]
        fn requires_two_completed_clicks_on_the_same_surface() {
            let mut gesture = Gesture {
                interval: 500,
                double_click_radius: (3, 3),
                drag_radius: (4, 4),
                down: None,
                previous: None,
            };
            let edge = |x, time, window| Edge {
                point: POINT { x, y: -10 },
                time,
                window,
            };
            let click = |gesture: &mut Gesture, x, time: u32, window| {
                gesture.pressed(edge(x, time, window));
                gesture
                    .released(edge(x, time.wrapping_add(20), window))
                    .is_some()
            };

            assert!(!click(&mut gesture, -50, u32::MAX - 50, 1));
            assert!(click(&mut gesture, -49, 50, 1));
            assert!(!click(&mut gesture, -49, 100, 1)); // A third click cannot reuse the pair.
            assert!(!click(&mut gesture, -49, 150, 2));
            assert!(!click(&mut gesture, -46, 200, 2)); // Outside the double-click rectangle.
            assert!(!click(&mut gesture, -46, 701, 2)); // Outside the double-click interval.

            gesture.pressed(edge(-46, 720, 2));
            gesture.moved(POINT { x: -42, y: -10 });
            assert!(gesture.released(edge(-46, 740, 2)).is_none()); // Dragged away and returned.
            assert!(!click(&mut gesture, -46, 770, 2));
            gesture.pressed(edge(-46, 800, 2));
            assert!(gesture.released(edge(-46, 820, 1)).is_none()); // Released on another surface.
            assert!(!click(&mut gesture, -46, 850, 2));
            gesture.cancel(); // A competing gesture or menu.
            assert!(!click(&mut gesture, -46, 900, 2));
            assert!(click(&mut gesture, -46, 950, 2));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Live round trip on this PC's desktop: positions read, written back unchanged, read again (moves nothing).
    #[test]
    #[ignore]
    fn the_desktop_layout_round_trips() {
        let before = snapshot().expect("desktop icons readable (auto-arrange off)");
        before.reapply();
        let after = snapshot().expect("readable again");
        let pts = |l: &Layout| l.items.iter().map(|(_, p)| (p.x, p.y)).collect::<Vec<_>>();
        assert_eq!(pts(&before), pts(&after));
        println!("{} icons kept", before.items.len());
    }
}
