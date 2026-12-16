//! Live top-level windows (EnumWindows) + taskbar pinned shortcuts + HICON -> PNG icons.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RPC_E_CHANGED_MODE, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, GetDC, GetObjectW, HBITMAP, HGDIOBJ, ReleaseDC, SelectObject,
};
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile,
    STGM_READ,
};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    ILFree, IShellLinkW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_PIDL, SHGetFileInfoW, SHParseDisplayName,
    SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW, ShellLink,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, DI_MASK, DI_NORMAL, DestroyIcon, DrawIconEx, EnumChildWindows, EnumWindows, GCLP_HICON, GW_OWNER,
    GWL_EXSTYLE, GetClassLongPtrW, GetForegroundWindow, GetIconInfo, GetWindow, GetWindowLongPtrW,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, HICON, ICON_BIG, ICONINFO, IsIconic,
    IsWindowVisible, SMTO_ABORTIFHUNG, SHOW_WINDOW_CMD, SW_RESTORE, SW_SHOWNORMAL, SendMessageTimeoutW,
    SetForegroundWindow, ShowWindow, SwitchToThisWindow, WM_GETICON, WS_EX_APPWINDOW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, PCWSTR};

use super::{from_wide, last_external_foreground, wide};
use crate::lru::LruCache;

/// Launch target / icon key prefix of packaged apps: `shell:AppsFolder\Claude_pzs8sxrjxfjjc!Claude`.
pub const APPS_FOLDER_PREFIX: &str = "shell:AppsFolder\\";

pub fn shell_display_name(item: &windows::Win32::UI::Shell::IShellItem, kind: windows::Win32::UI::Shell::SIGDN) -> Option<String> {
    unsafe {
        let p = item.GetDisplayName(kind).ok()?;
        let s = p.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const core::ffi::c_void));
        s.filter(|s| !s.trim().is_empty())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppEntry {
    /// Stable id: pinned shortcut path, or lowercase exe path for unpinned running apps.
    pub id: String,
    pub name: String,
    pub exe_path: Option<String>,
    pub icon_key: String,
    pub pinned_path: Option<String>,
    /// What Open / New window / Pin launch: the pin, the exe, or `shell:AppsFolder\<AUMID>` for a web app. None when
    /// nothing can start it again (a web app with no Start entry).
    pub launch_path: Option<String>,
    pub windows: Vec<AppWindow>,
    pub is_active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppWindow {
    pub hwnd: i64,
    pub title: String,
    pub is_minimized: bool,
    pub is_active: bool,
}

pub struct RawWindow {
    pub hwnd: HWND,
    pub title: String,
    pub exe: String,
    /// AUMID of a packaged (Store / MSIX) process: its exe carries no usable icon, the AppsFolder entry does.
    pub aumid: Option<String>,
    /// The window's own AUMID when it is a web app inside a browser process (`own_app_id`): its own dock entry.
    pub app_id: Option<String>,
}

/// One Lucent pin, in dock order. Persisted as JSON in `kv.pinned_apps`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pin {
    /// Launch target (shortcut, executable, folder or `shell:AppsFolder\<AUMID>`); also the dock id.
    pub target: String,
    pub name: String,
    pub icon_key: String,
    /// Executable matched against open windows. None for packaged AUMIDs: their windows stay unpinned entries.
    pub exe: Option<String>,
}

/// None until loaded from SQLite or seeded once from the Windows taskbar pins.
static PINS: Lazy<Mutex<Option<Vec<Pin>>>> = Lazy::new(|| Mutex::new(None));
/// Unpinned app keys in the order they first appeared, so focus (EnumWindows z-order) never reorders the dock.
static LAUNCH_ORDER: Lazy<Mutex<Vec<String>>> = Lazy::new(|| Mutex::new(Vec::new()));

pub fn set_pins(pins: Vec<Pin>) {
    *PINS.lock() = Some(pins);
}

/// `pins` plus `target` at the end (dock order = list order); unchanged if that target or its executable is already
/// pinned. `exe`: `target_exe(target)`, looked up by the caller (it may resolve a shortcut).
pub fn with_pin(mut pins: Vec<Pin>, target: String, name: String, icon_key: String, exe: Option<String>) -> Vec<Pin> {
    let same = |p: &Pin| p.target.eq_ignore_ascii_case(&target) || matches!((&p.exe, &exe), (Some(a), Some(b)) if a.eq_ignore_ascii_case(b));
    if !pins.iter().any(same) {
        pins.push(Pin { target, name, icon_key, exe });
    }
    pins
}

/// `pins` without `target`.
pub fn without_pin(mut pins: Vec<Pin>, target: &str) -> Vec<Pin> {
    pins.retain(|p| p.target != target);
    pins
}

/// Desktop shortcuts (including Steam .url files), programs and folders can be pinned from Explorer.
/// A folder keeps its full name even when it contains a dot.
pub fn drop_name(path: &Path) -> Option<&str> {
    if !path.is_absolute() {
        return None;
    }
    let meta = path.metadata().ok()?;
    if meta.is_dir() {
        return path.file_name()?.to_str();
    }
    let ext = path.extension()?;
    if meta.is_file() && ["lnk", "exe", "url"].iter().any(|e| ext.eq_ignore_ascii_case(e)) {
        return path.file_stem()?.to_str();
    }
    None
}

/// Resolve only for window matching. Launch the original shortcut, preserving its arguments and icon.
pub fn dropped_pin(target: String) -> Option<Pin> {
    let name = drop_name(Path::new(&target))?.to_owned();
    let exe = target_exe(&target);
    Some(Pin { icon_key: target.clone(), target, name, exe })
}

/// Persist the pin list (`kv.pinned_apps`) and make it the live one.
pub fn save_pins(db: &crate::storage::db::Db, pins: Vec<Pin>) -> Result<(), String> {
    let json = serde_json::to_string(&pins).map_err(|e| e.to_string())?;
    db.kv_set("pinned_apps", &json).map_err(|e| e.to_string())?;
    set_pins(pins);
    Ok(())
}

/// The saved pin list, if any (else `pins()` seeds from the Windows taskbar on first use).
pub fn load_pins(db: &crate::storage::db::Db) {
    if let Some(mut pins) = db.kv_get("pinned_apps").and_then(|j| serde_json::from_str::<Vec<Pin>>(&j).ok()) {
        for pin in &mut pins {
            let stable = stable_target(&pin.target);
            if stable != pin.target {
                if pin.icon_key == pin.target {
                    pin.icon_key = stable.clone();
                }
                pin.target = stable;
            }
        }
        set_pins(pins);
    }
}

/// What to pin for an app that keeps each version in a folder of its own (Discord, Slack: `Discord\app-1.0.9\Discord.exe`):
/// the launcher above it, which starts the newest one. A pin on the versioned file went away with that version.
/// A file inside a Store package cannot be started by its path (and moves with every update): its Start entry.
pub fn stable_target(target: &str) -> String {
    if let Some(aumid) = package_family(target).and_then(store_aumid) {
        return format!("{APPS_FOLDER_PREFIX}{aumid}");
    }
    let launcher = target.rsplit_once('\\').and_then(|(dir, file)| Some(format!(r"{}\{file}", version_root(dir)?)));
    launcher.filter(|l| Path::new(l).is_file()).unwrap_or_else(|| target.to_string())
}

/// `C:\Program Files\WindowsApps\Name_1.0.0.0_x64__hash\App.exe` -> `Name_hash`.
fn package_family(path: &str) -> Option<String> {
    const FOLDER: &str = r"\program files\windowsapps\";
    let at = path.to_ascii_lowercase().find(FOLDER)? + FOLDER.len();
    let full = path.get(at..)?.split('\\').next()?;
    let (name, hash) = (full.split('_').next()?, full.rsplit('_').next()?);
    (name != full).then(|| format!("{name}_{hash}"))
}

/// The app of an installed package, when it has only one.
fn store_aumid(family: String) -> Option<String> {
    use windows::Management::Deployment::PackageManager;
    use windows::core::HSTRING;
    with_com(move || {
        let found = PackageManager::new().ok()?.FindPackagesByUserSecurityIdPackageFamilyName(&HSTRING::new(), &HSTRING::from(family)).ok()?;
        let apps = found.into_iter().next()?.GetAppListEntries().ok()?;
        (apps.Size().ok()? == 1).then(|| apps.GetAt(0).ok()?.AppUserModelId().ok()).flatten().map(|id| id.to_string())
    })
    .flatten()
}

/// `…\Discord\app-1.0.9` -> `…\Discord`.
fn version_root(dir: &str) -> Option<&str> {
    let (root, last) = dir.rsplit_once('\\')?;
    let version = last.get(..4).filter(|p| p.eq_ignore_ascii_case("app-")).map(|_| &last[4..])?;
    version.starts_with(|c: char| c.is_ascii_digit()).then_some(root)
}

pub fn pins() -> Vec<Pin> {
    if let Some(p) = PINS.lock().as_ref() {
        return p.clone();
    }
    let seed: Vec<Pin> = pinned_shortcuts()
        .into_iter()
        .map(|s| Pin { target: s.path.clone(), name: s.name, icon_key: s.path, exe: s.target })
        .collect();
    PINS.lock().get_or_insert(seed).clone()
}

/// Windows' own property sheet of a file. The shell shows it from a thread of its own.
pub fn show_properties(target: &str) -> Result<(), String> {
    use windows::Win32::UI::Shell::{SHObjectProperties, SHOP_FILEPATH};
    let target = target.to_string();
    let shown = with_com(move || unsafe {
        let file = wide(&target);
        SHObjectProperties(None, SHOP_FILEPATH, PCWSTR(file.as_ptr()), PCWSTR::null()).as_bool()
    });
    if shown == Some(true) { Ok(()) } else { Err("no property sheet for this app".into()) }
}

/// A file pin whose file is gone for good. Only a fixed drive can tell: a link (`steam://…`) is not a file, an unplugged
/// or network drive comes back (and asking an offline share blocks for seconds).
pub fn file_gone(target: &str) -> bool {
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    const DRIVE_FIXED: u32 = 3;
    let b = target.as_bytes();
    if b.len() < 4 || !b[0].is_ascii_alphabetic() || b[1] != b':' || b[2] != b'\\' {
        return false;
    }
    let root = wide(&target[..3]);
    let fixed = unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) } == DRIVE_FIXED;
    fixed && !Path::new(target).exists()
}

/// Is a pin's target still there? Uninstalling an app takes its shortcut with it, and Windows drops such a pin too;
/// a packaged app is asked through its AUMID, which ends up in no folder once the package is gone.
pub fn target_alive(target: &str) -> bool {
    let Some(aumid) = target.strip_prefix(APPS_FOLDER_PREFIX) else {
        return !file_gone(target);
    };
    // Asked once per half minute: the bar lists its pins a few times a second.
    static SEEN: Lazy<Mutex<std::collections::HashMap<String, (bool, Instant)>>> = Lazy::new(Default::default);
    let now = Instant::now();
    if let Some((alive, at)) = SEEN.lock().get(aumid).copied() {
        if now.duration_since(at) < Duration::from_secs(30) {
            return alive;
        }
    }
    let name = format!("{APPS_FOLDER_PREFIX}{aumid}");
    let alive = with_com(move || unsafe {
        let wname = wide(&name);
        let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
        let found = SHParseDisplayName(PCWSTR(wname.as_ptr()), None, &mut pidl, 0, None).is_ok();
        if !pidl.is_null() {
            ILFree(Some(pidl as *const ITEMIDLIST));
        }
        found
    })
    .unwrap_or(false);
    SEEN.lock().insert(aumid.to_string(), (alive, now));
    alive
}

