//! Notification-area apps behind the dock's « Afficher les icônes cachées » chevron.
//!
//! **Silent enumeration**: the Windows tray / overflow UI is never shown, focused or clicked:
//! 1. Windows 11 records every app that ever showed a tray icon under
//!    `HKCU\Control Panel\NotifyIconSettings\<id>` (`ExecutablePath`, possibly prefixed with a
//!    Known Folder GUID, `InitialTooltip`, `IsPromoted`, `IconSnapshot`). An entry is live when
//!    its executable is running. lucent's own entry is listed too (`is_self`).
//! 2. UI Automation (`TreeScope_Descendants`) reads `NotifyItemIcon`s from `Shell_TrayWnd` and the
//!    overflow (`TopLevelWindowForOverflowXamlIsland`) **only when Windows already exposes them**
//!    (taskbar on screen, flyout opened by the user): live names, and with the overflow open,
//!    running apps without a live icon drop out for a while (`ABSENT_TTL`). Windows does not expose
//!    the tray XAML while the taskbar is hidden, and never builds the overflow tree until it opens.
//! 3. Windows 10 (and Windows 11 before `NotifyIconSettings`): the same history in Explorer's
//!    `TrayNotify\IconStreams` registry value (`parse_icon_streams`). Explorer writes it back when
//!    it exits, so an app seen for the very first time joins the list after the next sign-in.
//!    Lucent never reads another process's memory: registry, process list and UIA only.
//!
//! Icons: the one the app shows now (`tray_host`: UniKey's V / E), else the executable's (SHGetFileInfo, bounded LRU), else one of the app's window icons
//! (WM_GETICON / GCLP_HICON), else the shell's `IconSnapshot`. An executable without an icon resource (the shell would
//! answer with its blank program icon) takes the `IconSnapshot` first, then a window icon (`icon_order`). With none the dock
//! draws a fallback glyph; an item is never dropped for lack of an icon.
//!
//! **Actions** act on the application, never on the shell:
//! * Open: restore + focus the app's main window; else a silent UIA Invoke when the item happens
//!   to be exposed (no cursor, no reveal); else a real click on its icon when `tray_host` knows it; else the shell's own left click posted to the app's tray
//!   host window when its framework is known (WinForms, WPF, Qt, Electron: `tray_host`), counted only once
//!   a window of the app shows; else relaunch the executable from its own folder (single-instance tray apps surface their window); else show its
//!   hidden window.
//! * Quit: `WM_CLOSE` to every top-level window of the app's processes, then, once no visible
//!   window remains, terminate what is still running (a visible "save changes?" prompt is left alone).
//! lucent's own entry is handled by the dock (Settings modal / restore-and-quit).
//!
//! UIA objects live only on a per-call worker thread that initializes COM itself (invariant 5).

use std::collections::HashSet;
use std::path::Path;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use serde::Serialize;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT, WAIT_TIMEOUT, WPARAM};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, REG_VALUE_TYPE, RRF_RT_REG_BINARY, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW,
    RegGetValueW, RegOpenKeyExW,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationInvokePattern, IUIAutomationLegacyIAccessiblePattern,
    TreeScope_Descendants, UIA_InvokePatternId, UIA_LegacyIAccessiblePatternId,
};
use windows::Win32::UI::Shell::{ExtractIconExW, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, EnumWindows, FindWindowW, GW_OWNER, GWL_EXSTYLE, GWL_STYLE, GetClassNameW, GetCursorPos, GetForegroundWindow, GetWindow, GetWindowLongW,
    GetWindowRect, GetWindowTextLengthW, IsIconic, IsWindowVisible, PostMessageW, SW_RESTORE, SW_SHOW, ShowWindow, WM_APP, WM_CLOSE,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_USER, WS_CAPTION, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, GUID, PCWSTR, PWSTR, w};

use super::tray_host::{self, Click};
use super::{apps_enum, from_wide, wide};
use crate::lru::LruCache;

const SETTINGS_KEY: &str = r"Control Panel\NotifyIconSettings";
const STREAMS_KEY: &str = r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\TrayNotify";
/// `IconStreams` layout (Windows 7 – 10): a 20-byte header, then fixed-size records that start with
/// the executable path (264 UTF-16 units, ROT13) followed by the visibility DWORD (2 = always shown).
const STREAM_HEADER: usize = 20;
const STREAM_RECORD: usize = 1640;
const STREAM_PATH: usize = 528;
/// A running app the live tray tree showed without an icon stays out of the list this long.
const ABSENT_TTL: Duration = Duration::from_secs(10 * 60);
/// How long Quit waits for the windows to close before terminating what is left.
const QUIT_GRACE: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TrayIcon {
    /// NotifyIconSettings sub-key (stable across restarts), or `is:<exe>` from IconStreams (Windows 10).
    pub id: String,
    pub name: String,
    pub exe: String,
    /// PNG data URL; None = the dock draws its fallback glyph.
    pub icon_png: Option<String>,
    /// Lives in the "hidden icons" overflow rather than on the taskbar.
    pub is_hidden_overflow: bool,
    /// lucent's own tray entry (the dock handles Open / Settings / Quit itself).
    pub is_self: bool,
    /// The app's own clicks and right-click menu are reachable (`Action::Menu`).
    pub has_menu: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Open,
    /// The app's main window to the front (lucent's own Settings are opened by the dock).
    Settings,
    Quit,
    /// Left / double click on the icon itself, as on the taskbar (icons pinned to the dock).
    Click,
    DoubleClick,
    /// The app's own right-click menu, at the cursor.
    Menu,
}

