//! Drag and drop for the dock and shelf: files and text dropped on a dock window, and a file dragged out into Explorer
//! or any app. Only a copy is ever offered: the file stays where it is.

use std::sync::OnceLock;

use windows::Win32::Foundation::{E_FAIL, HGLOBAL, HWND, LPARAM, POINT, POINTL, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, IDataObject, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{
    CF_HDROP, CF_UNICODETEXT, CLIPBOARD_FORMAT, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE, IDropTarget, IDropTarget_Impl, OleGetClipboard, OleInitialize, OleUninitialize,
    RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Shell::{BHID_DataObject, DragQueryFileW, HDROP, IShellItem, SHCreateItemFromParsingName, SHDoDragDrop};
use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, WM_APP};
use windows::core::{HSTRING, Ref, implement};

/// What a drop (or the clipboard) holds.
#[derive(Clone, Debug, PartialEq)]
pub enum Dropped {
    Files(Vec<String>),
    Text(String),
}

/// Longest text taken, UTF-16 units.
const MAX_TEXT: usize = 1 << 20;

// ---------------------------------------------------------------- in

fn format(f: CLIPBOARD_FORMAT) -> FORMATETC {
    FORMATETC { cfFormat: f.0, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 }
}

fn offers(data: &IDataObject) -> bool {
    unsafe { data.QueryGetData(&format(CF_HDROP)).is_ok() || data.QueryGetData(&format(CF_UNICODETEXT)).is_ok() }
}

fn files(data: &IDataObject) -> Option<Vec<String>> {
    unsafe {
        let mut m = data.GetData(&format(CF_HDROP)).ok()?;
        let h = HDROP(m.u.hGlobal.0);
        let paths: Vec<String> = (0..DragQueryFileW(h, u32::MAX, None))
            .filter_map(|i| {
                let mut buf = vec![0u16; DragQueryFileW(h, i, None) as usize + 1];
                let n = DragQueryFileW(h, i, Some(&mut buf)) as usize;
                (n > 0).then(|| String::from_utf16_lossy(&buf[..n]))
            })
            .collect();
        ReleaseStgMedium(&mut m);
        (!paths.is_empty()).then_some(paths)
    }
}

/// Files first: apps that offer both mean the file.
fn read(data: &IDataObject) -> Option<Dropped> {
    if let Some(paths) = files(data) {
        return Some(Dropped::Files(paths));
    }
    unsafe {
        let mut m = data.GetData(&format(CF_UNICODETEXT)).ok()?;
        let g = m.u.hGlobal;
        let p = GlobalLock(g) as *const u16;
        let text = (!p.is_null()).then(|| {
            let all = std::slice::from_raw_parts(p, (GlobalSize(g) / 2).min(MAX_TEXT));
            let s = String::from_utf16_lossy(&all[..all.iter().position(|c| *c == 0).unwrap_or(all.len())]);
            let _ = GlobalUnlock(g);
            s
        });
        ReleaseStgMedium(&mut m);
        text.filter(|t| !t.trim().is_empty()).map(Dropped::Text)
    }
}

/// The files or the text on the clipboard. Call it on a thread of its own (STA).
pub fn clipboard() -> Option<Dropped> {
    unsafe {
        OleInitialize(None).ok()?;
        let got = OleGetClipboard().ok().and_then(|d| read(&d));
        OleUninitialize();
        got
    }
}

/// Where drops go: the window, the point (client physical px), what was dropped. Set once at start.
pub type Sink = Box<dyn Fn(isize, i32, i32, Dropped) + Send + Sync>;
static SINK: OnceLock<Sink> = OnceLock::new();

pub fn on_drop(sink: Sink) {
    let _ = SINK.set(sink);
}

/// Where a drag over a dock window is (client physical px), None once it left or dropped: hovering an app icon
/// brings that app forward unless the drag contains a pinnable item.
pub type HoverSink = Box<dyn Fn(isize, Option<(i32, i32)>, bool) + Send + Sync>;
static HOVER: OnceLock<HoverSink> = OnceLock::new();

pub fn on_hover(sink: HoverSink) {
    let _ = HOVER.set(sink);
}

fn hover(hwnd: isize, pt: Option<&POINTL>, pinnable: bool) {
    let Some(sink) = HOVER.get() else { return };
    sink(hwnd, pt.map(|pt| {
        let mut p = POINT { x: pt.x, y: pt.y };
        let _ = unsafe { ScreenToClient(HWND(hwnd as *mut _), &mut p) };
        (p.x, p.y)
    }), pinnable);
}

#[implement(IDropTarget)]
struct Target {
    hwnd: isize,
    /// The drag over the window holds something we take.
    ok: std::cell::Cell<bool>,
    pinnable: std::cell::Cell<bool>,
}

impl Target_Impl {
    unsafe fn answer(&self, effect: *mut DROPEFFECT) {
        unsafe { *effect = if self.ok.get() { *effect & DROPEFFECT_COPY } else { DROPEFFECT_NONE } };
    }
}

impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(&self, data: Ref<IDataObject>, _keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> windows::core::Result<()> {
        self.ok.set(data.as_ref().is_some_and(offers));
        // Inspect the paths only on entry, never on every mouse move or for text-only drags.
        let pinnable = data.as_ref()
            .filter(|d| unsafe { d.QueryGetData(&format(CF_HDROP)).is_ok() })
            .and_then(files)
            .is_some_and(|paths| paths.iter().any(|p| super::apps_enum::drop_name(std::path::Path::new(p)).is_some()));
        self.pinnable.set(pinnable);
        hover(self.hwnd, Some(pt), pinnable);
        unsafe { self.answer(effect) };
        Ok(())
    }

    fn DragOver(&self, _keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> windows::core::Result<()> {
        hover(self.hwnd, Some(pt), self.pinnable.get());
        unsafe { self.answer(effect) };
        Ok(())
    }

    fn DragLeave(&self) -> windows::core::Result<()> {
        hover(self.hwnd, None, false);
        Ok(())
    }

    fn Drop(&self, data: Ref<IDataObject>, _keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> windows::core::Result<()> {
        unsafe { self.answer(effect) };
        hover(self.hwnd, None, false);
        if let (Some(got), Some(sink)) = (data.as_ref().and_then(read), SINK.get()) {
            let mut p = POINT { x: pt.x, y: pt.y };
            let _ = unsafe { ScreenToClient(HWND(self.hwnd as *mut _), &mut p) };
            sink(self.hwnd, p.x, p.y, got);
        }
        Ok(())
    }
}

/// Start (or stop) taking drops on `hwnd`. The targets live on one STA thread: OLE calls them there, so the UI thread's
/// own COM mode does not matter.
pub fn accept(hwnd: HWND, on: bool) {
    static THREAD: OnceLock<u32> = OnceLock::new();
    let thread = *THREAD.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel();
        let _ = std::thread::Builder::new().name("lucent-drop".into()).spawn(move || unsafe {
            let mut m = MSG::default();
            // Makes the queue, so the first post is not lost.
            let _ = PeekMessageW(&mut m, None, 0, 0, PM_NOREMOVE);
            if let Err(e) = OleInitialize(None) {
                eprintln!("lucent-obsidian: drops: {e}");
            }
            let _ = tx.send(GetCurrentThreadId());
            while GetMessageW(&mut m, None, 0, 0).0 > 0 {
                if m.hwnd.is_invalid() && m.message == WM_APP {
                    let hwnd = HWND(m.wParam.0 as *mut _);
                    if m.lParam.0 == 0 {
                        let _ = RevokeDragDrop(hwnd);
                        continue;
                    }
                    let target: IDropTarget = Target { hwnd: m.wParam.0 as isize, ok: Default::default(), pinnable: Default::default() }.into();
                    if let Err(e) = RegisterDragDrop(hwnd, &target) {
                        eprintln!("lucent-obsidian: drops: {e}");
                    }
                } else {
                    DispatchMessageW(&m);
                }
            }
        });
        rx.recv().unwrap_or_default()
    });
    let _ = unsafe { PostThreadMessageW(thread, WM_APP, WPARAM(hwnd.0 as usize), LPARAM(on as isize)) };
}

// ---------------------------------------------------------------- out

/// Explorer's own data object for one file (CF_HDROP, shell ids, drag picture), with its `text` for apps that take text.
fn data_object(path: &str, text: Option<&str>) -> windows::core::Result<IDataObject> {
    unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path), None)?;
        let data: IDataObject = item.BindToHandler(None, &BHID_DataObject)?;
        if let Some(t) = text {
            put_text(&data, t)?;
        }
        Ok(data)
    }
}