/// Executable behind a launch target, for matching its windows.
pub fn target_exe(target: &str) -> Option<String> {
    let target = target.to_string();
    with_com(move || {
        if let Some(aumid) = target.strip_prefix(APPS_FOLDER_PREFIX) {
            known_folder_exe(aumid)
        } else if is_shortcut(&target) {
            resolve_shortcut(Path::new(&target))
        } else if target.to_ascii_lowercase().ends_with(".exe") {
            Some(target)
        } else {
            None
        }
    })
    .flatten()
}

struct PinnedShortcut {
    path: String,
    name: String,
    target: Option<String>,
}

/// Successful icon extractions only; failures are retried on the next request. Bounded: a long
/// session sees many short-lived windows, and each PNG data URL is several KB.
pub const ICON_CACHE_CAPACITY: usize = 64;
static ICON_CACHE: Lazy<Mutex<LruCache<String>>> = Lazy::new(|| Mutex::new(LruCache::new(ICON_CACHE_CAPACITY)));
static PINNED_CACHE: Lazy<Mutex<Option<(Instant, Vec<(String, String, Option<String>)>)>>> =
    Lazy::new(|| Mutex::new(None));

type StaJob = Box<dyn FnOnce() + Send>;

/// Dedicated single-threaded-apartment worker. Shell APIs (SHGetFileInfoW, IShellLinkW) require
/// an STA; Tauri's blocking pool threads may already be MTA, where those calls fail.
static STA: Lazy<Mutex<Option<std::sync::mpsc::Sender<StaJob>>>> = Lazy::new(|| {
    let (tx, rx) = std::sync::mpsc::channel::<StaJob>();
    let spawned = std::thread::Builder::new()
        .name("lucent-shell-sta".into())
        .spawn(move || {
            let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            if hr.is_err() && hr != RPC_E_CHANGED_MODE {
                eprintln!("[lucent] shell STA init failed: {hr:?}");
            }
            for job in rx {
                job();
            }
            unsafe { CoUninitialize() };
        });
    if let Err(err) = spawned {
        super::exit_log(&format!("[lucent] spawn shell STA thread failed: {err}"));
        Mutex::new(None)
    } else {
        Mutex::new(Some(tx))
    }
});

/// Run `f` on the shell STA thread and wait for its result.
pub fn with_com<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    let job: StaJob = Box::new(move || {
        let _ = tx.send(f());
    });
    let sender = STA.lock().clone()?;
    sender.send(job).ok()?;
    rx.recv_timeout(Duration::from_secs(10)).ok()
}

pub fn process_image_path(pid: u32) -> Option<String> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(handle);
        ok.ok()?;
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    }
}

pub fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

pub fn window_title(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let copied = GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..copied.max(0) as usize])
    }
}

/// DWM_CLOAKED_* bits of a window (0 = drawn).
fn cloak(hwnd: HWND) -> u32 {
    let mut cloaked: u32 = 0;
    unsafe {
        let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut _, std::mem::size_of::<u32>() as u32);
    }
    cloaked
}

/// DWM_CLOAKED_APP: the app cloaked the window itself.
const CLOAKED_APP: u32 = 0x1;

/// Hidden like Windows' taskbar hides it: cloaked by the shell (another virtual desktop) or through its owner. A window
/// its own app cloaked stays listed, as on the taskbar: a browser window restored in the background, never opened yet.
fn hidden_by_cloak(cloak: u32) -> bool {
    cloak & !CLOAKED_APP != 0
}

/// Taskbar-eligible: visible, unowned (or WS_EX_APPWINDOW), not a tool window, not cloaked, titled.
fn is_taskbar_window(hwnd: HWND) -> bool {
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || hidden_by_cloak(cloak(hwnd)) {
            return false;
        }
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        if ex_style & WS_EX_TOOLWINDOW.0 != 0 {
            return false;
        }
        let owner = GetWindow(hwnd, GW_OWNER).unwrap_or_default();
        if !owner.is_invalid() && ex_style & WS_EX_APPWINDOW.0 == 0 {
            return false;
        }
        if ex_style & WS_EX_NOACTIVATE.0 != 0 && ex_style & WS_EX_APPWINDOW.0 == 0 {
            return false;
        }
        GetWindowTextLengthW(hwnd) > 0
    }
}

unsafe extern "system" fn enum_child_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let state = unsafe { &mut *(lparam.0 as *mut (u32, Option<u32>)) };
    let pid = window_pid(hwnd);
    if pid != state.0 {
        state.1 = Some(pid);
        return BOOL(0);
    }
    BOOL(1)
}

/// UWP apps are hosted by ApplicationFrameHost.exe; the real process owns a child CoreWindow.
fn resolve_uwp_pid(hwnd: HWND, host_pid: u32) -> Option<u32> {
    let mut state: (u32, Option<u32>) = (host_pid, None);
    unsafe {
        let _ = EnumChildWindows(Some(hwnd), Some(enum_child_proc), LPARAM(&mut state as *mut _ as isize));
    }
    state.1
}

/// Application User Model ID of a packaged process (None for classic desktop apps). Windows 8+.
fn process_aumid(pid: u32) -> Option<String> {
    use windows::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
    use windows::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut len = 0u32;
        let first = GetApplicationUserModelId(handle, &mut len, None);
        let out = if first == ERROR_INSUFFICIENT_BUFFER && len > 0 {
            let mut buf = vec![0u16; len as usize];
            if GetApplicationUserModelId(handle, &mut len, Some(windows::core::PWSTR(buf.as_mut_ptr()))).is_ok() {
                Some(from_wide(&buf))
            } else {
                None
            }
        } else {
            None
        };
        let _ = CloseHandle(handle);
        out.filter(|s| !s.is_empty())
    }
}

/// PKEY_AppUserModel_ID, the AUMID a window may set for itself (Windows' taskbar groups by it first).
const PKEY_APP_USER_MODEL_ID: windows::Win32::Foundation::PROPERTYKEY =
    windows::Win32::Foundation::PROPERTYKEY { fmtid: windows::core::GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3), pid: 5 };

/// The AUMID a window set for itself, e.g. `Chrome._crx_<id>` for a Chromium web app. Needs COM on this thread.
pub fn window_aumid(hwnd: HWND) -> Option<String> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
    use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
    unsafe {
        let store: IPropertyStore = SHGetPropertyStoreForWindow(hwnd).ok()?;
        let value = store.GetValue(&PKEY_APP_USER_MODEL_ID).ok()?;
        let text = PropVariantToStringAlloc(&value).ok()?;
        let id = text.to_string().unwrap_or_default();
        CoTaskMemFree(Some(text.0 as *const core::ffi::c_void));
        Some(id).filter(|s| !s.is_empty())
    }
}

/// A window's own app identity when it is not its process's: a web app (PWA) drawn by a browser process, as
/// `<Browser>._crx_<id>` (installed from the browser) or the `Package!App` of one installed from the Store. Windows'
/// taskbar shows those as apps of their own; a browser's ordinary windows (`Chrome`, `MSEdge…`) carry neither marker.
pub fn own_app_id(window: Option<String>, process: Option<&str>) -> Option<String> {
    let id = window?;
    let app = id.contains("_crx_") || id.contains('!');
    (app && !process.is_some_and(|p| p.eq_ignore_ascii_case(&id))).then_some(id)
}

unsafe extern "system" fn enum_windows_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let out = unsafe { &mut *(lparam.0 as *mut Vec<RawWindow>) };
    if !is_taskbar_window(hwnd) {
        return BOOL(1);
    }
    let pid = window_pid(hwnd);
    if pid == unsafe { GetCurrentProcessId() } {
        return BOOL(1);
    }
    let mut pid = pid;
    let mut exe = process_image_path(pid).unwrap_or_default();
    if exe.to_ascii_lowercase().ends_with("applicationframehost.exe") {
        // A cloaked UWP frame is a suspended or closed app (Settings, Calculator): the taskbar does not list it.
        if cloak(hwnd) != 0 {
            return BOOL(1);
        }
        if let Some(real_pid) = resolve_uwp_pid(hwnd, pid) {
            if let Some(real) = process_image_path(real_pid) {
                exe = real;
                pid = real_pid;
            }
        }
    }
    let aumid = process_aumid(pid);
    let app_id = own_app_id(window_aumid(hwnd), aumid.as_deref());
    out.push(RawWindow { hwnd, title: window_title(hwnd), exe, aumid, app_id });
    BOOL(1)
}

pub fn enumerate_windows() -> Vec<RawWindow> {
    use windows::Win32::System::Com::COINIT_MULTITHREADED;
    let mut out: Vec<RawWindow> = Vec::new();
    unsafe {
        // `window_aumid` needs COM; a thread that already has an apartment keeps it (RPC_E_CHANGED_MODE).
        let com = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = EnumWindows(Some(enum_windows_proc), LPARAM(&mut out as *mut _ as isize));
        if com.is_ok() {
            CoUninitialize();
        }
    }
    out
}

static START_NAMES: Lazy<Mutex<LruCache<String>>> = Lazy::new(|| Mutex::new(LruCache::new(32)));

/// Start's name for an AUMID (`Chrome._crx_<id>` -> "TikTok"), None when Start has no such app. Cached, misses too.
fn start_name(aumid: &str) -> Option<String> {
    if let Some(hit) = START_NAMES.lock().get(aumid) {
        return Some(hit).filter(|n| !n.is_empty());
    }
    let path = format!("{}{aumid}", APPS_FOLDER_PREFIX);
    // None: the shell thread did not answer in time, so nothing is cached.
    let name = with_com(move || {
        use windows::Win32::UI::Shell::{IShellItem, SHCreateItemFromParsingName, SIGDN_NORMALDISPLAY};
        let wpath = wide(&path);
        let item: IShellItem = unsafe { SHCreateItemFromParsingName(PCWSTR(wpath.as_ptr()), None) }.ok()?;
        shell_display_name(&item, SIGDN_NORMALDISPLAY)
    })?;
    START_NAMES.lock().insert(aumid.to_string(), name.clone().unwrap_or_default());
    name
}

/// A web app id (`own_app_id`) that Start lists: launchable as `shell:AppsFolder\<id>` although the launcher index
/// lists its Start shortcut under the same name instead.
pub fn web_app_in_start(aumid: &str) -> bool {
    aumid.contains("_crx_") && start_name(aumid).is_some()
}

fn pinned_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|a| {
        PathBuf::from(a).join("Microsoft\\Internet Explorer\\Quick Launch\\User Pinned\\TaskBar")
    })
}

pub fn resolve_shortcut(path: &Path) -> Option<String> {
    shortcut_target_and_args(path).map(|(target, _)| target)
}

/// Target and arguments of a `.lnk` (a browser shortcut may carry `--profile-directory="Profile 1"`).
fn shortcut_target_and_args(path: &Path) -> Option<(String, String)> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let persist: IPersistFile = windows::core::Interface::cast(&link).ok()?;
        let wpath = wide(&path.to_string_lossy());
        persist.Load(PCWSTR(wpath.as_ptr()), STGM_READ).ok()?;
        let mut buf = vec![0u16; 1024];
        link.GetPath(&mut buf, std::ptr::null_mut(), 0).ok()?;
        let target = from_wide(&buf);
        let mut args = vec![0u16; 2048];
        let _ = link.GetArguments(&mut args);
        if target.is_empty() { None } else { Some((target, from_wide(&args))) }
    }
}

fn pinned_shortcuts() -> Vec<PinnedShortcut> {
    {
        let cache = PINNED_CACHE.lock();
        if let Some((at, items)) = cache.as_ref() {
            if at.elapsed() < Duration::from_secs(30) {
                return items
                    .iter()
                    .map(|(p, n, t)| PinnedShortcut { path: p.clone(), name: n.clone(), target: t.clone() })
                    .collect();
            }
        }
    }
    let mut items: Vec<(String, String, Option<String>)> = Vec::new();
    if let Some(dir) = pinned_dir() {
        if let Ok(entries) = std::fs::read_dir(dir) {
            let mut paths: Vec<PathBuf> = entries
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.extension().map(|x| x.eq_ignore_ascii_case("lnk")).unwrap_or(false))
                .collect();
            paths.sort();
            let resolved = with_com(move || {
                paths
                    .into_iter()
                    .map(|path| {
                        let name = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                        let target = resolve_shortcut(&path);
                        (path.to_string_lossy().to_string(), name, target)
                    })
                    .collect::<Vec<_>>()
            });
            items = resolved.unwrap_or_default();
        }
    }
    *PINNED_CACHE.lock() = Some((Instant::now(), items.clone()));
    items.into_iter().map(|(path, name, target)| PinnedShortcut { path, name, target }).collect()
}