impl Action {
    pub fn parse(s: &str) -> Option<Action> {
        match s {
            "open" => Some(Action::Open),
            "settings" => Some(Action::Settings),
            "quit" => Some(Action::Quit),
            "click" => Some(Action::Click),
            "doubleClick" => Some(Action::DoubleClick),
            "menu" => Some(Action::Menu),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Outcome {
    /// A main window was restored / focused.
    Focused,
    /// The tray item itself was invoked (silent UIA Invoke).
    Invoked,
    /// The executable was started again (single-instance apps surface their window).
    Launched,
    /// The app's hidden main window was shown.
    Shown,
    /// Every process exited after WM_CLOSE.
    Closed,
    /// Windows were closed, the background process was terminated.
    Terminated,
    /// A window is still visible after WM_CLOSE (e.g. a "save changes?" prompt): left to the user.
    StillOpen,
}

// ---------------------------------------------------------------------------------------------
// Pure helpers
// ---------------------------------------------------------------------------------------------

/// `{GUID}\rest` -> (GUID, rest). Plain paths -> None.
pub fn split_known_folder(path: &str) -> Option<(GUID, &str)> {
    let rest = path.strip_prefix('{')?;
    let end = rest.find('}')?;
    let hex: String = rest[..end].chars().filter(|c| *c != '-').collect();
    if hex.len() != 32 {
        return None;
    }
    let value = u128::from_str_radix(&hex, 16).ok()?;
    Some((GUID::from_u128(value), rest[end + 1..].trim_start_matches('\\')))
}

fn rot13(c: u16) -> u16 {
    match c {
        0x41..=0x5A => (c - 0x41 + 13) % 26 + 0x41,
        0x61..=0x7A => (c - 0x61 + 13) % 26 + 0x61,
        _ => c,
    }
}

/// `(executable path, always shown on the taskbar)` of every `IconStreams` record. A blob without
/// the known layout, or a record whose path is not a path, yields nothing rather than garbage.
pub fn parse_icon_streams(blob: &[u8]) -> Vec<(String, bool)> {
    if blob.len() < STREAM_HEADER || (blob.len() - STREAM_HEADER) % STREAM_RECORD != 0 {
        return Vec::new();
    }
    blob[STREAM_HEADER..]
        .chunks_exact(STREAM_RECORD)
        .filter_map(|record| {
            let units: Vec<u16> = record[..STREAM_PATH].chunks_exact(2).map(|c| rot13(u16::from_le_bytes([c[0], c[1]]))).collect();
            let path = from_wide(&units);
            let absolute = path.get(1..3) == Some(":\\") || split_known_folder(&path).is_some();
            let visibility = u32::from_le_bytes(record[STREAM_PATH..STREAM_PATH + 4].try_into().ok()?);
            absolute.then_some((path, visibility == 2))
        })
        .collect()
}

fn fold(s: &str) -> String {
    super::app_search::fold(s.trim())
}

/// How well a UIA tray item name ("Riot Client", " Discord", "AMD Software: Adrenalin Edition\n…")
/// matches one of an entry's names. 0 = no match.
pub fn match_score(candidates: &[String], uia_name: &str) -> u32 {
    let item = fold(uia_name.lines().next().unwrap_or(""));
    if item.is_empty() {
        return 0;
    }
    let mut best = 0;
    for c in candidates.iter().map(|c| fold(c)).filter(|c| c.len() >= 2) {
        let score = if c == item {
            100
        } else if item.starts_with(&c) || c.starts_with(&item) {
            80
        } else if item.contains(&c) || c.contains(&item) {
            60
        } else {
            let a: HashSet<&str> = item.split(|ch: char| !ch.is_alphanumeric()).filter(|w| w.len() >= 3).collect();
            let shared = c.split(|ch: char| !ch.is_alphanumeric()).filter(|w| w.len() >= 3 && a.contains(w)).count();
            if shared > 0 { 30 + 10 * shared as u32 } else { 0 }
        };
        best = best.max(score);
    }
    best
}

/// System-owned entries (Explorer, the Windows Update flyout host…) are not apps.
fn is_shell_owned(exe_lower: &str) -> bool {
    exe_lower.ends_with("\\explorer.exe") || exe_lower.ends_with("\\monotificationux.exe") || exe_lower.ends_with("\\rundll32.exe")
}

/// Where a tray app's picture comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconSource {
    Exe,
    Window,
    Snapshot,
}

/// Sources to try, best first. Without an icon resource the exe's shell icon is the blank program
/// icon, and a window icon is often that same blank icon, so the tray's own picture comes first.
pub fn icon_order(exe_has_icon: bool) -> &'static [IconSource] {
    if exe_has_icon {
        &[IconSource::Exe, IconSource::Window, IconSource::Snapshot]
    } else {
        &[IconSource::Snapshot, IconSource::Window]
    }
}

/// Drop bidi / zero-width marks shells put in tooltips (U+202A before "Microsoft 365…").
pub fn clean_name(s: &str) -> String {
    s.lines()
        .next()
        .unwrap_or("")
        .chars()
        .filter(|c| !matches!(*c as u32, 0x200B..=0x200F | 0x202A..=0x202E | 0x2066..=0x2069 | 0xFEFF))
        .collect::<String>()
        .trim()
        .to_string()
}

pub fn has_area(r: RECT) -> bool {
    r.right - r.left >= 4 && r.bottom - r.top >= 4
}

/// What Quit does once the grace period is over.
#[derive(Debug, PartialEq, Eq)]
pub enum QuitStep {
    Done,
    /// A visible window survived WM_CLOSE: the app is asking the user something.
    LeaveToUser,
    /// Only background processes remain.
    Terminate,
}

pub fn quit_step(alive_processes: usize, visible_windows: usize) -> QuitStep {
    if alive_processes == 0 {
        QuitStep::Done
    } else if visible_windows > 0 {
        QuitStep::LeaveToUser
    } else {
        QuitStep::Terminate
    }
}

/// Exes (lower-case) the live tray tree showed without an icon, with when that was seen.
#[derive(Debug, Default)]
pub struct Absent(Vec<(String, Instant)>);

impl Absent {
    pub fn mark(&mut self, exe: &str, at: Instant) {
        self.clear(exe);
        self.0.push((exe.to_string(), at));
        if self.0.len() > 64 {
            self.0.remove(0);
        }
    }
    pub fn clear(&mut self, exe: &str) {
        self.0.retain(|(e, _)| e != exe);
    }
    pub fn contains(&self, exe: &str, now: Instant, ttl: Duration) -> bool {
        self.0.iter().any(|(e, at)| e == exe && now.saturating_duration_since(*at) < ttl)
    }
}

static ABSENT: Lazy<Mutex<Absent>> = Lazy::new(|| Mutex::new(Absent::default()));

static OWN_ICON: Lazy<Mutex<LruCache<bool>>> = Lazy::new(|| Mutex::new(LruCache::new(apps_enum::ICON_CACHE_CAPACITY)));

/// The executable carries an icon resource (index -1 only counts them). Cached per path in a bounded LRU.
fn has_own_icon(exe: &str) -> bool {
    if let Some(hit) = OWN_ICON.lock().get(exe) {
        return hit;
    }
    let wexe = wide(exe);
    let own = unsafe { ExtractIconExW(PCWSTR(wexe.as_ptr()), -1, None, None, 0) } != 0;
    OWN_ICON.lock().insert(exe.to_string(), own);
    own
}

// ---------------------------------------------------------------------------------------------
// Registry + processes
// ---------------------------------------------------------------------------------------------

struct Entry {
    id: String,
    exe: String,
    tooltip: String,
    promoted: bool,
    snapshot: Option<Vec<u8>>,
}

fn reg_value(key: HKEY, sub: &str, name: &str, flags: windows::Win32::System::Registry::REG_ROUTINE_FLAGS) -> Option<Vec<u8>> {
    let wsub = wide(sub);
    let wname = wide(name);
    unsafe {
        let mut size = 0u32;
        let mut kind = REG_VALUE_TYPE::default();
        RegGetValueW(key, PCWSTR(wsub.as_ptr()), PCWSTR(wname.as_ptr()), flags, Some(&mut kind), None, Some(&mut size)).ok().ok()?;
        let mut buf = vec![0u8; size as usize];
        RegGetValueW(
            key,
            PCWSTR(wsub.as_ptr()),
            PCWSTR(wname.as_ptr()),
            flags,
            Some(&mut kind),
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut size),
        )
        .ok()
        .ok()?;
        buf.truncate(size as usize);
        Some(buf)
    }
}

fn reg_string(key: HKEY, sub: &str, name: &str) -> Option<String> {
    let bytes = reg_value(key, sub, name, RRF_RT_REG_SZ)?;
    let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    Some(from_wide(&units))
}

fn expand_known_folder(path: &str) -> String {
    let Some((guid, rest)) = split_known_folder(path) else { return path.to_string() };
    unsafe {
        match SHGetKnownFolderPath(&guid, KF_FLAG_DEFAULT, None) {
            Ok(p) => {
                let base = p.to_string().unwrap_or_default();
                CoTaskMemFree(Some(p.0 as *const _));
                Path::new(&base).join(rest).to_string_lossy().into_owned()
            }
            Err(_) => path.to_string(),
        }
    }
}

