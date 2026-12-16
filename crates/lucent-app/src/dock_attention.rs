//! Shell attention stays attached to the window until it really takes the foreground.
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock};

use lucent_core::win32::apps_enum::{self, AppEntry};
use parking_lot::Mutex;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, PROPERTYKEY, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DeregisterShellHookWindow, DestroyWindow,
    EVENT_SYSTEM_FOREGROUND, GA_ROOT, GA_ROOTOWNER, GW_OWNER, GWL_EXSTYLE, GetAncestor,
    GetForegroundWindow, GetWindow, GetWindowLongPtrW, GetWindowTextLengthW,
    GetWindowThreadProcessId, RegisterClassW, RegisterShellHookWindow, RegisterWindowMessageW,
    WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WNDCLASSW, WS_EX_APPWINDOW,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{GUID, w};

const HSHELL_WINDOWDESTROYED: usize = 2;
const HSHELL_FLASH: usize = 0x8006;
const APPS_FOLDER: &str = "shell:AppsFolder\\";
const APP_USER_MODEL_ID: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
    pid: 5,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Identity {
    pid: u32,
    thread: u32,
}

impl Identity {
    fn read(hwnd: HWND) -> Option<Self> {
        let mut pid = 0;
        let thread = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        (pid != 0 && thread != 0).then_some(Self { pid, thread })
    }
}

#[derive(Default)]
struct State {
    enabled: bool,
    pending: HashMap<isize, Identity>,
    changed: Option<Arc<dyn Fn() + Send + Sync>>,
    shell_message: u32,
    taskbar_created: u32,
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(|| Mutex::new(State::default()));

/// Own this listener on the main window thread for as long as its event loop runs.
pub struct Hook {
    hwnd: HWND,
    foreground: HWINEVENTHOOK,
}

impl Hook {
    pub fn new(on_change: impl Fn() + Send + Sync + 'static) -> Result<Self, String> {
        unsafe {
            let instance = GetModuleHandleW(None).map_err(|e| e.to_string())?;
            let name = w!("LucentObsidianAttention");
            let class = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: instance.into(),
                lpszClassName: name,
                ..Default::default()
            };
            let _ = RegisterClassW(&class);
            let shell_message = RegisterWindowMessageW(w!("SHELLHOOK"));
            let taskbar_created = RegisterWindowMessageW(w!("TaskbarCreated"));
            if shell_message == 0 || taskbar_created == 0 {
                return Err("could not register shell attention messages".into());
            }
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, name, w!(""), WS_POPUP,
                0, 0, 0, 0, None, None, Some(instance.into()), None,
            ).map_err(|e| e.to_string())?;
            let foreground = SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None,
                Some(foreground_changed), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            );
            *STATE.lock() = State {
                changed: Some(Arc::new(on_change)), shell_message, taskbar_created, ..State::default()
            };
            let hook = Self { hwnd, foreground };
            if foreground.is_invalid() || !RegisterShellHookWindow(hwnd).as_bool() {
                return Err("could not register the shell attention listener".into());
            }
            Ok(hook)
        }
    }

    pub fn set_enabled(&self, enabled: bool) {
        update(|state| {
            state.enabled = enabled;
            if enabled || state.pending.is_empty() {
                return false;
            }
            state.pending.clear();
            true
        });
    }
}