/// Last parts of a dotted exe name that say nothing about the app (`WhatsApp.Root`, `Foo.Desktop`).
const GENERIC_PARTS: &[&str] = &["root", "main", "app", "desktop", "client", "shell", "host", "windows"];

/// A file stem without a generic last part: `WhatsApp.Root` -> `WhatsApp`, `Foo.Desktop` -> `Foo`.
pub fn tidy_stem(stem: &str) -> &str {
    match stem.rsplit_once('.') {
        Some((head, last)) if !head.is_empty() && GENERIC_PARTS.iter().any(|g| last.eq_ignore_ascii_case(g)) => head,
        _ => stem,
    }
}

/// `tidy_stem` for a name that looks like a file stem (one word): "WhatsApp.Root" -> "WhatsApp",
/// "Google Chrome" stays as it is.
pub fn tidy_name(name: &str) -> &str {
    if name.contains(char::is_whitespace) { name } else { tidy_stem(name) }
}

pub fn display_name(exe: &str, fallback_title: &str) -> String {
    Path::new(exe)
        .file_stem()
        .map(|s| {
            let mut name = tidy_stem(&s.to_string_lossy()).to_string();
            if let Some(first) = name.get_mut(0..1) {
                first.make_ascii_uppercase();
            }
            name
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| fallback_title.to_string())
}

static FRIENDLY_CACHE: Lazy<Mutex<LruCache<String>>> = Lazy::new(|| Mutex::new(LruCache::new(ICON_CACHE_CAPACITY)));

/// The executable's own product name (version-info `FileDescription`, e.g. "Google Chrome"), falling
/// back to the capitalized file stem. A description that is just a dotted file name (WhatsApp's is
/// "WhatsApp.Root") loses its generic last part too. Cached in a bounded LRU.
pub fn friendly_name(exe: &str) -> String {
    if let Some(hit) = FRIENDLY_CACHE.lock().get(exe) {
        return hit;
    }
    let name = version_description(exe).map(|d| tidy_name(&d).to_string()).unwrap_or_else(|| display_name(exe, ""));
    FRIENDLY_CACHE.lock().insert(exe.to_string(), name.clone());
    name
}

fn version_description(exe: &str) -> Option<String> {
    use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
    if exe.is_empty() {
        return None;
    }
    let wexe = wide(exe);
    unsafe {
        let size = GetFileVersionInfoSizeW(PCWSTR(wexe.as_ptr()), None);
        if size == 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        GetFileVersionInfoW(PCWSTR(wexe.as_ptr()), None, size, data.as_mut_ptr() as *mut _).ok()?;
        // First language/codepage pair, then that block's FileDescription.
        let mut ptr: *mut core::ffi::c_void = std::ptr::null_mut();
        let mut len = 0u32;
        let translation = wide(r"\VarFileInfo\Translation");
        let mut pairs: Vec<(u16, u16)> = Vec::new();
        if VerQueryValueW(data.as_ptr() as *const _, PCWSTR(translation.as_ptr()), &mut ptr, &mut len).as_bool() && len >= 4 {
            let words = std::slice::from_raw_parts(ptr as *const u16, (len / 2) as usize);
            pairs.extend(words.chunks_exact(2).map(|w| (w[0], w[1])));
        }
        pairs.extend([(0x0409, 0x04B0), (0x0409, 0x04E4), (0x040C, 0x04B0)]);
        for (lang, cp) in pairs {
            let key = wide(&format!(r"\StringFileInfo\{lang:04x}{cp:04x}\FileDescription"));
            if VerQueryValueW(data.as_ptr() as *const _, PCWSTR(key.as_ptr()), &mut ptr, &mut len).as_bool() && len > 1 {
                let text = from_wide(std::slice::from_raw_parts(ptr as *const u16, len as usize)).trim().to_string();
                if !text.is_empty() {
                    return Some(text);
                }
            }
        }
    }
    None
}

/// Pinned shortcuts first (with any matching running windows), then unpinned running apps grouped by exe.
/// Sorts `groups` by first appearance: closed apps leave `order`, new ones join at the end.
fn stable_order<T>(order: &mut Vec<String>, groups: &mut [(String, T)]) {
    order.retain(|k| groups.iter().any(|(g, _)| g == k));
    for (k, _) in groups.iter() {
        if !order.contains(k) {
            order.push(k.clone());
        }
    }
    groups.sort_by_key(|(k, _)| order.iter().position(|o| o == k));
}

#[cfg(test)]
mod alive_tests {
    use super::*;

    #[test]
    fn a_pin_to_a_missing_app_is_not_alive() {
        assert!(!target_alive("C:\\definitely-not-installed\\app.lnk"));
        assert!(target_alive("C:\\Windows\\notepad.exe"));
        // Not files, or not answerable: never taken away.
        assert!(target_alive("steam://rungameid/570"));
        assert!(target_alive("\\\\nas\\apps\\tool.exe"));
        // A package that is not on the machine answers with nothing to bind.
        assert!(!target_alive("shell:AppsFolder\\NoSuchPackage_0000000000000!App"));
    }
}

#[cfg(test)]
mod order_tests {
    use super::stable_order;

    fn keys(g: &[(String, ())]) -> Vec<&str> {
        g.iter().map(|(k, _)| k.as_str()).collect()
    }

    #[test]
    fn focus_never_reorders_and_new_apps_append() {
        let mut order = Vec::new();
        let mut g: Vec<(String, ())> = vec![("a".into(), ()), ("b".into(), ())];
        stable_order(&mut order, &mut g);
        assert_eq!(keys(&g), ["a", "b"]);
        // b focused -> first in z-order; c launched.
        let mut g: Vec<(String, ())> = vec![("c".into(), ()), ("b".into(), ()), ("a".into(), ())];
        stable_order(&mut order, &mut g);
        assert_eq!(keys(&g), ["a", "b", "c"]);
        // a closed and reopened -> goes to the end.
        let mut g: Vec<(String, ())> = vec![("b".into(), ()), ("c".into(), ())];
        stable_order(&mut order, &mut g);
        let mut g: Vec<(String, ())> = vec![("a".into(), ()), ("c".into(), ()), ("b".into(), ())];
        stable_order(&mut order, &mut g);
        assert_eq!(keys(&g), ["b", "c", "a"]);
    }
}

pub fn list_apps() -> Vec<AppEntry> {
    let raw = enumerate_windows();
    let tracked = last_external_foreground();
    let foreground = unsafe { GetForegroundWindow() };
    let fg_raw = if window_pid(foreground) == unsafe { GetCurrentProcessId() } { tracked } else { foreground.0 as isize };

    let to_window = |w: &RawWindow| AppWindow {
        hwnd: w.hwnd.0 as i64,
        title: w.title.clone(),
        is_minimized: unsafe { IsIconic(w.hwnd).as_bool() },
        is_active: w.hwnd.0 as isize == fg_raw,
    };

    let mut used = vec![false; raw.len()];
    let mut out = Vec::new();

    for pin in pins() {
        // The pin of an app that is no longer installed goes, as it does from the Windows taskbar.
        if !target_alive(&pin.target) {
            continue;
        }
        let pin_aumid = pin.target.strip_prefix(APPS_FOLDER_PREFIX);
        let mut windows = Vec::new();
        for (i, w) in raw.iter().enumerate() {
            if !used[i] && pin_claims(pin_exe(&pin).as_deref(), pin_aumid, w) {
                used[i] = true;
                windows.push(to_window(w));
            }
        }
        let is_active = windows.iter().any(|w| w.is_active);
        out.push(AppEntry {
            id: pin.target.clone(),
            name: pin.name,
            exe_path: pin.exe,
            icon_key: pin.icon_key,
            launch_path: Some(pin.target.clone()),
            pinned_path: Some(pin.target),
            windows,
            is_active,
        });
    }

    let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
    for (i, w) in raw.iter().enumerate() {
        if used[i] {
            continue;
        }
        let key = match (&w.app_id, w.exe.is_empty()) {
            (Some(id), _) => format!("{}{id}", APPS_FOLDER_PREFIX).to_ascii_lowercase(),
            (None, true) => format!("hwnd:{}", w.hwnd.0 as i64),
            (None, false) => w.exe.to_ascii_lowercase(),
        };
        match groups.iter_mut().find(|(k, _)| *k == key) {
            Some((_, idx)) => idx.push(i),
            None => groups.push((key, vec![i])),
        }
    }
    stable_order(&mut LAUNCH_ORDER.lock(), &mut groups);
    for (key, indices) in groups {
        let first = &raw[indices[0]];
        let windows: Vec<AppWindow> = indices.iter().map(|&i| to_window(&raw[i])).collect();
        let is_active = windows.iter().any(|w| w.is_active);
        let exe_path = if first.exe.is_empty() { None } else { Some(first.exe.clone()) };
        let (name, icon_key, launch_path) = match &first.app_id {
            Some(id) => {
                let entry = format!("{}{id}", APPS_FOLDER_PREFIX);
                match start_name(id) {
                    Some(name) => (name, entry.clone(), Some(entry)),
                    // Not in Start: the window's own icon and title, and nothing to launch (its browser would open).
                    None => (first.title.clone(), format!("hwnd:{}", first.hwnd.0 as i64), None),
                }
            }
            None => (
                display_name(&first.exe, &first.title),
                match (&first.aumid, first.exe.is_empty()) {
                    (Some(aumid), _) => format!("{}{aumid}", APPS_FOLDER_PREFIX),
                    (None, true) => format!("hwnd:{}", first.hwnd.0 as i64),
                    (None, false) => first.exe.clone(),
                },
                match &first.aumid {
                    // A packaged exe does not start from its path: pinned that way, the click did nothing (#181).
                    Some(aumid) if is_packaged_exe(&first.exe) => Some(format!("{}{aumid}", APPS_FOLDER_PREFIX)),
                    _ => exe_path.clone(),
                },
            ),
        };
        out.push(AppEntry { id: key, name, exe_path, icon_key, pinned_path: None, launch_path, windows, is_active });
    }
    out
}

/// An exe that belongs to a package (Store apps, Windows' own Settings…). A program started by a packaged app also
/// carries that app's AUMID: only the folder tells them apart.
fn is_packaged_exe(exe: &str) -> bool {
    let exe = exe.to_ascii_lowercase();
    [r"\windowsapps\", r"\systemapps\", r"\immersivecontrolpanel\"].iter().any(|dir| exe.contains(dir))
}

/// A pin collects the windows of its executable, or of its AUMID for a `shell:AppsFolder` pin (Store apps, web apps).
/// A web app window belongs to its own pin only, never to its browser's.
fn pin_claims(pin_exe: Option<&str>, pin_aumid: Option<&str>, w: &RawWindow) -> bool {
    let aumid_is = |id: Option<&str>| matches!((pin_aumid, id), (Some(a), Some(b)) if a.eq_ignore_ascii_case(b));
    match w.app_id.as_deref() {
        Some(id) => aumid_is(Some(id)),
        None => pin_exe.is_some_and(|e| exe_matches(e, &w.exe)) || aumid_is(w.aumid.as_deref()),
    }
}

/// A pin's executable claims a window's: the same file, or the same file name somewhere under the pin's folder
/// (Squirrel apps such as Discord: the shortcut runs `Discord\Discord.exe`, the window is `Discord\app-1.0.x\Discord.exe`).
/// The pin may also be an older version of the window's, or the `Update.exe --processStart` their older shortcuts run:
/// taken for another app, the window got a second icon next to the pin (#182).
pub fn exe_matches(pin: &str, win: &str) -> bool {
    if pin.eq_ignore_ascii_case(win) {
        return true;
    }
    let (p, w) = (pin.to_ascii_lowercase().replace('/', "\\"), win.to_ascii_lowercase().replace('/', "\\"));
    let (Some((pd, pf)), Some((wd, wf))) = (p.rsplit_once('\\'), w.rsplit_once('\\')) else { return false };
    let root = version_root(pd).unwrap_or(pd);
    (pf == wf && w.starts_with(&format!("{root}\\"))) || (pf == "update.exe" && version_root(wd) == Some(root))
}

/// The executable a pin stands for. File Explorer's taskbar shortcut points at a shell folder, not an exe.
// shortcut: recognised by the shortcut's file name (Windows writes « File Explorer.lnk » here); resolve the
// shortcut's PIDL to the shell's folder view if another Windows language names it differently.
fn pin_exe(pin: &Pin) -> Option<String> {
    if pin.exe.is_some() {
        return pin.exe.clone();
    }
    let file = pin.target.rsplit(['\\', '/']).next().unwrap_or("").to_ascii_lowercase();
    (file == "file explorer.lnk" || file == "explorer.lnk")
        .then(|| format!(r"{}\explorer.exe", std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into())))
}

#[cfg(test)]
mod claim_tests {
    use super::{exe_matches, hidden_by_cloak, is_packaged_exe, package_family, stable_target};

    #[test]
    fn only_shell_or_inherited_cloaking_hides_a_window() {
        assert!(!hidden_by_cloak(0));
        assert!(!hidden_by_cloak(0x1), "a window its app cloaked is still on the taskbar");
        assert!(hidden_by_cloak(0x2), "another virtual desktop");
        assert!(hidden_by_cloak(0x4) && hidden_by_cloak(0x3));
    }

    #[test]
    fn squirrel_apps_match_their_versioned_exe_only() {
        let pin = r"C:\U\AppData\Local\Discord\Discord.exe";
        assert!(exe_matches(pin, r"C:\U\AppData\Local\Discord\app-1.0.9\Discord.exe"));
        assert!(exe_matches(pin, r"c:\u\appdata\local\discord\DISCORD.EXE"));
        assert!(!exe_matches(pin, r"C:\U\AppData\Local\Discord\app-1.0.9\Update.exe"));
        assert!(!exe_matches(pin, r"C:\Other\Discord.exe"));
        // Pinned from the version that ran then, or from the shortcut an older installer made.
        let current = r"C:\U\AppData\Local\Discord\app-1.0.10\Discord.exe";
        assert!(exe_matches(r"C:\U\AppData\Local\Discord\app-1.0.9\Discord.exe", current));
        assert!(exe_matches(r"C:\U\AppData\Local\Discord\Update.exe", current));
        assert!(!exe_matches(r"C:\U\AppData\Local\Slack\Update.exe", current));
        assert!(!exe_matches(r"C:\Tools\Update.exe", r"C:\Tools\Other\Discord.exe"));
    }

    #[test]
    fn a_pin_of_a_versioned_app_goes_to_its_launcher() {
        let dir = std::env::temp_dir().join(format!("lucent-stable-{}", std::process::id()));
        let old = dir.join("app-1.0.9");
        std::fs::create_dir_all(&old).unwrap();
        let target = old.join("Chat.exe").to_string_lossy().into_owned();
        assert_eq!(stable_target(&target), target, "no launcher: the file itself");
        std::fs::write(dir.join("Chat.exe"), b"").unwrap();
        assert_eq!(stable_target(&target), dir.join("Chat.exe").to_string_lossy());
        assert_eq!(stable_target(r"shell:AppsFolder\A!App"), r"shell:AppsFolder\A!App");
        let store = r"C:\Program Files\WindowsApps\Contoso.Chat_1.2.0.0_x64__8wekyb3d8bbwe\app\Chat.exe";
        assert_eq!(package_family(store).as_deref(), Some("Contoso.Chat_8wekyb3d8bbwe"));
        assert_eq!(package_family(&target), None);
        assert_eq!(stable_target(store), store, "not installed: left as it is");
        assert!(is_packaged_exe(store) && !is_packaged_exe(&target));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

// ---------------------------------------------------------------------------------------------
// Icons
// ---------------------------------------------------------------------------------------------

struct DibCanvas {
    dc: windows::Win32::Graphics::Gdi::HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    len: usize,
}

impl DibCanvas {
    unsafe fn new(width: i32, height: i32) -> Option<DibCanvas> {
        unsafe {
            let len = (width * height * 4) as usize;
            let screen = GetDC(None);
            let dc = CreateCompatibleDC(Some(screen));
            ReleaseDC(None, screen);
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let bitmap = match CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(b) => b,
                Err(_) => {
                    let _ = DeleteDC(dc);
                    return None;
                }
            };
            let old = SelectObject(dc, bitmap.into());
            std::ptr::write_bytes(bits as *mut u8, 0, len);
            Some(DibCanvas { dc, bitmap, old, bits: bits as *mut u8, len })
        }
    }

    fn pixels(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.bits, self.len) }
    }
}