/// Windows 11's `NotifyIconSettings` when it has entries, else Windows 10's `IconStreams`.
fn read_entries() -> Vec<Entry> {
    let entries = read_notify_settings();
    if !entries.is_empty() {
        return entries;
    }
    let blob = reg_value(HKEY_CURRENT_USER, STREAMS_KEY, "IconStreams", RRF_RT_REG_BINARY).unwrap_or_default();
    parse_icon_streams(&blob)
        .into_iter()
        .map(|(raw, promoted)| {
            let exe = expand_known_folder(&raw);
            Entry { id: format!("is:{}", exe.to_ascii_lowercase()), exe, tooltip: String::new(), promoted, snapshot: None }
        })
        .collect()
}

fn read_notify_settings() -> Vec<Entry> {
    let mut out = Vec::new();
    let wkey = wide(SETTINGS_KEY);
    let mut key = HKEY::default();
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(wkey.as_ptr()), None, KEY_READ, &mut key) }.is_err() {
        return out;
    }
    let mut index = 0u32;
    loop {
        let mut name = [0u16; 128];
        let mut len = name.len() as u32;
        if unsafe { RegEnumKeyExW(key, index, Some(PWSTR(name.as_mut_ptr())), &mut len, None, None, None, None) }.is_err() {
            break;
        }
        index += 1;
        let id = from_wide(&name[..len as usize]);
        let Some(raw_exe) = reg_string(key, &id, "ExecutablePath") else { continue };
        let promoted = reg_value(key, &id, "IsPromoted", RRF_RT_REG_DWORD)
            .map(|b| b.first().copied().unwrap_or(0) != 0)
            .unwrap_or(false);
        let snapshot = reg_value(key, &id, "IconSnapshot", RRF_RT_REG_BINARY).filter(|b| b.starts_with(&[0x89, b'P', b'N', b'G']));
        let tooltip = reg_string(key, &id, "InitialTooltip").unwrap_or_default();
        out.push(Entry { id, exe: expand_known_folder(&raw_exe), tooltip, promoted, snapshot });
    }
    unsafe {
        let _ = RegCloseKey(key);
    }
    out
}

/// (pid, lower-cased image path) of every process we can query.
pub(crate) fn processes() -> Vec<(u32, String)> {
    let mut out = Vec::new();
    unsafe {
        if let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) {
            let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            let mut ok = Process32FirstW(snap, &mut entry).is_ok();
            while ok {
                if let Some(path) = apps_enum::process_image_path(entry.th32ProcessID) {
                    out.push((entry.th32ProcessID, path.to_ascii_lowercase()));
                }
                ok = Process32NextW(snap, &mut entry).is_ok();
            }
            let _ = CloseHandle(snap);
        }
    }
    out
}

static RUNNING: Lazy<Mutex<Option<(Instant, Vec<(u32, String)>)>>> = Lazy::new(|| Mutex::new(None));

/// `processes()` cached for 2 s (the popup refreshes while open).
fn running() -> Vec<(u32, String)> {
    if let Some((at, list)) = RUNNING.lock().as_ref() {
        if at.elapsed() < Duration::from_secs(2) {
            return list.clone();
        }
    }
    let list = processes();
    *RUNNING.lock() = Some((Instant::now(), list.clone()));
    list
}

fn pids_of(exe_lower: &str) -> Vec<u32> {
    processes().into_iter().filter(|(_, p)| p == exe_lower).map(|(pid, _)| pid).collect()
}