fn put_text(data: &IDataObject, text: &str) -> windows::core::Result<()> {
    let bytes: Vec<u8> = text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
    let g: HGLOBAL = super::clipboard::global_from(&bytes).map_err(|e| windows::core::Error::new(E_FAIL, e))?;
    let m = STGMEDIUM { tymed: TYMED_HGLOBAL.0 as u32, u: STGMEDIUM_0 { hGlobal: g }, pUnkForRelease: std::mem::ManuallyDrop::new(None) };
    // true: the data object owns the memory from here.
    unsafe { data.SetData(&format(CF_UNICODETEXT), &m, true) }
}

/// Runs the whole drag, until the button is let go; true = dropped somewhere. Call it on its own thread: OLE needs an
/// STA and the UI thread may be in another COM mode. `ui_thread` got the press: its mouse capture and button state are
/// shared for the time of the drag.
pub fn copy_out(path: &str, text: Option<&str>, ui_thread: u32) -> Result<bool, String> {
    drag(|| data_object(path, text), ui_thread)
}

fn drag(data: impl FnOnce() -> windows::core::Result<IDataObject>, ui_thread: u32) -> Result<bool, String> {
    unsafe {
        OleInitialize(None).map_err(|e| e.to_string())?;
        let me = GetCurrentThreadId();
        let attached = AttachThreadInput(me, ui_thread, true).as_bool();
        let r = data().and_then(|data| SHDoDragDrop(None, &data, None, DROPEFFECT_COPY));
        if attached {
            let _ = AttachThreadInput(me, ui_thread, false);
        }
        OleUninitialize();
        r.map(|effect| effect != DROPEFFECT(0)).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows::Win32::Foundation::LRESULT;
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
    use windows::Win32::UI::Input::KeyboardAndMouse::{INPUT, INPUT_0, INPUT_MOUSE, MOUSE_EVENT_FLAGS, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEINPUT, SendInput, SetCapture};
    use windows::Win32::UI::Shell::SHCreateDataObject;
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::w;

    static DROPPED: std::sync::Mutex<Vec<Dropped>> = std::sync::Mutex::new(Vec::new());
    static PRESSED: AtomicBool = AtomicBool::new(false);

    #[test]
    fn explorer_pin_reads_a_shell_drag_without_moving_the_file() {
        use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile};
        use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
        use windows::core::Interface;
        // A real .lnk and shell data object, without taking over the desktop or moving the pointer.
        std::thread::spawn(|| unsafe {
            OleInitialize(None).unwrap();
            let exe = std::env::current_exe().unwrap();
            let dir = std::env::temp_dir().join(format!("lucent-shell-drag-{}", std::process::id()));
            std::fs::create_dir(&dir).unwrap();
            let path = dir.join("My App.lnk");
            let file = path.to_str().unwrap();
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
            link.SetPath(&HSTRING::from(exe.as_os_str())).unwrap();
            link.cast::<IPersistFile>().unwrap().Save(&HSTRING::from(file), true).unwrap();
            drop(link);
            let data = data_object(file, None).unwrap();
            let target: IDropTarget = Target { hwnd: 0, ok: Default::default(), pinnable: Default::default() }.into();
            let mut effect = DROPEFFECT_COPY;
            target.DragEnter(&data, Default::default(), POINTL::default(), &mut effect).unwrap();
            assert!(target.cast_object_ref::<Target>().unwrap().pinnable.get());
            target.DragOver(Default::default(), POINTL::default(), &mut effect).unwrap();
            assert_eq!(effect, DROPEFFECT_COPY);
            let Some(Dropped::Files(paths)) = read(&data) else { panic!("no file in the drop") };
            target.Drop(&data, Default::default(), POINTL::default(), &mut effect).unwrap();
            drop(target);
            drop(data);
            OleUninitialize();
            let pin = crate::win32::apps_enum::dropped_pin(paths[0].clone()).unwrap();
            // The shell may hand back the 8.3 form of the temp folder (RUNNER~1 on CI): compare the files, not the strings.
            let same = |p: &str| std::fs::canonicalize(p).unwrap() == std::fs::canonicalize(file).unwrap();
            assert!(same(&pin.target) && same(&pin.icon_key), "{} / {}", pin.target, pin.icon_key);
            assert_eq!(pin.name, "My App");
            assert!(pin.exe.unwrap().eq_ignore_ascii_case(exe.to_str().unwrap()));
            std::fs::remove_file(path).unwrap();
            std::fs::remove_dir(dir).unwrap();
        }).join().unwrap();
    }

    extern "system" fn proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        unsafe {
            match m {
                WM_LBUTTONDOWN => {
                    SetCapture(h);
                    PRESSED.store(true, Ordering::SeqCst);
                }
                _ => return DefWindowProcW(h, m, wp, lp),
            }
            LRESULT(0)
        }
    }

    fn mouse(flags: MOUSE_EVENT_FLAGS) {
        let i = INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: MOUSEINPUT { dwFlags: flags, ..Default::default() } } };
        unsafe { SendInput(&[i], size_of::<INPUT>() as i32) };
    }

    /// Moves the real mouse for two seconds over two throw-away windows: a press in the first one (its thread in the
    /// other COM mode, like the dock's can be), a drop in the second one.
    #[test]
    #[ignore]
    fn live_drags_bring_files_and_text_and_keep_the_file() {
        on_drop(Box::new(|_, _, _, d| DROPPED.lock().unwrap().push(d)));
        let path = std::env::temp_dir().join("lucent-drag.txt");
        std::fs::write(&path, "x").unwrap();
        let file = path.to_string_lossy().into_owned();
        live(&file, false);
        live(&file, true);
        assert_eq!(*DROPPED.lock().unwrap(), [Dropped::Files(vec![file]), Dropped::Text("Été à Paris".into())]);
        assert!(path.exists());
        let _ = std::fs::remove_file(path);
    }

    fn live(file: &str, text_only: bool) {
        let file = file.to_string();
        PRESSED.store(false, Ordering::SeqCst);
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let class = WNDCLASSW { lpfnWndProc: Some(proc), lpszClassName: w!("LucentDragTest"), ..Default::default() };
            RegisterClassW(&class);
            let make = |x| CreateWindowExW(WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, w!("LucentDragTest"), w!("drag"), WS_POPUP | WS_VISIBLE, x, 300, 150, 150, None, None, None, None).unwrap();
            let (from, to) = (make(300), make(600));
            // Never press or drop on someone else's window.
            let (from_id, to_id) = (from.0 as isize, to.0 as isize);
            let over = |id: isize| {
                let mut p = Default::default();
                let _ = GetCursorPos(&mut p);
                WindowFromPoint(p).0 as isize == id
            };
            accept(to, true);
            let ui = GetCurrentThreadId();
            let drive = std::thread::spawn(move || {
                let nap = |ms| std::thread::sleep(std::time::Duration::from_millis(ms));
                let mut old = Default::default();
                let _ = GetCursorPos(&mut old);
                let _ = SetCursorPos(375, 375);
                nap(300);
                let mut pressed = false;
                if over(from_id) {
                    mouse(MOUSEEVENTF_LEFTDOWN);
                    for _ in 0..100 {
                        nap(10);
                        pressed = PRESSED.load(Ordering::SeqCst);
                        if pressed {
                            break;
                        }
                    }
                }
                if !pressed {
                    mouse(MOUSEEVENTF_LEFTUP);
                    let _ = SetCursorPos(old.x, old.y);
                    let _ = PostThreadMessageW(ui, WM_QUIT, WPARAM(0), LPARAM(0));
                    return (false, false, None);
                }
                let drag = std::thread::spawn(move || {
                    if !text_only {
                        return copy_out(&file, Some("Été à Paris"), ui);
                    }
                    drag(|| SHCreateDataObject(None, None, None).and_then(|d: IDataObject| put_text(&d, "Été à Paris").map(|_| d)), ui)
                });
                nap(400);
                for x in (380..=675).step_by(5) {
                    let _ = SetCursorPos(x, 375);
                    nap(5);
                }
                nap(200);
                if !over(to_id) {
                    // Off target: back over our own first window, which takes no file.
                    let _ = SetCursorPos(375, 375);
                    nap(100);
                }
                mouse(MOUSEEVENTF_LEFTUP);
                nap(400);
                let done = drag.is_finished();
                let _ = SetCursorPos(old.x, old.y);
                let _ = PostThreadMessageW(ui, WM_QUIT, WPARAM(0), LPARAM(0));
                (pressed, done, if done { Some(drag.join().unwrap()) } else { None })
            });
            let mut m = MSG::default();
            while GetMessageW(&mut m, None, 0, 0).as_bool() {
                DispatchMessageW(&m);
            }
            assert_eq!(drive.join().unwrap(), (true, true, Some(Ok(true))));
            accept(to, false);
            let _ = (DestroyWindow(from), DestroyWindow(to));
        }
    }
}