impl Drop for DibCanvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

/// Raster size before Windows draws the icon into a requested box.
fn icon_dimensions(icon: HICON) -> Option<(i32, i32)> {
    unsafe {
        let mut info = ICONINFO::default();
        GetIconInfo(icon, &mut info).ok()?;
        let monochrome = info.hbmColor.is_invalid();
        let source = if monochrome { info.hbmMask } else { info.hbmColor };
        let mut bm = BITMAP::default();
        let got = GetObjectW(source.into(), std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _));
        if !monochrome {
            let _ = DeleteObject(info.hbmColor.into());
        }
        if !info.hbmMask.is_invalid() {
            let _ = DeleteObject(info.hbmMask.into());
        }
        // A monochrome bitmap holds the AND and XOR masks stacked vertically.
        let height = bm.bmHeight.checked_abs()? / if monochrome { 2 } else { 1 };
        (got > 0 && bm.bmWidth > 0 && height > 0).then_some((bm.bmWidth, height))
    }
}

fn hicon_to_png(icon: HICON) -> Option<Vec<u8>> {
    let size = icon_dimensions(icon).map_or(32, |(width, _)| width.clamp(32, 64));
    draw_icon_png(icon, size, size)
}

/// Keep the tray bitmap at its supplied dimensions, downsampling exceptionally large icons only.
pub fn native_icon_png(icon: HICON) -> Option<Vec<u8>> {
    let (width, height) = icon_dimensions(icon)?;
    let largest = width.max(height).max(256) as i64;
    let fit = |edge: i32| (i64::from(edge) * 256 / largest).max(1) as i32;
    draw_icon_png(icon, fit(width), fit(height))
}

/// Render an HICON into straight-alpha RGBA and encode as PNG.
fn draw_icon_png(icon: HICON, width: i32, height: i32) -> Option<Vec<u8>> {
    unsafe {
        let color = DibCanvas::new(width, height)?;
        DrawIconEx(color.dc, 0, 0, icon, width, height, 0, None, DI_NORMAL).ok()?;
        let px = color.pixels();
        let mut rgba = Vec::with_capacity(px.len());
        let has_alpha = px.chunks_exact(4).any(|p| p[3] != 0);

        let mask_pixels = if has_alpha {
            None
        } else {
            let mask = DibCanvas::new(width, height)?;
            DrawIconEx(mask.dc, 0, 0, icon, width, height, 0, None, DI_MASK).ok()?;
            Some(mask.pixels().to_vec())
        };

        for (i, p) in px.chunks_exact(4).enumerate() {
            let (b, g, r) = (p[0], p[1], p[2]);
            let a = match &mask_pixels {
                None => p[3],
                // Mask: black = opaque, white = transparent.
                Some(m) => if m[i * 4] == 0 { 255 } else { 0 },
            };
            if has_alpha && a > 0 && a < 255 {
                // DIB from DrawIconEx is premultiplied; un-premultiply for PNG.
                let un = |c: u8| ((c as u32 * 255 + a as u32 / 2) / a as u32).min(255) as u8;
                rgba.extend_from_slice(&[un(r), un(g), un(b), a]);
            } else {
                rgba.extend_from_slice(&[r, g, b, a]);
            }
        }

        let img = image::RgbaImage::from_raw(width as u32, height as u32, rgba)?;
        let mut png = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).ok()?;
        Some(png)
    }
}

fn file_icon(path: &str) -> Option<HICON> {
    let wpath = wide(path);
    let mut info = SHFILEINFOW::default();
    let ok = unsafe {
        SHGetFileInfoW(
            PCWSTR(wpath.as_ptr()),
            FILE_ATTRIBUTE_NORMAL,
            Some(&mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        )
    };
    if ok != 0 && !info.hIcon.is_invalid() { Some(info.hIcon) } else { None }
}

/// Icon of a shell namespace item that has no file path, e.g. `shell:AppsFolder\<AUMID>` for a
/// packaged (MSIX / Store) app. Must run on the STA thread.
fn shell_item_icon(parsing_name: &str) -> Option<HICON> {
    let wname = wide(parsing_name);
    unsafe {
        let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
        SHParseDisplayName(PCWSTR(wname.as_ptr()), None, &mut pidl, 0, None).ok()?;
        if pidl.is_null() {
            return None;
        }
        let icon = pidl_icon(pidl);
        ILFree(Some(pidl as *const ITEMIDLIST));
        icon
    }
}

unsafe fn pidl_icon(pidl: *const ITEMIDLIST) -> Option<HICON> {
    let mut info = SHFILEINFOW::default();
    let ok = unsafe {
        SHGetFileInfoW(
            PCWSTR(pidl as *const u16),
            FILE_ATTRIBUTE_NORMAL,
            Some(&mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_PIDL | SHGFI_ICON | SHGFI_LARGEICON,
        )
    };
    if ok != 0 && !info.hIcon.is_invalid() { Some(info.hIcon) } else { None }
}

/// The app's own icon for a `.lnk`, without Windows' shortcut-arrow overlay: the shortcut's custom
/// icon location if it has one, else the icon of the item it points to (an exe, File Explorer, a
/// packaged app's AppsFolder entry). Asking the shell for the `.lnk` itself is what adds the arrow.
/// Must run on the STA thread.
fn shortcut_target_icon(path: &str) -> Option<HICON> {
    use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
    use windows::Win32::UI::Shell::SHDefExtractIconW;
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let persist: IPersistFile = windows::core::Interface::cast(&link).ok()?;
        let wpath = wide(path);
        persist.Load(PCWSTR(wpath.as_ptr()), STGM_READ).ok()?;

        let mut raw = vec![0u16; 1024];
        let mut index = 0i32;
        if link.GetIconLocation(&mut raw, &mut index).is_ok() && raw[0] != 0 {
            let mut expanded = vec![0u16; 1024];
            let n = ExpandEnvironmentStringsW(PCWSTR(raw.as_ptr()), Some(&mut expanded));
            let file = if n > 0 && (n as usize) <= expanded.len() { expanded } else { raw };
            let mut icon = HICON::default();
            if SHDefExtractIconW(PCWSTR(file.as_ptr()), index, 0, Some(&mut icon), None, 64).is_ok() && !icon.is_invalid() {
                return Some(icon);
            }
        }

        let pidl = link.GetIDList().ok()?;
        if pidl.is_null() {
            return None;
        }
        let icon = pidl_icon(pidl);
        ILFree(Some(pidl as *const ITEMIDLIST));
        icon
    }
}

fn is_shortcut(path: &str) -> bool {
    Path::new(path).extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk"))
}

fn window_icon(hwnd: HWND) -> Option<HICON> {
    unsafe {
        let mut result: usize = 0;
        SendMessageTimeoutW(hwnd, WM_GETICON, WPARAM(ICON_BIG as usize), LPARAM(0), SMTO_ABORTIFHUNG, 60, Some(&mut result));
        if result == 0 {
            result = GetClassLongPtrW(hwnd, GCLP_HICON);
        }
        if result == 0 { None } else { Some(HICON(result as *mut core::ffi::c_void)) }
    }
}

/// 64x64 PNG of a shell item (`shell:AppsFolder\<AUMID>`, an `.exe`) via IShellItemImageFactory:
/// packaged apps' real tile artwork instead of SHGetFileInfo's 32 px icon. Must run on the STA thread.
fn shell_image_png(parsing_name: &str) -> Option<Vec<u8>> {
    use windows::Win32::Foundation::SIZE;
    use windows::Win32::Graphics::Gdi::GetDIBits;
    use windows::Win32::System::Com::IBindCtx;
    use windows::Win32::UI::Shell::{IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_ICONONLY};
    let wname = wide(parsing_name);
    unsafe {
        let factory: IShellItemImageFactory = SHCreateItemFromParsingName(PCWSTR(wname.as_ptr()), None::<&IBindCtx>).ok()?;
        let bmp = factory.GetImage(SIZE { cx: 64, cy: 64 }, SIIGBF_ICONONLY).ok()?;
        let mut bm = BITMAP::default();
        let got = GetObjectW(bmp.into(), std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _));
        let (w, h) = (bm.bmWidth, bm.bmHeight.abs());
        let mut px = vec![0u8; (w.max(0) * h * 4) as usize];
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let dc = GetDC(None);
        let lines = if got > 0 && w > 0 && h > 0 {
            GetDIBits(dc, bmp, 0, h as u32, Some(px.as_mut_ptr() as *mut _), &mut info, DIB_RGB_COLORS)
        } else {
            0
        };
        ReleaseDC(None, dc);
        let _ = DeleteObject(bmp.into());
        if lines == 0 {
            return None;
        }
        // Premultiplied BGRA -> straight RGBA.
        for p in px.chunks_exact_mut(4) {
            let a = p[3] as u32;
            let un = |c: u8| if a == 0 { 0 } else { ((c as u32 * 255 + a / 2) / a).min(255) as u8 };
            let (b, g, r) = (un(p[0]), un(p[1]), un(p[2]));
            p[0] = r;
            p[1] = g;
            p[2] = b;
        }
        let img = image::RgbaImage::from_raw(w as u32, h as u32, px)?;
        let mut png = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).ok()?;
        Some(png)
    }
}