fn own_exe() -> String {
    std::env::current_exe().map(|p| p.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
}

/// Names a tray item may carry for this app, best display name first: a short tooltip, the product
/// name, the file stem. (A tooltip that is a whole sentence is a status, not a name.)
fn candidates_for(exe: &str, tooltip: &str) -> Vec<String> {
    let mut names = Vec::new();
    let tooltip = clean_name(tooltip);
    let friendly = apps_enum::friendly_name(exe);
    if !tooltip.is_empty() && tooltip.chars().count() <= 32 {
        names.push(tooltip.clone());
    }
    names.push(friendly);
    if !tooltip.is_empty() && tooltip.chars().count() > 32 {
        names.push(tooltip);
    }
    if let Some(stem) = Path::new(exe).file_stem().and_then(|s| s.to_str()) {
        names.push(stem.to_string());
    }
    names
}

/// Names seen on real tray items (exe -> tray name), so the list shows them.
static SEEN_NAMES: Lazy<Mutex<Vec<(String, String)>>> = Lazy::new(|| Mutex::new(Vec::new()));

fn remember_name(exe: &str, name: &str) {
    let name = clean_name(name);
    if name.is_empty() {
        return;
    }
    let lower = exe.to_ascii_lowercase();
    let mut seen = SEEN_NAMES.lock();
    seen.retain(|(e, _)| *e != lower);
    seen.push((lower, name));
    if seen.len() > 64 {
        seen.remove(0);
    }
}

fn live_entries() -> Vec<Entry> {
    let running: HashSet<String> = running().into_iter().map(|(_, p)| p).collect();
    let mut seen = HashSet::new();
    let mut out: Vec<Entry> = read_entries()
        .into_iter()
        .filter(|e| {
            let lower = e.exe.to_ascii_lowercase();
            running.contains(&lower) && !is_shell_owned(&lower) && seen.insert(lower)
        })
        .collect();
    // Icons the apps sent the tray host that Windows has not listed (yet): Windows writes NotifyIconSettings late, or
    // under the folder of an older version (Discord's app-x.y.z), and Windows 10 only at sign-out. They were missing.
    out.extend(unlisted(&seen, tray_host::shown_exes(), &running).into_iter().map(|exe| Entry {
        id: format!("live:{exe}"),
        exe,
        tooltip: String::new(),
        promoted: false,
        snapshot: None,
    }));
    out
}

/// The live tray apps still running that the registry list left out.
fn unlisted(listed: &HashSet<String>, live: Vec<String>, running: &HashSet<String>) -> Vec<String> {
    live.into_iter().filter(|exe| !listed.contains(exe) && running.contains(exe) && !is_shell_owned(exe)).collect()
}

// ---------------------------------------------------------------------------------------------
// Listing
// ---------------------------------------------------------------------------------------------

/// A window icon of one of the app's processes (`hwnd:` keys go through the icon LRU).
fn window_icon_of(pids: &HashSet<u32>) -> Option<String> {
    windows_of(pids)
        .into_iter()
        .filter(|w| w.main_like)
        .find_map(|w| apps_enum::tray_icon_data_url(&format!("hwnd:{}", w.hwnd.0 as isize)))
}

pub fn list() -> Vec<TrayIcon> {
    let entries = live_entries();
    // Live UIA names when Windows already exposes the tray (never revealed for this).
    if let Ok(Some((names, complete))) = on_uia_thread(exposed_tray_names) {
        reconcile(&entries, &names, complete);
    }
    let procs = running();
    let running_exes: HashSet<String> = procs.iter().map(|(_, p)| p.clone()).collect();
    let pids = |exe_lower: &str| procs.iter().filter(|(_, p)| p == exe_lower).map(|(pid, _)| *pid).collect::<HashSet<u32>>();
    let own = own_exe();
    let seen = SEEN_NAMES.lock().clone();
    let now = Instant::now();
    let mut covered_exes: HashSet<String> = HashSet::new();
    let mut out = Vec::new();

    // First emit live icons tracked directly by `tray_host` so multi-icon apps and live `szTip` tooltips stay intact.
    for live in tray_host::live_icons() {
        let lower = live.exe.to_ascii_lowercase();
        if !running_exes.contains(&lower) || is_shell_owned(&lower) {
            continue;
        }
        covered_exes.insert(lower.clone());
        // Skip icons explicitly marked `NIS_HIDDEN` by their owner app.
        if live.hidden {
            continue;
        }
        let reg = entries.iter().find(|e| e.exe.to_ascii_lowercase() == lower);
        let tip = live.tip.as_deref().filter(|s| !s.is_empty());
        let name = tip
            .and_then(|t| candidates_for(&live.exe, t).into_iter().next())
            .or_else(|| seen.iter().find(|(exe, _)| *exe == lower).map(|(_, n)| n.clone()))
            .unwrap_or_else(|| candidates_for(&live.exe, reg.map_or("", |r| r.tooltip.as_str())).into_iter().next().unwrap_or_default());
        let icon_png = live.png.or_else(|| {
            icon_order(has_own_icon(&lower)).iter().find_map(|source| match source {
                IconSource::Exe => apps_enum::icon_data_url(&live.exe),
                IconSource::Window => window_icon_of(&pids(&lower)),
                IconSource::Snapshot => reg.and_then(|r| r.snapshot.as_ref()).map(|png| format!("data:image/png;base64,{}", STANDARD.encode(png))),
            })
        });
        if !live.clickable && lower != own {
            tray_host::ask_again(&pids(&lower));
        }
        out.push(TrayIcon {
            id: live.id,
            name: apps_enum::tidy_name(&clean_name(&name)).to_string(),
            is_self: lower == own,
            exe: live.exe,
            icon_png,
            is_hidden_overflow: !reg.is_some_and(|r| r.promoted),
            has_menu: live.clickable,
        });
    }

    // Fall back to registry entries (`NotifyIconSettings` / `IconStreams`) for apps started before `tray_host` began listening.
    for e in entries {
        let lower = e.exe.to_ascii_lowercase();
        if covered_exes.contains(&lower) || ABSENT.lock().contains(&lower, now, ABSENT_TTL) {
            continue;
        }
        let name = seen
            .iter()
            .find(|(exe, _)| *exe == lower)
            .map(|(_, n)| n.clone())
            .unwrap_or_else(|| candidates_for(&e.exe, &e.tooltip).into_iter().next().unwrap_or_default());
        let icon_png = tray_host::icon_of(&lower).or_else(|| {
            icon_order(has_own_icon(&lower)).iter().find_map(|source| match source {
                IconSource::Exe => apps_enum::tray_icon_data_url(&e.exe),
                IconSource::Window => window_icon_of(&pids(&lower)),
                IconSource::Snapshot => e.snapshot.as_ref().map(|png| format!("data:image/png;base64,{}", STANDARD.encode(png))),
            })
        });
        let has_menu = tray_host::clickable(&lower);
        if !has_menu && lower != own {
            tray_host::ask_again(&pids(&lower));
        }
        out.push(TrayIcon { id: e.id, name: apps_enum::tidy_name(&clean_name(&name)).to_string(), is_self: lower == own, exe: e.exe, icon_png, is_hidden_overflow: !e.promoted, has_menu });
    }
    // Taskbar-promoted icons first, then alphabetical (stable while apps come and go).
    out.sort_by(|a, b| a.is_hidden_overflow.cmp(&b.is_hidden_overflow).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    out
}

/// Live tray item names. `complete` = the overflow flyout was read too, so an entry missing from
/// `names` really has no icon (otherwise only matches count).
fn reconcile(entries: &[Entry], names: &[String], complete: bool) {
    let now = Instant::now();
    for e in entries {
        let lower = e.exe.to_ascii_lowercase();
        let candidates = candidates_for(&e.exe, &e.tooltip);
        let best = names.iter().map(|n| (match_score(&candidates, n), n)).max_by_key(|(s, _)| *s);
        match best {
            Some((score, name)) if score >= 60 => {
                ABSENT.lock().clear(&lower);
                remember_name(&e.exe, name);
            }
            _ if complete => ABSENT.lock().mark(&lower, now),
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------------------------
// UI Automation (read-only unless the item is already exposed)
// ---------------------------------------------------------------------------------------------

struct Item {
    element: IUIAutomationElement,
    name: String,
    rect: RECT,
}

fn bstr(r: windows::core::Result<windows::core::BSTR>) -> String {
    r.map(|b| b.to_string()).unwrap_or_default()
}

/// Notification icons under a shell window (Start, Search, Task View, Widgets, the clock and Quick
/// Settings are other automation ids and never match).
fn tray_items(uia: &IUIAutomation, hwnd: HWND) -> Vec<Item> {
    let mut items = Vec::new();
    unsafe {
        let Ok(root) = uia.ElementFromHandle(hwnd) else { return items };
        let Ok(cond) = uia.CreateTrueCondition() else { return items };
        let Ok(all) = root.FindAll(TreeScope_Descendants, &cond) else { return items };
        for i in 0..all.Length().unwrap_or(0) {
            let Ok(el) = all.GetElement(i) else { continue };
            if bstr(el.CurrentAutomationId()) == "NotifyItemIcon" {
                let rect = el.CurrentBoundingRectangle().unwrap_or_default();
                items.push(Item { name: bstr(el.CurrentName()), element: el, rect });
            }
        }
    }
    items
}

/// The hidden-icons flyout, when the user has it open (Windows 11 XAML island or Windows 10 overflow window).
fn overflow_window() -> Option<HWND> {
    for class in [w!("TopLevelWindowForOverflowXamlIsland"), w!("NotifyIconOverflowWindow")] {
        if let Ok(hwnd) = unsafe { FindWindowW(class, None) } {
            if unsafe { IsWindowVisible(hwnd) }.as_bool() {
                return Some(hwnd);
            }
        }
    }
    None
}

/// Tray items Windows currently exposes, plus whether the overflow was among them.
fn exposed_items(uia: &IUIAutomation) -> Option<(Vec<Item>, bool)> {
    let tray = super::taskbar::primary()?;
    let mut items: Vec<Item> = if unsafe { IsWindowVisible(tray) }.as_bool() { tray_items(uia, tray) } else { Vec::new() };
    let overflow = overflow_window();
    if let Some(o) = overflow {
        items.extend(tray_items(uia, o));
    }
    items.retain(|i| has_area(i.rect));
    (!items.is_empty()).then_some((items, overflow.is_some()))
}

fn exposed_tray_names() -> Result<Option<(Vec<String>, bool)>, String> {
    let uia: IUIAutomation = unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }.map_err(|e| e.to_string())?;
    Ok(exposed_items(&uia).map(|(items, complete)| (items.into_iter().map(|i| i.name).collect(), complete)))
}

/// Invoke the item if (and only if) Windows already exposes it: no cursor, no reveal.
fn silent_invoke(candidates: &[String]) -> Result<bool, String> {
    let uia: IUIAutomation = unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }.map_err(|e| e.to_string())?;
    let Some((items, _)) = exposed_items(&uia) else { return Ok(false) };
    let Some(item) = items.into_iter().map(|i| (match_score(candidates, &i.name), i)).filter(|(s, _)| *s >= 60).max_by_key(|(s, _)| *s).map(|(_, i)| i)
    else {
        return Ok(false);
    };
    unsafe {
        if let Ok(invoke) = item.element.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) {
            if invoke.Invoke().is_ok() {
                return Ok(true);
            }
        }
        if let Ok(legacy) = item.element.GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(UIA_LegacyIAccessiblePatternId) {
            if legacy.DoDefaultAction().is_ok() {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Run `f` on a fresh COM-MTA thread (UIA objects never leave it).
fn on_uia_thread<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    std::thread::Builder::new()
        .name("lucent-tray-uia".into())
        .spawn(move || {
            let init = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            let out = f();
            if init.is_ok() {
                unsafe { CoUninitialize() };
            }
            out
        })
        .map_err(|e| e.to_string())?
        .join()
        .map_err(|_| "the tray worker crashed".to_string())?
}

// ---------------------------------------------------------------------------------------------
// Application windows
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct ProcWindow {
    hwnd: HWND,
    visible: bool,
    iconic: bool,
    /// Not owned by a visible window, not a tool window, titled: what a user calls "the app's
    /// window" (a hidden owner is the classic trick to keep a window off the taskbar).
    main_like: bool,
    area: i64,
}

/// Top-level windows (visible or not) of these processes. Never includes shell windows: the pids
/// come from the app's executable, and shell executables are never listed.
fn windows_of(pids: &HashSet<u32>) -> Vec<ProcWindow> {
    struct Ctx<'a> {
        pids: &'a HashSet<u32>,
        out: Vec<ProcWindow>,
    }
    unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lparam.0 as *mut Ctx) };
        let pid = apps_enum::window_pid(hwnd);
        if ctx.pids.contains(&pid) {
            unsafe {
                let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
                let owned = GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid() && IsWindowVisible(o).as_bool());
                let mut r = RECT::default();
                let _ = GetWindowRect(hwnd, &mut r);
                ctx.out.push(ProcWindow {
                    hwnd,
                    visible: IsWindowVisible(hwnd).as_bool(),
                    iconic: IsIconic(hwnd).as_bool(),
                    main_like: !owned && ex & WS_EX_TOOLWINDOW.0 == 0 && GetWindowTextLengthW(hwnd) > 0,
                    area: i64::from(r.right - r.left) * i64::from(r.bottom - r.top),
                });
            }
        }
        BOOL(1)
    }
    let mut ctx = Ctx { pids, out: Vec::new() };
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut ctx as *mut Ctx as isize));
    }
    ctx.out
}