impl Drop for Hook {
    fn drop(&mut self) {
        *STATE.lock() = State::default();
        unsafe {
            if !self.foreground.is_invalid() {
                let _ = UnhookWinEvent(self.foreground);
            }
            let _ = DeregisterShellHookWindow(self.hwnd);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

fn update(f: impl FnOnce(&mut State) -> bool) {
    let notify = {
        let mut state = STATE.lock();
        if f(&mut state) { state.changed.clone() } else { None }
    };
    if let Some(notify) = notify {
        notify();
    }
}

fn hwnd_of(raw: isize) -> HWND {
    HWND(raw as *mut _)
}

fn foreground_group(hwnd: HWND) -> HWND {
    unsafe { GetAncestor(hwnd, GA_ROOTOWNER) }
}

fn belongs_to_foreground(hwnd: HWND, foreground: HWND) -> bool {
    !foreground.is_invalid() && (hwnd == foreground || hwnd == foreground_group(foreground))
}

fn attention_window(hwnd: HWND) -> bool {
    unsafe {
        if GetAncestor(hwnd, GA_ROOT) != hwnd || GetWindowTextLengthW(hwnd) == 0 {
            return false;
        }
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        if style & WS_EX_TOOLWINDOW.0 != 0 {
            return false;
        }
        let owned = GetWindow(hwnd, GW_OWNER).is_ok_and(|owner| !owner.is_invalid());
        if (owned || style & WS_EX_NOACTIVATE.0 != 0) && style & WS_EX_APPWINDOW.0 == 0 {
            return false;
        }
        let mut cloaked = 0u32;
        let result = DwmGetWindowAttribute(
            hwnd, DWMWA_CLOAKED, (&mut cloaked as *mut u32).cast(), std::mem::size_of::<u32>() as u32,
        );
        result.is_err() || cloaked == 0
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, kind: WPARAM, target: LPARAM) -> LRESULT {
    let (shell, taskbar, enabled) = {
        let state = STATE.lock();
        (state.shell_message, state.taskbar_created, state.enabled)
    };
    if msg != 0 && msg == taskbar {
        unsafe {
            let _ = DeregisterShellHookWindow(hwnd);
            if !RegisterShellHookWindow(hwnd).as_bool() {
                eprintln!("lucent-obsidian: could not re-register shell attention after Explorer restarted");
            }
        }
        return LRESULT(0);
    }
    if msg != 0 && msg == shell {
        let target = hwnd_of(target.0);
        match kind.0 {
            HSHELL_FLASH if enabled => {
                if let Some(identity) = Identity::read(target).filter(|id| id.pid != std::process::id()) {
                    if attention_window(target) && !belongs_to_foreground(target, unsafe { GetForegroundWindow() }) {
                        update(|state| state.enabled && state.pending.insert(target.0 as isize, identity) != Some(identity));
                    }
                }
            }
            // Hiding to the tray can emit this too. A still-live HWND keeps its outstanding flash.
            HSHELL_WINDOWDESTROYED => {
                update(|state| discard_dead(&mut state.pending, target.0 as isize, Identity::read(target)));
            }
            _ => {}
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, kind, target) }
}

fn discard_dead(pending: &mut HashMap<isize, Identity>, handle: isize, current: Option<Identity>) -> bool {
    if pending.get(&handle).copied() == current {
        return false;
    }
    pending.remove(&handle).is_some()
}

unsafe extern "system" fn foreground_changed(
    _hook: HWINEVENTHOOK, _event: u32, hwnd: HWND, object: i32, child: i32, _thread: u32, _time: u32,
) {
    if object == 0 && child == 0 && !hwnd.is_invalid() {
        let root = foreground_group(hwnd).0 as isize;
        update(|state| {
            let exact = state.pending.remove(&(hwnd.0 as isize)).is_some();
            state.pending.remove(&root).is_some() || exact
        });
    }
}

fn pending_windows() -> HashMap<isize, Identity> {
    let mut state = STATE.lock();
    if !state.pending.is_empty() {
        let foreground = unsafe { GetForegroundWindow() };
        state.pending.retain(|&raw, id| {
            let hwnd = hwnd_of(raw);
            !belongs_to_foreground(hwnd, foreground) && Identity::read(hwnd) == Some(*id)
        });
    }
    state.pending.clone()
}

/// Resolve exact listed windows first. Hidden windows can keep flashing an existing pinned icon
/// without becoming clickable entries in the normal window list.
pub fn app_ids(list: &[AppEntry]) -> HashSet<String> {
    let mut remaining = pending_windows();
    let mut matched = HashSet::new();
    if remaining.is_empty() {
        return matched;
    }
    for app in list {
        for window in &app.windows {
            if remaining.remove(&(window.hwnd as isize)).is_some() {
                matched.insert(app.id.clone());
            }
        }
    }
    if remaining.is_empty() {
        return matched;
    }
    for (raw, identity) in remaining {
        let hwnd = hwnd_of(raw);
        let id = window_app_id(hwnd);
        let path = apps_enum::process_image_path(identity.pid);
        let Some(app) = list.iter().find(|app| {
            if let Some(id) = id.as_deref() {
                return [&app.id, &app.icon_key].into_iter().any(|key| {
                    key.get(..APPS_FOLDER.len()).is_some_and(|p| p.eq_ignore_ascii_case(APPS_FOLDER))
                        && key[APPS_FOLDER.len()..].eq_ignore_ascii_case(id)
                });
            }
            app.exe_path.as_deref().zip(path.as_deref()).is_some_and(|(exe, window)| exe_matches(exe, window))
        }) else { continue };
        matched.insert(app.id.clone());
    }
    matched
}

fn window_app_id(hwnd: HWND) -> Option<String> {
    unsafe {
        let initialized = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let id = (|| {
            let store: IPropertyStore = SHGetPropertyStoreForWindow(hwnd).ok()?;
            let value = store.GetValue(&APP_USER_MODEL_ID).ok()?;
            let text = PropVariantToStringAlloc(&value).ok()?;
            let id = text.to_string().ok();
            CoTaskMemFree(Some(text.0.cast()));
            id.filter(|id| id.contains("_crx_") || id.contains('!'))
        })();
        if initialized {
            CoUninitialize();
        }
        id
    }
}

fn exe_matches(pin: &str, window: &str) -> bool {
    let pin = pin.to_ascii_lowercase().replace('/', "\\");
    let window = window.to_ascii_lowercase().replace('/', "\\");
    pin == window || matches!(
        (pin.rsplit_once('\\'), window.rsplit_once('\\')),
        (Some((folder, file)), Some((_, name))) if file == name && window.starts_with(&format!("{folder}\\"))
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_unregister_keeps_the_live_windows_attention() {
        let id = Identity { pid: 1, thread: 2 };
        let mut pending = HashMap::from([(9, id)]);
        assert!(!discard_dead(&mut pending, 9, Some(id)));
        assert_eq!(pending.get(&9), Some(&id));
        assert!(discard_dead(&mut pending, 9, Some(Identity { pid: 1, thread: 3 })));
        pending.insert(9, id);
        assert!(discard_dead(&mut pending, 9, None));
    }

    #[test]
    fn versioned_window_exes_resolve_to_their_pins() {
        assert!(exe_matches(r"C:\Chat\chat.exe", r"c:\chat\app-1.0\Chat.exe"));
        assert!(!exe_matches(r"C:\Chat\chat.exe", r"c:\chat-other\Chat.exe"));
    }
}