/// `%APPDATA%\lucent\icon_cache\<fnv64(key + mtime)>.png`: launcher icons survive restarts. A file
/// key includes its modification time, so a reinstalled app's new icon is picked up.
fn disk_icon_path(key: &str) -> Option<PathBuf> {
    let mtime = std::fs::metadata(key)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in key.to_ascii_lowercase().bytes().chain(mtime.to_le_bytes()) {
        hash = (hash ^ byte as u64).wrapping_mul(0x0100_0000_01b3);
    }
    let dir = crate::storage::db::data_dir().join("icon_cache");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir.join(format!("{hash:016x}.png")))
}

/// Data URL for an icon key (file path, or `hwnd:<n>`), served from the bounded LRU cache.
pub fn icon_data_url(key: &str) -> Option<String> {
    if let Some(hit) = ICON_CACHE.lock().get(key) {
        return Some(hit);
    }
    let url = icon_png(key).map(|bytes| format!("data:image/png;base64,{}", STANDARD.encode(bytes)))?;
    ICON_CACHE.lock().insert(key.to_string(), url.clone());
    Some(url)
}

/// Tray fallbacks use the bitmap Windows supplied and a separate cache from the app launcher.
pub fn tray_icon_data_url(key: &str) -> Option<String> {
    let cache_key = format!("tray:{key}");
    if let Some(hit) = ICON_CACHE.lock().get(&cache_key) {
        return Some(hit);
    }
    let png = if let Some(raw) = key.strip_prefix("hwnd:") {
        let raw: isize = raw.parse().ok()?;
        window_icon(HWND(raw as *mut _)).and_then(native_icon_png)
    } else {
        let path = key.to_owned();
        with_com(move || {
            let icon = file_icon(&path)?;
            let png = native_icon_png(icon);
            let _ = unsafe { DestroyIcon(icon) };
            png
        }).flatten()
    }?;
    let url = format!("data:image/png;base64,{}", STANDARD.encode(png));
    ICON_CACHE.lock().insert(cache_key, url.clone());
    Some(url)
}

/// PNG bytes of an icon key (file path, or `hwnd:<n>`): the disk cache, else a fresh extraction (then cached on disk).
pub fn icon_png(key: &str) -> Option<Vec<u8>> {
    if let Some(raw) = key.strip_prefix("hwnd:") {
        raw.parse::<i64>().ok().and_then(|h| {
            // Window icons are owned by the window; never destroy them.
            window_icon(HWND(h as isize as *mut core::ffi::c_void)).and_then(hicon_to_png)
        })
    } else if let Some(bytes) = disk_icon_path(key).and_then(|p| std::fs::read(p).ok()) {
        Some(bytes)
    } else {
        let path = key.to_string();
        let png = with_com(move || {
            let packaged = path.starts_with(APPS_FOLDER_PREFIX);
            if packaged || path.to_ascii_lowercase().ends_with(".exe") {
                if let Some(png) = shell_image_png(&path) {
                    return Some(png);
                }
            }
            let icon = if packaged {
                shell_item_icon(&path)
            } else if is_shortcut(&path) {
                shortcut_target_icon(&path).or_else(|| file_icon(&path))
            } else {
                file_icon(&path)
            };
            icon.and_then(|icon| {
                let png = hicon_to_png(icon);
                unsafe {
                    let _ = DestroyIcon(icon);
                }
                png
            })
        })
        .flatten();
        if let (Some(bytes), Some(file)) = (&png, disk_icon_path(key)) {
            let _ = std::fs::write(file, bytes);
        }
        png
    }
}

// ---------------------------------------------------------------------------------------------
// Actions
// ---------------------------------------------------------------------------------------------

/// What a dock click does to one window (taskbar semantics).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activation {
    /// Minimized: restore + focus.
    Restore,
    /// The foreground window: minimize.
    Minimize,
    /// Behind others: focus.
    Focus,
}

fn activation_for_state(hwnd: HWND, foreground: HWND, minimized: bool) -> Activation {
    if minimized {
        Activation::Restore
    } else if hwnd == foreground {
        Activation::Minimize
    } else {
        Activation::Focus
    }
}

/// The click's effect on `hwnd`; Err once the window is gone. Shared by the Tauri dock (genie) and lucent-obsidian.
/// Read from the actual foreground: the last window outside Lucent stays highlighted in the dock while a Lucent window
/// (Settings, search) has the focus, and a click on it then means « go back to it », not « minimize ».
pub fn activation(hwnd: HWND) -> Result<Activation, String> {
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            return Err("window no longer exists".into());
        }
        Ok(activation_for_state(hwnd, GetForegroundWindow(), IsIconic(hwnd).as_bool()))
    }
}

/// `activation` carried out with Windows' own minimize / restore (no genie).
pub fn toggle_window(hwnd_raw: i64) -> Result<(), String> {
    let hwnd = HWND(hwnd_raw as isize as *mut core::ffi::c_void);
    match activation(hwnd)? {
        Activation::Restore => {
            unsafe {
                let _ = AllowSetForegroundWindow(ASFW_ANY);
            }
            restore_window(hwnd);
            focus(hwnd);
        }
        Activation::Minimize => minimize_window(hwnd),
        Activation::Focus => focus(hwnd),
    }
    Ok(())
}

/// Minimize any window. `ShowWindow` is access-denied on an elevated window (Task Manager), but its
/// own system command still goes through (WM_SYSCOMMAND passes the UIPI filter).
pub fn minimize_window(hwnd: HWND) {
    use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, SC_MINIMIZE, SW_MINIMIZE, WM_SYSCOMMAND};
    unsafe {
        let _ = ShowWindow(hwnd, SW_MINIMIZE);
        if !IsIconic(hwnd).as_bool() {
            let _ = PostMessageW(Some(hwnd), WM_SYSCOMMAND, WPARAM(SC_MINIMIZE as usize), LPARAM(0));
        }
    }
}

/// Restore any window. On an elevated window `ShowWindow` is access-denied; `SwitchToThisWindow`
/// (the Alt+Tab path) is allowed and restores it.
pub fn restore_window(hwnd: HWND) {
    unsafe {
        let _ = ShowWindow(hwnd, SW_RESTORE);
        if IsIconic(hwnd).as_bool() {
            SwitchToThisWindow(hwnd, true);
        }
    }
}

/// Only windows the dock lists as app windows can be focused / closed from the dock.
pub fn listed(hwnd: i64) -> bool {
    list_apps().iter().any(|a| a.windows.iter().any(|w| w.hwnd == hwnd))
}

/// Ask the window to close (the app may still prompt to save, or hide to the tray).
pub fn close_window(hwnd: i64) -> Result<(), String> {
    use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, SC_CLOSE, WM_SYSCOMMAND};
    if !listed(hwnd) {
        return Err("window is not an open app window".into());
    }
    // What the Windows taskbar's « Close window » sends. A bare WM_CLOSE made apps that hide to the tray quit
    // instead (#38: Cider, Discord, Spotify, Steam; WinForms, for one, reports it as a non-user close).
    let h = HWND(hwnd as isize as *mut core::ffi::c_void);
    unsafe { PostMessageW(Some(h), WM_SYSCOMMAND, WPARAM(SC_CLOSE as usize), LPARAM(0)) }.map_err(|e| e.to_string())
}

/// Brings `hwnd` in front of every other app. Windows often refuses SetForegroundWindow from the dock (the click's
/// foreground right is spent, or the genie restores on its own thread) and only flashes the button: then we share the
/// foreground thread's input state, and if Windows still says no, lift the window above every non-topmost one anyway.
pub fn focus(hwnd: HWND) {
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, GWL_EXSTYLE, GetForegroundWindow, GetWindowLongPtrW, GetWindowThreadProcessId, HWND_NOTOPMOST, IsHungAppWindow, HWND_TOPMOST, SWP_NOACTIVATE,
        SWP_NOMOVE, SWP_NOSIZE, SetWindowPos, WS_EX_TOPMOST,
    };
    unsafe {
        if SetForegroundWindow(hwnd).as_bool() && GetForegroundWindow() == hwnd {
            return;
        }
        let fg = GetForegroundWindow();
        let (me, them) = (GetCurrentThreadId(), GetWindowThreadProcessId(fg, None));
        // Never to a frozen app: sharing its input queue would freeze the dock with it.
        let attached = them != 0 && them != me && !IsHungAppWindow(fg).as_bool() && AttachThreadInput(me, them, true).as_bool();
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        if attached {
            let _ = AttachThreadInput(me, them, false);
        }
        if GetForegroundWindow() != hwnd {
            SwitchToThisWindow(hwnd, true);
        }
        // Never steals an app's own « always on top »: only a window that was not topmost goes through it.
        if GetForegroundWindow() != hwnd && GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 == 0 {
            let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
            let _ = SetWindowPos(hwnd, Some(HWND_NOTOPMOST), 0, 0, 0, 0, flags);
        }
    }
}

/// Launcher / pinned-app click. Order: an existing window of the same executable is restored and
/// focused (single-instance apps: Task Manager, Discord, Steam…); a packaged app is activated by
/// AUMID; anything else goes through `ShellExecuteExW`, which runs `.lnk` targets and shows the UAC
/// prompt for elevated binaries (`taskmgr.exe`) instead of failing with ERROR_ELEVATION_REQUIRED.
/// `target` must already be validated by the caller (`commands::launch_app`).
pub fn launch(target: &str) -> Result<(), String> {
    let target = target.to_string();
    on_launch_thread(move || launch_on_sta(&target, true))
}