fn bring_to_front(w: &ProcWindow) {
    unsafe {
        if !w.visible {
            let _ = ShowWindow(w.hwnd, SW_SHOW);
        }
        if w.iconic || !w.visible {
            let _ = ShowWindow(w.hwnd, SW_RESTORE);
        }
    }
    apps_enum::focus(w.hwnd);
}

/// The largest main-like window, visible ones only or hidden ones only.
fn main_window(windows: &[ProcWindow], visible: bool) -> Option<ProcWindow> {
    windows
        .iter()
        .filter(|w| w.main_like && w.visible == visible)
        .filter(|w| visible || w.area >= 200 * 120)
        // A hidden window must look like a real frame (not a 0x0 message sink).
        .filter(|w| visible || unsafe { GetWindowLongW(w.hwnd, GWL_STYLE) as u32 } & WS_CAPTION.0 != 0)
        .max_by_key(|w| (!w.iconic, w.area))
        .cloned()
}

/// Tray frameworks whose hidden icon host window has a fixed, public callback message, so Lucent can post the
/// same left click the shell would, without the shell (its icon table lives in Explorer's memory, never read).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayHost {
    /// .NET `NotifyIcon` (G-Helper, many vendor utilities): legacy callback `WM_USER + 1024`, lParam = mouse message.
    WinForms,
    /// Hardcodet `TaskbarIcon` (WPF apps): `WM_USER`, lParam = mouse message (icon id 0 in the high word).
    Wpf,
    /// Qt `QSystemTrayIcon`: `WM_APP + 101`, NOTIFYICON_VERSION_4 (lParam = NIN_SELECT | id << 16, wParam = x, y).
    Qt,
    /// Electron `Tray` (O+Connect and other Electron apps): `WM_APP + 1`, wParam = icon id, lParam = mouse message; the
    /// click fires on the button down.
    Electron,
    /// lxn / tailscale `walk` (Tailscale): `WM_USER + 3`, the first message walk allocates for its sink class;
    /// NOTIFYICON_VERSION_4, a left click is NIN_SELECT with the cursor in wParam.
    Walk,
    /// H.NotifyIcon (WinUI / WPF apps such as WhatsApp): `WM_USER`, version 4 (lParam = mouse message, wParam = x, y).
    HNotify,
}

/// The host a hidden, untitled top-level window stands for, from its class name.
pub fn tray_host(class: &str) -> Option<TrayHost> {
    // `.0.` = class style 0, the bare NativeWindow NotifyIcon uses; forms and controls register CS_DBLCLKS (`.8.`, `.b.`).
    if class.starts_with("WindowsForms10.Window.0.app.") {
        Some(TrayHost::WinForms)
    } else if class.starts_with("WPFTaskbarIcon_") {
        Some(TrayHost::Wpf)
    // Qt 6 puts its version in the name: `Qt6112TrayIconMessageWindowClass` (Nextcloud), `Qt6121…` (Telegram).
    } else if class == "QTrayIconMessageWindowClass" || (class.starts_with("Qt") && class.ends_with("TrayIconMessageWindowClass")) {
        Some(TrayHost::Qt)
    } else if class == "Electron_NotifyIconHostWindow" {
        Some(TrayHost::Electron)
    } else if class == "WalkNotifyIconSink" {
        Some(TrayHost::Walk)
    } else if class.starts_with("H.NotifyIcon_") {
        Some(TrayHost::HNotify)
    } else {
        None
    }
}

/// Messages (msg, wParam, lParam) of one left click on that host's icon, cursor at `x`, `y`.
pub fn tray_click_messages(host: TrayHost, x: i32, y: i32) -> Vec<(u32, usize, isize)> {
    const NIN_SELECT: u32 = WM_USER;
    let (down, up) = (WM_LBUTTONDOWN as isize, WM_LBUTTONUP as isize);
    let xy = ((y as u16 as usize) << 16) | x as u16 as usize;
    match host {
        TrayHost::WinForms => vec![(WM_USER + 1024, 0, down), (WM_USER + 1024, 0, up)],
        TrayHost::Wpf => vec![(WM_USER, 0, down), (WM_USER, 0, up)],
        // Version 4 reports a left click as NIN_SELECT only (Qt ignores the raw button messages there).
        TrayHost::Qt => vec![(WM_APP + 101, xy, NIN_SELECT as isize)],
        // shortcut: 3 = the first Tray an Electron app creates (ids start at 2 + 1); an app that rebuilt its icon has a
        // later id, the click is then ignored and open_target falls through to relaunching the exe.
        TrayHost::Electron => vec![(WM_APP + 1, 3, down)],
        TrayHost::Walk => vec![(WM_USER + 3, xy, NIN_SELECT as isize)],
        TrayHost::HNotify => vec![(WM_USER, xy, down), (WM_USER, xy, up)],
    }
}

/// Which host to click when an app owns several: a precise framework window wins over the WinForms class, which
/// also names any bare NativeWindow (O+Connect, an Electron app, carries one from a .NET component).
fn host_rank(host: TrayHost) -> u8 {
    match host {
        TrayHost::WinForms => 0,
        TrayHost::Wpf | TrayHost::Qt | TrayHost::Electron | TrayHost::Walk | TrayHost::HNotify => 1,
    }
}

