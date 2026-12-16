//! Win32 modules with no UI-toolkit dependency, plus the helpers every module uses: everything both docks share,
//! including the taskbar engine (`taskbar`, `appbar`, `sentinel`, `guardian`), the dock rules (`dock`), the genie and
//! the window previews. Tauri-only glue (window manager, tray, webview hooks) stays in src-tauri, which re-exports these.

pub mod app_search;
pub mod file_drag;
pub mod file_search;
pub mod games;
pub mod appbar;
pub mod apps_enum;
pub mod audio;
pub mod bluetooth;
pub mod brightness;
pub mod clipboard;
pub mod color_mode;
pub mod desktop_icons;
pub mod desktops;
pub mod dock;
pub mod dpapi;
pub mod genie;
pub mod genie_funnel;
pub mod guardian;
pub mod hdr;
pub mod liner;
pub mod media_smtc;
pub mod hidpp;
pub mod jump_list;
pub mod meter;
pub mod microphone;
pub mod notify;
pub mod os;
pub mod power;
pub mod recent;
pub mod screen_time;
pub mod sentinel;
pub mod taskbar;
pub mod telemetry;
pub mod tray_icons;
pub mod uninstall;
pub mod usb;
pub mod wifi;
pub mod admin_keys;
pub mod notifications;
pub mod tray_host;
pub mod win_key;
pub mod working_set;
pub mod window_previews;

/// The app's working-set trimmer (src-tauri's `memory::request_trim`, which knows when its dock is busy). The native
/// app sets none: it has no WebView children to trim.
static TRIM: std::sync::OnceLock<fn(std::time::Duration)> = std::sync::OnceLock::new();

pub fn set_trim_hook(hook: fn(std::time::Duration)) {
    let _ = TRIM.set(hook);
}

/// Ask for a working-set trim after `delay` (no-op without a hook).
pub fn request_trim(delay: std::time::Duration) {
    if let Some(hook) = TRIM.get() {
        hook(delay);
    }
}

/// Why lucent is exiting, appended to `%APPDATA%\lucent\exit.log` (local only, capped at 64 KB):
/// a dock that disappears can then be told apart from a crash, a quit command or a session end.
pub fn exit_log(reason: &str) {
    use std::io::Write;
    let Some(dir) = std::env::var_os("APPDATA").map(|a| std::path::PathBuf::from(a).join("lucent")) else { return };
    // A fresh install has no folder yet: the first stop must still be written down.
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("exit.log");
    if std::fs::metadata(&path).map(|m| m.len() > 64 * 1024).unwrap_or(false) {
        let _ = std::fs::remove_file(&path);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{} pid={} {}", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"), std::process::id(), reason.replace(|c: char| c.is_control(), " "));
    }
}

/// UTF-16, NUL-terminated.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Decode a NUL-terminated (or full) UTF-16 buffer.
pub fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// Last foreground window that does not belong to lucent (written by the sentinel's foreground hook).
static LAST_EXTERNAL_FOREGROUND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

pub fn last_external_foreground() -> isize {
    LAST_EXTERNAL_FOREGROUND.load(std::sync::atomic::Ordering::SeqCst)
}

pub fn set_last_external_foreground(hwnd: isize) {
    LAST_EXTERNAL_FOREGROUND.store(hwnd, std::sync::atomic::Ordering::SeqCst);
}