/// Open the configured target with its own launch settings so its startup code can read the held keys.
pub fn launch_direct(target: &str) -> Result<(), String> {
    let target = target.to_string();
    on_launch_thread(move || launch_on_sta(&target, false))
}

/// The switch that makes a running browser open a new window instead of focusing its last one: `--new-window` for the
/// Chromium family, `-new-window` for the Firefox family. None for any other app.
pub fn new_window_flag(exe: &str) -> Option<&'static str> {
    let name = Path::new(exe).file_name()?.to_str()?.to_ascii_lowercase();
    match name.as_str() {
        "chrome.exe" | "msedge.exe" | "brave.exe" | "opera.exe" | "vivaldi.exe" | "arc.exe" | "chromium.exe" | "thorium.exe" | "yandex.exe" => Some("--new-window"),
        "firefox.exe" | "librewolf.exe" | "waterfox.exe" | "floorp.exe" | "zen.exe" => Some("-new-window"),
        _ => None,
    }
}

/// « Nouvelle fenêtre » on a running app: never surfaces the open window (`launch` does). A browser gets its new-window
/// switch, after the arguments of its pinned shortcut (the profile it opens); any other app is started again, and a
/// single-instance one shows its own window through its usual hand-off. `target` is validated by the caller.
pub fn launch_new_window(target: &str) -> Result<(), String> {
    let target = target.to_string();
    on_launch_thread(move || {
        unsafe {
            let _ = AllowSetForegroundWindow(ASFW_ANY);
        }
        if let Some(aumid) = target.strip_prefix(APPS_FOLDER_PREFIX) {
            if let Some(exe) = known_folder_exe(aumid) {
                return shell_open(&exe, new_window_flag(&exe));
            }
            return activate_packaged(aumid, "").map(drop).or_else(|_| shell_open("explorer.exe", Some(&target)));
        }
        if is_shortcut(&target) {
            if let Some((exe, args)) = shortcut_target_and_args(Path::new(&target)) {
                if let Some(flag) = new_window_flag(&exe) {
                    return shell_open(&exe, Some(&with_flag(&args, flag)));
                }
            }
            return shell_open(&target, None);
        }
        shell_open(&target, new_window_flag(&target))
    })
}

/// A shortcut's own arguments, then the new-window switch (once).
fn with_flag(args: &str, flag: &str) -> String {
    let args = args.trim();
    if args.split_whitespace().any(|a| a == flag) {
        args.to_string()
    } else if args.is_empty() {
        flag.to_string()
    } else {
        format!("{args} {flag}")
    }
}

/// « Exécuter en tant qu'administrateur »: the `runas` verb (Windows shows its UAC prompt). `.exe` / `.lnk` targets,
/// and Start entries of desktop apps (run through their executable); Store apps and web apps cannot be elevated.
/// `target` is validated by the caller.
pub fn launch_elevated(target: &str) -> Result<(), String> {
    let target = target.to_string();
    on_launch_thread(move || {
        unsafe {
            let _ = AllowSetForegroundWindow(ASFW_ANY);
        }
        let file = if target.starts_with(APPS_FOLDER_PREFIX) {
            // A packaged desktop app (Terminal, Notepad) has Windows' own « runas » verb; a UWP app answers with an error.
            desktop_exe(&target).unwrap_or(target)
        } else {
            target
        };
        shell_exec("runas", &file, None, SW_SHOWNORMAL)
    })
}

/// Runs an app's uninstaller (`uninstall::uninstall`), elevated for a machine-wide install. Brought to the
/// front like any launch: the dock never activates, so its prompts would otherwise open behind the user's app.
pub fn run_uninstaller(file: String, args: String, elevate: bool) -> Result<(), String> {
    on_launch_thread(move || {
        unsafe {
            let _ = AllowSetForegroundWindow(ASFW_ANY);
        }
        shell_exec(if elevate { "runas" } else { "open" }, &file, (!args.is_empty()).then_some(args.as_str()), SW_SHOWNORMAL)
    })
}

/// PKEY_Link_TargetParsingPath: the file a Start entry runs.
const PKEY_LINK_TARGET_PARSING_PATH: windows::Win32::Foundation::PROPERTYKEY =
    windows::Win32::Foundation::PROPERTYKEY { fmtid: windows::core::GUID::from_u128(0xb9b4b3fc_2b51_4a42_b5d8_324146afcf25), pid: 2 };

/// The desktop executable behind a launch target: a `.lnk`'s target, an `.exe`, or the program a Start entry
/// (`shell:AppsFolder\Chrome`) runs. None for Store apps (WindowsApps) and web apps. Needs COM on this thread.
fn desktop_exe(target: &str) -> Option<String> {
    let Some(aumid) = target.strip_prefix(APPS_FOLDER_PREFIX) else {
        return if is_shortcut(target) {
            resolve_shortcut(Path::new(target))
        } else {
            target.to_ascii_lowercase().ends_with(".exe").then(|| target.to_string())
        };
    };
    if aumid.contains("_crx_") || aumid.contains('!') {
        return None;
    }
    known_folder_exe(aumid).or_else(|| {
        use windows::Win32::System::Com::CoTaskMemFree;
        use windows::Win32::UI::Shell::{IShellItem2, SHCreateItemFromParsingName};
        let wpath = wide(target);
        let exe = unsafe {
            let item: IShellItem2 = SHCreateItemFromParsingName(PCWSTR(wpath.as_ptr()), None).ok()?;
            let text = item.GetString(&PKEY_LINK_TARGET_PARSING_PATH).ok()?;
            let s = text.to_string().ok();
            CoTaskMemFree(Some(text.0 as *const core::ffi::c_void));
            s?
        };
        let lower = exe.to_ascii_lowercase();
        (lower.ends_with(".exe") && !lower.contains(r"\windowsapps\") && Path::new(&exe).exists()).then_some(exe)
    })
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct BrowserProfile {
    /// Folder under the browser's « User Data » (`Default`, `Profile 1`…), passed as `--profile-directory`.
    pub dir: String,
    pub name: String,
}

/// « User Data » folder of a Chromium browser, which lists its profiles. None for any other app.
fn browser_user_data(exe: &str) -> Option<PathBuf> {
    let lower = exe.to_ascii_lowercase();
    let rel = match Path::new(&lower).file_name()?.to_str()? {
        "chrome.exe" if lower.contains("chrome sxs") => r"Google\Chrome SxS\User Data",
        "chrome.exe" if lower.contains("chrome beta") => r"Google\Chrome Beta\User Data",
        "chrome.exe" => r"Google\Chrome\User Data",
        "msedge.exe" => r"Microsoft\Edge\User Data",
        "brave.exe" => r"BraveSoftware\Brave-Browser\User Data",
        _ => return None,
    };
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join(rel))
}

/// Profiles from the browser's `Local State` (`profile.info_cache`), sorted by name.
fn parse_profiles(local_state: &str) -> Vec<BrowserProfile> {
    let Ok(json) = serde_json::from_str::<serde_json::Value>(local_state) else { return Vec::new() };
    let Some(cache) = json.pointer("/profile/info_cache").and_then(|c| c.as_object()) else { return Vec::new() };
    let mut out: Vec<BrowserProfile> = cache
        .iter()
        // The folder goes into a quoted command-line argument.
        .filter(|(dir, _)| !dir.is_empty() && !dir.contains('"'))
        .map(|(dir, info)| BrowserProfile {
            dir: dir.clone(),
            name: info.get("name").and_then(|n| n.as_str()).filter(|n| !n.trim().is_empty()).unwrap_or(dir).to_string(),
        })
        .collect();
    out.sort_by_key(|p| p.name.to_lowercase());
    out
}

/// A folder name no profile uses yet: the browser creates the profile on its first launch with it.
fn next_profile_dir(user_data: &Path) -> String {
    (1..).map(|n| format!("Profile {n}")).find(|d| !user_data.join(d).exists()).unwrap_or_default()
}

/// The profiles of the browser behind `target` (empty for any other app). `target` is validated by the caller.
pub fn browser_profiles(target: &str) -> Vec<BrowserProfile> {
    let target = target.to_string();
    let Some(Some(exe)) = with_com(move || desktop_exe(&target)) else { return Vec::new() };
    browser_user_data(&exe)
        .and_then(|d| std::fs::read_to_string(d.join("Local State")).ok())
        .map(|s| parse_profiles(&s))
        .unwrap_or_default()
}

/// Opens a window of the browser behind `target` in one of its profiles, or in a new profile when `profile` is None
/// (the browser then asks which account to sign in with). `target` is validated by the caller.
pub fn launch_browser_profile(target: &str, profile: Option<String>) -> Result<(), String> {
    let target = target.to_string();
    on_launch_thread(move || {
        unsafe {
            let _ = AllowSetForegroundWindow(ASFW_ANY);
        }
        let exe = desktop_exe(&target).ok_or("this app has no executable")?;
        let data = browser_user_data(&exe).ok_or("this app has no browser profiles")?;
        let dir = match profile {
            Some(dir) => {
                let local = std::fs::read_to_string(data.join("Local State")).unwrap_or_default();
                parse_profiles(&local).into_iter().find(|p| p.dir == dir).ok_or("this profile no longer exists")?.dir
            }
            None => next_profile_dir(&data),
        };
        shell_open(&exe, Some(&format!("--profile-directory=\"{dir}\" --new-window")))
    })
}

/// Files dropped on a dock icon: open them with that app (macOS dock semantics). `target` and
/// `files` must already be validated by the caller (`commands::open_files_with`). Never surfaces an
/// existing window instead: single-instance apps get the paths through their own relaunch hand-off.
pub fn open_files_with(target: &str, files: Vec<String>) -> Result<(), String> {
    let target = target.to_string();
    on_launch_thread(move || {
        unsafe {
            let _ = AllowSetForegroundWindow(ASFW_ANY);
        }
        if let Some(aumid) = target.strip_prefix(APPS_FOLDER_PREFIX) {
            if let Some(exe) = known_folder_exe(aumid) {
                return shell_open(&exe, Some(&quote_args(&files)));
            }
            return files.iter().try_for_each(|f| activate_packaged_for_file(aumid, f).map(drop).map_err(|e| format!("ActivateForFile failed ({e})")));
        }
        let exe = if is_shortcut(&target) { resolve_shortcut(Path::new(&target)).ok_or("shortcut has no target")? } else { target.clone() };
        shell_open(&exe, Some(&quote_args(&files)))
    })
}

/// A task of an app's jump list: `file` with `args`. A packaged app is activated with them, its file cannot be run.
pub fn launch_with(target: &str, file: &str, args: &str) -> Result<(), String> {
    let (target, file, args) = (target.to_string(), file.to_string(), args.to_string());
    on_launch_thread(move || {
        unsafe {
            let _ = AllowSetForegroundWindow(ASFW_ANY);
        }
        if let Some(aumid) = file.strip_prefix(APPS_FOLDER_PREFIX).or_else(|| target.strip_prefix(APPS_FOLDER_PREFIX).filter(|_| package_family(&file).is_some())) {
            if activate_packaged(aumid, &args).is_ok() {
                return Ok(());
            }
        }
        shell_open(&file, Some(args.as_str()).filter(|a| !a.is_empty()))
    })
}

/// Paths are validated (existing, local) so they never contain `"`; quoting keeps spaces intact.
fn quote_args(files: &[String]) -> String {
    files.iter().map(|f| format!("\"{f}\"")).collect::<Vec<_>>().join(" ")
}

fn activate_packaged_for_file(aumid: &str, file: &str) -> windows::core::Result<u32> {
    use windows::Win32::System::Com::CLSCTX_LOCAL_SERVER;
    use windows::Win32::UI::Shell::{
        ApplicationActivationManager, IApplicationActivationManager, IShellItem, SHCreateItemFromParsingName,
        SHCreateShellItemArrayFromShellItem,
    };
    let id = wide(aumid);
    let path = wide(file);
    let verb = wide("open");
    unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(path.as_ptr()), None)?;
        let items: windows::Win32::UI::Shell::IShellItemArray = SHCreateShellItemArrayFromShellItem(&item)?;
        let manager: IApplicationActivationManager = CoCreateInstance(&ApplicationActivationManager, None, CLSCTX_LOCAL_SERVER)?;
        manager.ActivateForFile(PCWSTR(id.as_ptr()), &items, PCWSTR(verb.as_ptr()))
    }
}