/// Post a left click to the app's tray icon host, as the shell would: `AllowSetForegroundWindow` first so the app may
/// raise its window, `PostMessageW` only (a hung app never blocks Lucent). False when no known host exists or Windows
/// refused the post (an elevated app: UIPI), and when nothing of the app showed within `CLICK_ANSWER` (wrong host
/// guessed, or an app that opens on double-click only): the caller then tries its next way.
fn post_tray_click(pids: &HashSet<u32>, exe_lower: &str) -> bool {
    struct Ctx<'a> {
        pids: &'a HashSet<u32>,
        found: Option<(HWND, u32, TrayHost)>,
    }
    unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lparam.0 as *mut Ctx) };
        let pid = apps_enum::window_pid(hwnd);
        if ctx.pids.contains(&pid) && unsafe { !IsWindowVisible(hwnd).as_bool() } {
            let mut buf = [0u16; 128];
            let len = unsafe { GetClassNameW(hwnd, &mut buf) }.max(0) as usize;
            // NotifyIcon's window has no title; other untitled-class WinForms windows (timers…) carry one.
            let host = tray_host(&from_wide(&buf[..len])).filter(|h| *h != TrayHost::WinForms || unsafe { GetWindowTextLengthW(hwnd) } == 0);
            if let Some(host) = host.filter(|h| ctx.found.is_none_or(|(_, _, f)| host_rank(*h) > host_rank(f))) {
                ctx.found = Some((hwnd, pid, host));
            }
        }
        BOOL(1)
    }
    let mut ctx = Ctx { pids, found: None };
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut ctx as *mut Ctx as isize));
    }
    let Some((hwnd, pid, host)) = ctx.found else { return false };
    answered(pids, exe_lower, || {
        let mut cursor = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut cursor);
            let _ = AllowSetForegroundWindow(pid);
        }
        tray_click_messages(host, cursor.x, cursor.y)
            .into_iter()
            .all(|(msg, w, l)| unsafe { PostMessageW(Some(hwnd), msg, WPARAM(w), LPARAM(l)) }.is_ok())
    })
}

/// Run `post` (a posted click) and wait for the app to react: a window (panel, menu) of it appears, or its tray icon
/// changes (UniKey switches V / E and shows nothing). PostMessage succeeds whether or not the app does anything.
fn answered(pids: &HashSet<u32>, exe_lower: &str, post: impl FnOnce() -> bool) -> bool {
    const CLICK_ANSWER: Duration = Duration::from_millis(900);
    let shown_before: HashSet<isize> = windows_of(pids).iter().filter(|w| w.visible).map(|w| w.hwnd.0 as isize).collect();
    let fg_before = unsafe { GetForegroundWindow() };
    let icon_before = tray_host::changed_at(exe_lower);
    if !post() {
        return false;
    }
    let start = Instant::now();
    while start.elapsed() < CLICK_ANSWER {
        std::thread::sleep(Duration::from_millis(50));
        let fg = unsafe { GetForegroundWindow() };
        if tray_host::changed_at(exe_lower) != icon_before {
            return true;
        }
        if (fg != fg_before && pids.contains(&apps_enum::window_pid(fg))) || windows_of(pids).iter().any(|w| w.visible && !shown_before.contains(&(w.hwnd.0 as isize))) {
            return true;
        }
    }
    false
}

/// What an action needs to know about its target app.
struct Target {
    exe: String,
    pids: HashSet<u32>,
    candidates: Vec<String>,
}

fn open_target(t: &Target) -> Result<Outcome, String> {
    if t.pids.is_empty() {
        return Err("this app is no longer running".into());
    }
    let windows = windows_of(&t.pids);
    if let Some(w) = main_window(&windows, true) {
        bring_to_front(&w);
        return Ok(Outcome::Focused);
    }
    let candidates = t.candidates.clone();
    if on_uia_thread(move || silent_invoke(&candidates)).unwrap_or(false) {
        return Ok(Outcome::Invoked);
    }
    // The click the user meant: the app's own tray handler opens whatever it opens (G-Helper's panel).
    // Never both ways: two clicks would switch UniKey there and back.
    let lower = t.exe.to_ascii_lowercase();
    let clicked = if tray_host::clickable(&lower) {
        answered(&t.pids, &lower, || tray_host::click(&lower, Click::Left))
    } else {
        post_tray_click(&t.pids, &lower)
    };
    if clicked {
        return Ok(Outcome::Invoked);
    }
    // Many apps open their window on a double click only (Windows Security, CompactGUI, NVIDIA app, Focusrite: #92).
    // The single click was the first half: the second makes it a double click, before any relaunch (which shows
    // « already running » in single-instance apps).
    if tray_host::clickable(&lower) && answered(&t.pids, &lower, || tray_host::click(&lower, Click::Double)) {
        return Ok(Outcome::Invoked);
    }
    // Packaged apps (WindowsApps) cannot be started from their image path.
    let packaged = lower.contains("\\windowsapps\\");
    if !packaged && Path::new(&t.exe).is_file() && apps_enum::shell_open(&t.exe, None).is_ok() {
        return Ok(Outcome::Launched);
    }
    if let Some(w) = main_window(&windows, false) {
        bring_to_front(&w);
        return Ok(Outcome::Shown);
    }
    Err("this app has no window to open".into())
}

fn is_alive(pid: u32) -> bool {
    unsafe {
        match OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            Ok(h) => {
                let alive = WaitForSingleObject(h, 0) == WAIT_TIMEOUT;
                let _ = CloseHandle(h);
                alive
            }
            Err(_) => false,
        }
    }
}