fn on_launch_thread(job: impl FnOnce() -> Result<(), String> + Send + 'static) -> Result<(), String> {
    use std::sync::mpsc::{RecvTimeoutError, sync_channel};
    let (tx, rx) = sync_channel(1);
    // Own STA thread: ShellExecute wants an STA, and a UAC prompt can hold the call for as long as
    // the user takes (the shared shell STA would time out and block icon extraction meanwhile).
    std::thread::Builder::new()
        .name("lucent-launch".into())
        .spawn(move || {
            let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            let out = job();
            if hr.is_ok() {
                unsafe { CoUninitialize() };
            }
            let _ = tx.send(out);
        })
        .map_err(|e| e.to_string())?;
    // A hung shell verb or a broken Store activation never holds the caller: after the timeout the
    // thread is left to finish (or wait on a UAC prompt) on its own and cleans up after itself.
    match rx.recv_timeout(LAUNCH_TIMEOUT) {
        Ok(out) => out,
        Err(RecvTimeoutError::Timeout) => Err("The app did not answer within 3 s (it may still open).".into()),
        Err(RecvTimeoutError::Disconnected) => Err("launch thread panicked".into()),
    }
}

const LAUNCH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

fn launch_on_sta(target: &str, focus_existing: bool) -> Result<(), String> {
    // The click on the dock was the last input, so this process may set the foreground: pass that
    // right on. The dock is never activated, and a consent prompt or window requested from the
    // background only flashes a button on the (hidden) taskbar: the "nothing happens" launch bug.
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    if let Some(aumid) = target.strip_prefix(APPS_FOLDER_PREFIX) {
        // Desktop apps listed by path (`{FOLDERID}\Taskmgr.exe`) are plain executables.
        if let Some(exe) = known_folder_exe(aumid) {
            return if focus_existing && surface_existing(&exe) { Ok(()) } else { shell_open(&exe, None) };
        }
        if activate_packaged(aumid, "").is_ok() {
            return Ok(());
        }
        return shell_open("explorer.exe", Some(target));
    }
    if focus_existing {
        let exe = if is_shortcut(target) {
            resolve_shortcut(Path::new(target))
        } else if target.to_ascii_lowercase().ends_with(".exe") {
            Some(target.to_string())
        } else {
            None
        };
        if exe.as_deref().is_some_and(surface_existing) {
            return Ok(());
        }
    }
    shell_open(target, None)
}

/// `{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\Taskmgr.exe` -> `C:\Windows\System32\Taskmgr.exe`.
fn known_folder_exe(aumid: &str) -> Option<String> {
    use windows::Win32::UI::Shell::{KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    let (guid, rest) = aumid.strip_prefix('{')?.split_once("}\\")?;
    let id = windows::core::GUID::try_from(guid).ok()?;
    let base = unsafe {
        let p = SHGetKnownFolderPath(&id, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const core::ffi::c_void));
        s?
    };
    let exe = Path::new(&base).join(rest);
    let is_exe = exe.extension().is_some_and(|x| x.eq_ignore_ascii_case("exe"));
    (is_exe && exe.exists()).then(|| exe.to_string_lossy().into_owned())
}

/// MSIX / Store app by AUMID (also brings a running instance to the front).
fn activate_packaged(aumid: &str, args: &str) -> windows::core::Result<u32> {
    use windows::Win32::System::Com::CLSCTX_LOCAL_SERVER;
    use windows::Win32::UI::Shell::{AO_NONE, ApplicationActivationManager, IApplicationActivationManager};
    let (id, wargs) = (wide(aumid), wide(args));
    unsafe {
        let manager: IApplicationActivationManager = CoCreateInstance(&ApplicationActivationManager, None, CLSCTX_LOCAL_SERVER)?;
        manager.ActivateApplication(PCWSTR(id.as_ptr()), if args.is_empty() { PCWSTR::null() } else { PCWSTR(wargs.as_ptr()) }, AO_NONE)
    }
}

/// Restore + focus a visible top-level window whose process is `exe`. False when there is none, or
/// when Windows refused to restore it (an elevated window): the caller then relaunches, and the
/// app's own single-instance logic surfaces it.
/// The media tile's « open the player ». SMTC names a desktop player by its bare exe (`Spotify.exe`), never a path, so
/// the shell could not run it (« The system cannot find the file ») or started a second copy. Its own window by exe
/// name, a packaged player by AUMID, else its running executable again (single-instance players show their window
/// from the tray). A player that is not running is never started.
pub fn show_player(source: &str) -> Result<(), String> {
    use super::meter::{exe_key, same_app};
    let source = source.to_string();
    on_launch_thread(move || {
        unsafe {
            let _ = AllowSetForegroundWindow(ASFW_ANY);
        }
        if source.contains('!') {
            return activate_packaged(&source, "").map(drop).map_err(|e| e.to_string());
        }
        let key = exe_key(&source);
        if key.is_empty() {
            return Ok(());
        }
        if let Some(w) = enumerate_windows().into_iter().find(|w| w.app_id.is_none() && same_app(&key, &exe_key(&w.exe))) {
            if surface_existing(&w.exe) {
                return Ok(());
            }
        }
        match super::tray_icons::processes().into_iter().find(|(_, path)| same_app(&key, &exe_key(path))) {
            Some((_, path)) => shell_open(&path, None),
            None => Ok(()),
        }
    })
}

fn surface_existing(exe: &str) -> bool {
    // Every folder window is explorer.exe: "open File Explorer" must not just focus one of them.
    if Path::new(exe).file_name().is_some_and(|n| n.eq_ignore_ascii_case("explorer.exe")) {
        return false;
    }
    // A web app's window is not its browser's: opening the browser must not just focus the PWA.
    let Some(window) = enumerate_windows().into_iter().find(|w| w.app_id.is_none() && w.exe.eq_ignore_ascii_case(exe)) else {
        return false;
    };
    unsafe {
        if IsIconic(window.hwnd).as_bool() {
            let _ = ShowWindow(window.hwnd, SW_RESTORE);
            if IsIconic(window.hwnd).as_bool() {
                return false;
            }
        }
    }
    focus(window.hwnd);
    true
}

/// Quick folders, https links and a small allow-list of Windows URI schemes (`open_target` command). Blocking.
pub fn open_target(target: &str) -> Result<(), String> {
    let shell = |arg: &str| shell_open("explorer.exe", Some(arg));
    match target {
        "downloads" => shell("shell:Downloads"),
        "screenshots" => shell("shell:Screenshots"),
        "recent" => shell("shell:Recent"),
        "recycle-bin" => shell("shell:RecycleBinFolder"),
        "documents" => shell("shell:Personal"),
        "pictures" => shell("shell:My Pictures"),
        "desktop" => shell("shell:Desktop"),
        "calendar-app" => shell_open("outlookcal:", None),
        t if t.starts_with("https://") || t.starts_with("http://") => shell_open(t, None),
        t if t.starts_with("ms-settings:") => shell_open(t, None),
        _ => Err(format!("target '{target}' is not allowed")),
    }
}

pub fn shell_open(target: &str, args: Option<&str>) -> Result<(), String> {
    shell_exec("open", target, args, SW_SHOWNORMAL)
}

/// Win+X style launch on its own STA thread (same reasons as `launch`): `verb` is "open" or
/// "runas" (UAC prompt), `show` is SW_HIDE for console tools such as shutdown.exe.
pub fn shell_exec_sta(verb: &'static str, target: &'static str, args: Option<&'static str>, show: SHOW_WINDOW_CMD) -> Result<(), String> {
    std::thread::Builder::new()
        .name("lucent-winx".into())
        .spawn(move || {
            unsafe {
                let _ = AllowSetForegroundWindow(ASFW_ANY);
            }
            let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            let out = shell_exec(verb, target, args, show);
            if hr.is_ok() {
                unsafe { CoUninitialize() };
            }
            out
        })
        .map_err(|e| e.to_string())?
        .join()
        .map_err(|_| "launch thread panicked".to_string())?
}

/// « Afficher le bureau »: Shell.Application's ToggleDesktop (the taskbar corner button's own call: a second press
/// brings the windows back), on its own STA thread. The `shell:::{3080F90D…}` launch went through a new Explorer
/// process and often did nothing.
pub fn toggle_desktop() -> Result<(), String> {
    use windows::Win32::UI::Shell::{IShellDispatch4, Shell};
    std::thread::Builder::new()
        .name("lucent-desktop".into())
        .spawn(|| unsafe {
            let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let out = CoCreateInstance::<_, IShellDispatch4>(&Shell, None, CLSCTX_INPROC_SERVER)
                .and_then(|s| s.ToggleDesktop())
                .map_err(|e| e.to_string());
            if hr.is_ok() {
                CoUninitialize();
            }
            out
        })
        .map_err(|e| e.to_string())?
        .join()
        .map_err(|_| "desktop thread panicked".to_string())?
}

/// Folder of an absolute `.exe` path (None for bare names such as `explorer.exe`, URLs, shortcuts).
pub fn working_dir(target: &str) -> Option<String> {
    let path = Path::new(target);
    let exe = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe"));
    if !exe || !path.is_absolute() {
        return None;
    }
    path.parent().filter(|p| !p.as_os_str().is_empty()).map(|p| p.to_string_lossy().into_owned())
}

// For .lnk files, forcing "open" enumerates shell verbs and can leave dozens
// of registry handles in this process per launch. Let Windows activate the
// shortcut normally, preserving its arguments, working directory and flags.
fn explicit_verb<'a>(verb: &'a str, target: &str) -> Option<&'a str> {
    (!(verb == "open" && is_shortcut(target) && !target.contains("://"))).then_some(verb)
}