fn quit_target(t: &Target) -> Result<Outcome, String> {
    let own = std::process::id();
    let pids: HashSet<u32> = t.pids.iter().copied().filter(|p| *p != own).collect();
    if pids.is_empty() {
        return Err("this app is no longer running".into());
    }
    for w in windows_of(&pids) {
        unsafe {
            let _ = PostMessageW(Some(w.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
    let start = Instant::now();
    let mut alive: HashSet<u32> = pids.clone();
    while start.elapsed() < QUIT_GRACE {
        alive.retain(|p| is_alive(*p));
        if alive.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let visible = windows_of(&alive).iter().filter(|w| w.visible && w.main_like).count();
    match quit_step(alive.len(), visible) {
        QuitStep::Done => Ok(Outcome::Closed),
        QuitStep::LeaveToUser => Ok(Outcome::StillOpen),
        QuitStep::Terminate => {
            let mut denied = 0;
            for pid in &alive {
                unsafe {
                    match OpenProcess(PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION, false, *pid) {
                        Ok(h) => {
                            if TerminateProcess(h, 0).is_err() {
                                denied += 1;
                            }
                            let _ = CloseHandle(h);
                        }
                        Err(_) => denied += 1,
                    }
                }
            }
            if denied > 0 && denied == alive.len() {
                Err("Windows refused to close this app (it may run as administrator)".into())
            } else {
                Ok(Outcome::Terminated)
            }
        }
    }
}

fn target_by_id(id: &str) -> Result<Target, String> {
    // Check live `tray_host` entries first because apps with multiple tray icons use per-icon live IDs.
    if let Some(live) = tray_host::live_icons().into_iter().find(|l| l.id == id) {
        let lower = live.exe.to_ascii_lowercase();
        return Ok(Target {
            pids: pids_of(&lower).into_iter().collect(),
            candidates: candidates_for(&live.exe, live.tip.as_deref().unwrap_or("")),
            exe: live.exe,
        });
    }
    let e = live_entries().into_iter().find(|e| e.id == id).ok_or_else(|| "this tray app is no longer running".to_string())?;
    let lower = e.exe.to_ascii_lowercase();
    Ok(Target { pids: pids_of(&lower).into_iter().collect(), candidates: candidates_for(&e.exe, &e.tooltip), exe: e.exe })
}

/// Open / Settings / Quit for a tray app. lucent's own entry is refused (the dock opens its
/// Settings modal or runs the restore-and-quit path itself).
pub fn act(id: &str, action: Action) -> Result<Outcome, String> {
    let target = target_by_id(id)?;
    if target.exe.to_ascii_lowercase() == own_exe() || target.pids.contains(&std::process::id()) {
        return Err("lucent's own entry is handled by the dock".into());
    }
    let exe = target.exe.to_ascii_lowercase();
    let clickable = tray_host::clickable_id(id) || tray_host::clickable(&exe);
    match action {
        Action::Open | Action::Settings => open_target(&target),
        Action::Click if !clickable => open_target(&target),
        Action::Click | Action::DoubleClick | Action::Menu => {
            let click = match action {
                Action::Click => Click::Left,
                Action::DoubleClick => Click::Double,
                _ => Click::Right,
            };
            // Route to the exact `(hwnd, uid)` / GUID first when known, then fall back to exe lookup.
            if tray_host::click_by_id(id, click) || tray_host::click(&exe, click) {
                Ok(Outcome::Invoked)
            } else {
                Err("this app does not answer clicks on its icon".into())
            }
        }
        Action::Quit => {
            let out = quit_target(&target);
            *RUNNING.lock() = None;
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_icons_fill_in_what_the_registry_misses() {
        let set = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<HashSet<String>>();
        let listed = set(&[r"c:\a\steam.exe"]);
        let running = set(&[r"c:\a\steam.exe", r"c:\d\app-2\discord.exe", r"c:\windows\explorer.exe"]);
        let live = vec![r"c:\a\steam.exe".into(), r"c:\d\app-2\discord.exe".into(), r"c:\windows\explorer.exe".into(), r"c:\gone\quit.exe".into()];
        assert_eq!(unlisted(&listed, live, &running), vec![r"c:\d\app-2\discord.exe".to_string()]);
    }
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

    #[test]
    fn known_folder_prefixes_are_split() {
        let (guid, rest) = split_known_folder(r"{6D809377-6AF0-444B-8957-A3773F02200E}\AMD\CNext\RadeonSoftware.exe").unwrap();
        assert_eq!(guid, GUID::from_u128(0x6D809377_6AF0_444B_8957_A3773F02200E));
        assert_eq!(rest, r"AMD\CNext\RadeonSoftware.exe");
        assert!(split_known_folder(r"C:\Riot Games\Riot Client\RiotClientServices.exe").is_none());
        assert!(split_known_folder(r"{nope}\x.exe").is_none());
        let expanded = expand_known_folder(r"{6D809377-6AF0-444B-8957-A3773F02200E}\Riot Vanguard\vgtray.exe");
        assert!(expanded.to_ascii_lowercase().ends_with(r"program files\riot vanguard\vgtray.exe"), "{expanded}");
    }

    #[test]
    fn tray_clicks_match_each_framework_callback() {
        assert_eq!(tray_host("WindowsForms10.Window.0.app.0.141b42a_r6_ad1"), Some(TrayHost::WinForms));
        assert_eq!(tray_host("WindowsForms10.Window.8.app.0.141b42a_r6_ad1"), None, "a form, not the NotifyIcon window");
        assert_eq!(tray_host("WPFTaskbarIcon_6f2d0c1e-0000-0000-0000-000000000000"), Some(TrayHost::Wpf));
        assert_eq!(tray_host("QTrayIconMessageWindowClass"), Some(TrayHost::Qt));
        assert_eq!(tray_host("Qt6112TrayIconMessageWindowClass"), Some(TrayHost::Qt), "Qt 6 names carry the version");
        assert_eq!(tray_host("WalkNotifyIconSink"), Some(TrayHost::Walk));
        assert_eq!(tray_host("H.NotifyIcon_63257895-59e9-4611-b803-a41ce832b4c0"), Some(TrayHost::HNotify));
        assert_eq!(tray_host("Electron_NotifyIconHostWindow"), Some(TrayHost::Electron));
        assert!(host_rank(TrayHost::Electron) > host_rank(TrayHost::WinForms));
        assert_eq!(tray_host("Chrome_WidgetWin_1"), None);
        // WinForms: legacy callback, button down then up (MouseClick fires on the up).
        assert_eq!(tray_click_messages(TrayHost::WinForms, 10, 20), vec![(0x800, 0, 0x201), (0x800, 0, 0x202)]);
        assert_eq!(tray_click_messages(TrayHost::Wpf, 10, 20), vec![(0x400, 0, 0x201), (0x400, 0, 0x202)]);
        // Version 4: NIN_SELECT with icon id 0 in the high word, the cursor in wParam (negative x on a left screen).
        assert_eq!(tray_click_messages(TrayHost::Qt, -5, 20), vec![(0x8065, (20 << 16) | 0xFFFB, 0x400)]);
        assert_eq!(tray_click_messages(TrayHost::Electron, 10, 20), vec![(0x8001, 3, 0x201)]);
        assert_eq!(tray_click_messages(TrayHost::Walk, 10, 20), vec![(0x403, (20 << 16) | 10, 0x400)]);
        assert_eq!(tray_click_messages(TrayHost::HNotify, 10, 20), vec![(0x400, (20 << 16) | 10, 0x201), (0x400, (20 << 16) | 10, 0x202)]);
    }

    #[test]
    fn tray_item_names_match_registry_entries() {
        let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(match_score(&names(&["Riot Client"]), "Riot Client"), 100);
        assert_eq!(match_score(&names(&["Discord", "Discord"]), " Discord"), 100);
        assert!(match_score(&names(&["AMD Software", "RadeonSoftware"]), "AMD Software: Adrenalin Edition\nMise à jour disponible") >= 80);
        assert!(match_score(&names(&["Vanguard tray notification.", "vgtray"]), "Riot Vanguard") > 0);
        assert_eq!(match_score(&names(&["Discord"]), "Riot Client"), 0);
        assert_eq!(match_score(&names(&["Discord"]), ""), 0);
    }

    /// One `IconStreams` record: ROT13 path, then the visibility DWORD; the rest stays zero.
    fn stream_record(path: &str, visibility: u32) -> Vec<u8> {
        let mut record = vec![0u8; STREAM_RECORD];
        for (i, unit) in path.encode_utf16().map(rot13).enumerate() {
            record[i * 2..i * 2 + 2].copy_from_slice(&unit.to_le_bytes());
        }
        record[STREAM_PATH..STREAM_PATH + 4].copy_from_slice(&visibility.to_le_bytes());
        record
    }

    #[test]
    fn icon_streams_records_decode() {
        assert_eq!(rot13(u16::from(b'D')), u16::from(b'Q'));
        assert_eq!(rot13(rot13(u16::from(b'x'))), u16::from(b'x'));
        let mut blob = vec![0u8; STREAM_HEADER];
        blob.extend(stream_record(r"C:\Users\me\AppData\Local\Discord\app-1.0\Discord.exe", 2));
        blob.extend(stream_record(r"{6D809377-6AF0-444B-8957-A3773F02200E}\Riot Vanguard\vgtray.exe", 0));
        blob.extend(stream_record("not a path", 2));
        assert_eq!(
            parse_icon_streams(&blob),
            vec![
                (r"C:\Users\me\AppData\Local\Discord\app-1.0\Discord.exe".to_string(), true),
                (r"{6D809377-6AF0-444B-8957-A3773F02200E}\Riot Vanguard\vgtray.exe".to_string(), false),
            ]
        );
        // Another layout (a truncated or newer blob) is ignored, never misread.
        assert!(parse_icon_streams(&blob[..blob.len() - 1]).is_empty());
        assert!(parse_icon_streams(&[]).is_empty());
    }

    #[test]
    fn tooltip_names_are_cleaned() {
        assert_eq!(clean_name("\u{202a}Microsoft 365 \u{202c}\nline two"), "Microsoft 365");
        assert_eq!(clean_name(" Discord "), "Discord");
    }

    #[test]
    fn apps_without_a_live_icon_are_hidden_for_a_while() {
        let mut absent = Absent::default();
        let t0 = Instant::now();
        let ttl = Duration::from_secs(600);
        absent.mark(r"c:\epic\launcher.exe", t0);
        assert!(absent.contains(r"c:\epic\launcher.exe", t0 + Duration::from_secs(5), ttl));
        assert!(!absent.contains(r"c:\epic\launcher.exe", t0 + Duration::from_secs(601), ttl));
        absent.clear(r"c:\epic\launcher.exe");
        assert!(!absent.contains(r"c:\epic\launcher.exe", t0, ttl));
        for i in 0..100 {
            absent.mark(&format!("c:\\x{i}.exe"), t0);
        }
        assert_eq!(absent.0.len(), 64);
    }

    #[test]
    fn quit_terminates_only_background_leftovers() {
        assert_eq!(quit_step(0, 0), QuitStep::Done);
        // A "save changes?" prompt survived WM_CLOSE: never kill the app under the user's eyes.
        assert_eq!(quit_step(1, 1), QuitStep::LeaveToUser);
        assert_eq!(quit_step(3, 0), QuitStep::Terminate);
        assert_eq!(Action::parse("quit"), Some(Action::Quit));
        assert_eq!(Action::parse("open"), Some(Action::Open));
        assert!(Action::parse("right").is_none());
    }

    #[test]
    fn an_exe_without_its_own_icon_shows_the_tray_picture_first() {
        assert_eq!(icon_order(true), [IconSource::Exe, IconSource::Window, IconSource::Snapshot]);
        assert_eq!(icon_order(false), [IconSource::Snapshot, IconSource::Window]);
        let explorer = format!(r"{}\explorer.exe", std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into()));
        assert!(has_own_icon(&explorer.to_ascii_lowercase()));
        // A Rust test binary has no icon resource; a missing file has none either.
        let me = std::env::current_exe().unwrap().to_string_lossy().to_ascii_lowercase();
        assert!(!has_own_icon(&me));
        assert!(!has_own_icon(r"c:\no\such\app.exe"));
    }

    #[test]
    fn shell_entries_are_not_apps() {
        assert!(is_shell_owned(r"c:\windows\explorer.exe"));
        assert!(!is_shell_owned(r"c:\users\me\appdata\local\discord\app-1.0\discord.exe"));
    }

    /// (Shell_TrayWnd visible, overflow flyout open, Win10 overflow visible, cursor).
    fn shell_state() -> (bool, bool, bool, (i32, i32)) {
        unsafe {
            let tray = crate::win32::taskbar::primary().is_some_and(|h| IsWindowVisible(h).as_bool());
            let legacy = FindWindowW(w!("NotifyIconOverflowWindow"), None).is_ok_and(|h| IsWindowVisible(h).as_bool());
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            (tray, overflow_window().is_some(), legacy, (p.x, p.y))
        }
    }

    /// Real enumeration on this machine: silent (the shell UI and cursor are untouched), every
    /// entry is a running non-shell app with a unique id, and a running lucent is listed.
    #[test]
    fn real_tray_enumeration_is_silent_and_includes_lucent() {
        let before = shell_state();
        let icons = list();
        let after = shell_state();
        for t in &icons {
            eprintln!("tray: {} | overflow={} | self={} | icon={} | {}", t.name, t.is_hidden_overflow, t.is_self, t.icon_png.is_some(), t.exe);
        }
        // Listing must never reveal the tray or open an overflow. (The user may open the native
        // flyout or move the mouse, and a running dock may hide the taskbar again meanwhile: only
        // transitions listing could cause are checked.)
        assert!(before.0 || !after.0, "listing showed Shell_TrayWnd");
        assert!(before.1 || !after.1, "listing opened the hidden-icons flyout");
        assert!(before.2 || !after.2, "listing opened the legacy overflow window");
        let procs: HashSet<String> = processes().into_iter().map(|(_, p)| p).collect();
        let mut ids = HashSet::new();
        for t in &icons {
            assert!(ids.insert(t.id.clone()), "duplicate id {}", t.id);
            assert!(procs.contains(&t.exe.to_ascii_lowercase()), "{} is not running", t.exe);
            assert!(!is_shell_owned(&t.exe.to_ascii_lowercase()));
            assert!(!t.name.is_empty(), "{}", t.exe);
        }
        // The dev / release binary is lucent.exe, the bundled app Lucent.exe.
        let is_app = |p: &str| p.ends_with("\\lucent.exe") || p.ends_with("\\lucent.exe");
        if procs.iter().any(|p| is_app(p)) {
            assert!(icons.iter().any(|t| is_app(&t.exe.to_ascii_lowercase())), "a running Lucent must list itself");
        }
        assert!(act("no-such-id", Action::Open).is_err());
    }

    /// Open + Quit on a real throw-away window (a PowerShell WinForms form): the window is focused
    /// and then closed by WM_CLOSE, and neither Shell_TrayWnd nor any overflow window is shown,
    /// nor the cursor moved. Takes focus briefly: `cargo test --lib tray_icons -- --ignored`.
    #[test]
    #[ignore]
    fn open_and_quit_act_on_the_app_never_on_the_shell() {
        let title = format!("lucent-tray-test-{}", std::process::id());
        let script = format!(
            "Add-Type -AssemblyName System.Windows.Forms; $f = New-Object System.Windows.Forms.Form; $f.Text = '{title}'; $f.ShowInTaskbar = $false; [System.Windows.Forms.Application]::Run($f)"
        );
        let child = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-Command", &script])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn powershell");
        // Never leave the form behind, whatever fails below.
        struct Reap(std::process::Child);
        impl Drop for Reap {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let child = Reap(child);
        let pid = child.0.id();
        let pids: HashSet<u32> = [pid].into_iter().collect();
        let start = Instant::now();
        while main_window(&windows_of(&pids), true).is_none() && start.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(main_window(&windows_of(&pids), true).is_some(), "test window never appeared");
        let exe = apps_enum::process_image_path(pid).unwrap_or_default();
        let target = Target { exe, pids: pids.clone(), candidates: vec![title.clone()] };

        let before = shell_state();
        assert_eq!(open_target(&target), Ok(Outcome::Focused));
        let quit = quit_target(&target);
        let after = shell_state();
        assert_eq!(quit, Ok(Outcome::Closed));
        assert_eq!((before.0, before.1, before.2), (after.0, after.1, after.2), "the tray / overflow visibility changed");
        assert!(!after.1 && !after.2, "an overflow window is showing");
        assert_eq!(before.3, after.3, "the cursor moved");
        drop(child);
    }

    #[test]
    fn candidates_prioritize_short_live_tooltips() {
        let short = candidates_for(r"C:\Program Files\App\tool.exe", "Status: Synced");
        assert_eq!(short.first().map(String::as_str), Some("Status: Synced"));
        let long = candidates_for(r"C:\Program Files\App\tool.exe", "This tooltip exceeds thirty-two characters in length");
        assert_ne!(long.first().map(String::as_str), Some("This tooltip exceeds thirty-two characters in length"));
    }
}