fn shell_exec(verb: &str, target: &str, args: Option<&str>, show: SHOW_WINDOW_CMD) -> Result<(), String> {
    let wverb = explicit_verb(verb, target).map(wide);
    let wtarget = wide(target);
    let wargs = args.map(wide);
    // Start in the program's own folder, like Explorer does: apps such as G-Helper only open their window when
    // started from there (otherwise they assume an autostart and stay in the tray). `.lnk` keep their own folder.
    let wdir = working_dir(target).map(|d| wide(&d));
    // FLAG_NO_UI: a missing target returns an error instead of a modal "Windows cannot find…" box that
    // stays hidden behind the (hidden) taskbar and pins this thread. The UAC prompt still shows.
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC,
        lpVerb: wverb.as_ref().map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr())),
        lpFile: PCWSTR(wtarget.as_ptr()),
        lpParameters: wargs.as_ref().map(|a| PCWSTR(a.as_ptr())).unwrap_or(PCWSTR::null()),
        lpDirectory: wdir.as_ref().map(|d| PCWSTR(d.as_ptr())).unwrap_or(PCWSTR::null()),
        nShow: show.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info) }.map_err(|e| format!("ShellExecuteExW failed ({e})"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_ordinary_shortcut_launches_use_the_default_shell_verb() {
        assert_eq!(explicit_verb("open", r"C:\Test Files\app.LNK"), None);
        assert_eq!(explicit_verb("runas", "app.lnk"), Some("runas"));
        assert_eq!(explicit_verb("open", "app.lnk.exe"), Some("open"));
        assert_eq!(explicit_verb("open", "example.url"), Some("open"));
        assert_eq!(explicit_verb("open", "https://example.org/app.lnk"), Some("open"));
    }

    #[test]
    fn tray_png_preserves_small_rectangular_icon_dimensions() {
        use windows::Win32::UI::WindowsAndMessaging::CreateIcon;
        // 16-bit-wide monochrome rows, 24 rows in each mask.
        let and = [0xffu8; 48];
        let xor = [0u8; 48];
        let icon = unsafe { CreateIcon(None, 16, 24, 1, 1, and.as_ptr(), xor.as_ptr()) }.unwrap();
        let bytes = native_icon_png(icon);
        let _ = unsafe { DestroyIcon(icon) };
        let raster = image::load_from_memory(&bytes.unwrap()).unwrap();
        assert_eq!((raster.width(), raster.height()), (16, 24));
    }

    #[test]
    fn explorer_pins_accept_only_launchers_and_folders() {
        let dir = std::env::temp_dir().join(format!("lucent.pins.{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        assert_eq!(drop_name(&dir), dir.file_name().unwrap().to_str());
        for (file, name) in [("My App.LNK", Some("My App")), ("Game.url", Some("Game")), ("app.ExE", Some("app")), ("pic.png", None), ("note.txt", None)] {
            let path = dir.join(file);
            std::fs::write(&path, []).unwrap();
            assert_eq!(drop_name(&path), name);
            std::fs::remove_file(&path).unwrap();
            assert!(drop_name(&path).is_none());
        }
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn a_generic_last_part_is_left_out_of_exe_names() {
        assert_eq!(tidy_stem("WhatsApp.Root"), "WhatsApp");
        assert_eq!(tidy_stem("Foo.Desktop"), "Foo");
        assert_eq!(tidy_stem("Bar.APP"), "Bar");
        assert_eq!(tidy_stem("Foo.Bar.App"), "Foo.Bar");
        // Only one known generic part, and never the whole name.
        assert_eq!(tidy_stem("Foo.Bar"), "Foo.Bar");
        assert_eq!(tidy_stem("Flow.Launcher"), "Flow.Launcher");
        assert_eq!(tidy_stem("Notepad++"), "Notepad++");
        assert_eq!(tidy_stem("node.js"), "node.js");
        assert_eq!(tidy_stem(".Root"), ".Root");
        assert_eq!(tidy_stem(".app"), ".app");
        assert_eq!(tidy_stem("WhatsApp.Root."), "WhatsApp.Root.");
        assert_eq!(tidy_stem("App"), "App");
        assert_eq!(tidy_stem(""), "");
    }

    #[test]
    fn only_one_word_names_are_tidied() {
        assert_eq!(tidy_name("WhatsApp.Root"), "WhatsApp");
        assert_eq!(tidy_name("Google Chrome"), "Google Chrome");
        assert_eq!(tidy_name("Contoso Host.App"), "Contoso Host.App");
        assert_eq!(tidy_name("Foo.Bar"), "Foo.Bar");
        assert_eq!(tidy_name(".Root"), ".Root");
    }

    #[test]
    fn dock_click_uses_the_actual_foreground_for_minimize() {
        let app = HWND(std::ptr::without_provenance_mut(1));
        let settings = HWND(std::ptr::without_provenance_mut(2));
        assert_eq!(activation_for_state(app, settings, false), Activation::Focus);
        assert_eq!(activation_for_state(app, app, false), Activation::Minimize);
        assert_eq!(activation_for_state(app, settings, true), Activation::Restore);
    }

    #[test]
    fn a_pin_is_added_once_and_removed_by_target() {
        let pin = |t: &str, exe: Option<&str>| Pin { target: t.into(), name: t.into(), icon_key: t.into(), exe: exe.map(str::to_string) };
        let pins = vec![pin(r"C:\a\Code.lnk", Some(r"C:\a\Code.exe"))];
        // Same target (any case) or same executable: already pinned.
        assert_eq!(with_pin(pins.clone(), r"c:\A\code.lnk".into(), "x".into(), "x".into(), None).len(), 1);
        assert_eq!(with_pin(pins.clone(), r"C:\a\Code.exe".into(), "x".into(), "x".into(), Some(r"c:\a\code.exe".into())).len(), 1);
        let more = with_pin(pins, r"C:\b\Notepad.exe".into(), "Notepad".into(), "k".into(), Some(r"C:\b\Notepad.exe".into()));
        assert_eq!(more.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), [r"C:\a\Code.lnk", "Notepad"]);
        assert_eq!(without_pin(more, r"C:\a\Code.lnk").len(), 1);
    }

    #[test]
    fn programs_start_in_their_own_folder() {
        assert_eq!(working_dir(r"C:\Tools\GHelper\GHelper.exe").as_deref(), Some(r"C:\Tools\GHelper"));
        assert_eq!(working_dir(r"C:\Tools\App.EXE").as_deref(), Some(r"C:\Tools"));
        assert_eq!(working_dir("explorer.exe"), None);
        assert_eq!(working_dir(r"C:\Users\me\Desktop\Steam.lnk"), None);
        assert_eq!(working_dir("ms-settings:network-wifi"), None);
    }

    #[test]
    fn browsers_open_a_new_window_with_their_own_switch() {
        assert_eq!(new_window_flag(r"C:\Program Files\Google\Chrome\Application\chrome.exe"), Some("--new-window"));
        assert_eq!(new_window_flag(r"C:\Program Files (x86)\Microsoft\Edge\Application\MSEDGE.EXE"), Some("--new-window"));
        assert_eq!(new_window_flag(r"C:\Program Files\BraveSoftware\Brave-Browser\Application\brave.exe"), Some("--new-window"));
        assert_eq!(new_window_flag(r"C:\Program Files\Mozilla Firefox\firefox.exe"), Some("-new-window"));
        assert_eq!(new_window_flag(r"C:\Windows\notepad.exe"), None);
        assert_eq!(with_flag(r#"--profile-directory="Profile 1""#, "--new-window"), r#"--profile-directory="Profile 1" --new-window"#);
        assert_eq!(with_flag("  ", "--new-window"), "--new-window");
        assert_eq!(with_flag("--new-window", "--new-window"), "--new-window");
    }

    #[test]
    fn browser_profiles_come_from_local_state_and_a_new_one_takes_a_free_folder() {
        let state = r#"{"profile":{"info_cache":{
            "Profile 2":{"name":"Travail"},"Default":{"name":"Votre Chrome"},"Profile 3":{"name":"  "},"Bad\"dir":{"name":"x"}}}}"#;
        let dirs: Vec<(String, String)> = parse_profiles(state).into_iter().map(|p| (p.dir, p.name)).collect();
        assert_eq!(dirs, [("Profile 3".into(), "Profile 3".into()), ("Profile 2".into(), "Travail".into()), ("Default".into(), "Votre Chrome".into())]);
        assert!(parse_profiles("not json").is_empty());
        assert!(parse_profiles("{}").is_empty());

        let data = std::env::temp_dir().join(format!("lucent-profiles-{}", std::process::id()));
        std::fs::create_dir_all(data.join("Profile 1")).unwrap();
        assert_eq!(next_profile_dir(&data), "Profile 2");
        let _ = std::fs::remove_dir_all(&data);

        assert!(browser_user_data(r"C:\Program Files\Google\Chrome\Application\chrome.exe").unwrap().ends_with(r"Google\Chrome\User Data"));
        assert!(browser_user_data(r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe").unwrap().ends_with(r"Microsoft\Edge\User Data"));
        assert!(browser_user_data(r"C:\Windows\notepad.exe").is_none());
    }

    #[test]
    fn path_style_aumids_resolve_to_their_exe() {
        // FOLDERID_System, as the AppsFolder lists Task Manager.
        let exe = known_folder_exe(r"{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\Taskmgr.exe").expect("taskmgr resolves");
        assert!(exe.to_ascii_lowercase().ends_with(r"\system32\taskmgr.exe"), "{exe}");
        assert_eq!(known_folder_exe("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"), None);
        assert_eq!(known_folder_exe(r"{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\drivers"), None);
    }
}

#[cfg(test)]
mod aumid_tests {
    use super::{RawWindow, own_app_id, pin_claims};
    use windows::Win32::Foundation::HWND;

    #[test]
    fn web_apps_get_their_own_entry() {
        // A browser's own windows carry no marker: they stay with the browser.
        assert_eq!(own_app_id(Some("Chrome".into()), None), None);
        assert_eq!(own_app_id(Some("MSEdge.UserData.Profile1".into()), None), None);
        assert_eq!(own_app_id(None, None), None);
        // Web apps installed from the browser or from the Store.
        assert_eq!(own_app_id(Some("Chrome._crx_abcdef".into()), None).as_deref(), Some("Chrome._crx_abcdef"));
        let tiktok_id = "BytedancePte.Ltd.TikTok_6yccndn6064se!App";
        assert_eq!(own_app_id(Some(tiktok_id.into()), None).as_deref(), Some(tiktok_id));
        // A Store app's window carries its own process's AUMID: nothing to split off.
        let calc_id = "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App";
        assert_eq!(own_app_id(Some(calc_id.into()), Some(&calc_id.to_ascii_lowercase())), None);

        let edge = r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe";
        let window = |exe: &str, aumid: Option<&str>, app_id: Option<&str>| RawWindow {
            hwnd: HWND::default(),
            title: String::new(),
            exe: exe.into(),
            aumid: aumid.map(Into::into),
            app_id: app_id.map(Into::into),
        };
        let tiktok = window(edge, None, Some(tiktok_id));
        assert!(!pin_claims(Some(edge), None, &tiktok), "the Edge pin must not take the web app");
        assert!(pin_claims(None, Some(&tiktok_id.to_ascii_lowercase()), &tiktok));
        assert!(pin_claims(Some(&edge.to_ascii_uppercase()), None, &window(edge, None, None)));
        assert!(!pin_claims(None, Some(tiktok_id), &window(edge, None, None)));
        let calc = window(r"C:\Program Files\WindowsApps\Calc\CalculatorApp.exe", Some(calc_id), None);
        assert!(pin_claims(None, Some(calc_id), &calc), "a Store pin takes its app's windows");
    }

    /// Hand check: open a browser and an installed web app first. `cargo test --lib live_window_aumids -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_window_aumids() {
        use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        for w in super::enumerate_windows() {
            let exe = w.exe.rsplit('\\').next().unwrap_or("");
            println!("{exe:<26} own={:<44} window={:?}", format!("{:?}", w.app_id), super::window_aumid(w.hwnd));
        }
    }

    /// Hand check: open Calculator / Photos first. `cargo test --lib live_packaged_aumid -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_packaged_aumid() {
        let wins = super::enumerate_windows();
        for w in &wins {
            println!("{:<40} {:?}", w.exe.rsplit('\\').next().unwrap_or(""), w.aumid);
        }
        assert!(wins.iter().any(|w| w.aumid.is_some()), "no packaged window open");
    }

    #[test]
    fn desktop_process_has_no_aumid() {
        assert_eq!(super::process_aumid(std::process::id()), None);
    }
}

#[cfg(test)]
mod live_focus {
    /// Hand check: Notepad minimized behind another app, run from a background process (no click right).
    /// `cargo test -p lucent-core --lib live_focus -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn a_restored_window_comes_in_front() {
        use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, GetForegroundWindow, IsIconic};
        let h = unsafe { FindWindowW(windows::core::w!("Notepad"), None) }.expect("open Notepad first");
        assert!(unsafe { IsIconic(h) }.as_bool(), "minimize Notepad first");
        super::restore_window(h);
        super::focus(h);
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_eq!(unsafe { GetForegroundWindow() }, h, "Notepad is not in front");
    }
}
