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
pub mod liner;
pub mod media_smtc;
pub mod hidpp;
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

/// Why lucent is exiting, appended to `<data_dir>\exit.log` (local only, capped at 64 KB):
/// a dock that disappears can then be told apart from a crash, a quit command or a session end.
pub fn exit_log(reason: &str) {
    use std::io::Write;
    let dir = crate::storage::db::data_dir();
    // A fresh install has no folder yet: the first stop must still be written down.
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("exit.log");
    if std::fs::metadata(&path).map(|m| m.len() > 64 * 1024).unwrap_or(false) {
        let _ = std::fs::remove_file(&path);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{} pid={} {}", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"), std::process::id(), reason.replace(|c: char| c.is_control(), " "));
        let _ = f.flush();
    }
}

/// Fatal crash / GPU fault log written synchronously to `<data_dir>\crash.log` (capped at 256 KB).
pub fn crash_log(details: &str) {
    use std::io::Write;
    let dir = crate::storage::db::data_dir();
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("crash.log");
    if std::fs::metadata(&path).map(|m| m.len() > 256 * 1024).unwrap_or(false) {
        let _ = std::fs::remove_file(&path);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
        let _ = writeln!(f, "=== {} pid={} tid={} ===", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"), std::process::id(), tid);
        let _ = writeln!(f, "{details}");
        let _ = f.flush();
        let _ = f.sync_data();
    }
}

fn is_fatal_exception(code: u32) -> bool {
    matches!(
        code,
        0xC000_0005 // EXCEPTION_ACCESS_VIOLATION
        | 0xC000_001D // EXCEPTION_ILLEGAL_INSTRUCTION
        | 0xC000_0094 // EXCEPTION_INT_DIVIDE_BY_ZERO
        | 0xC000_0096 // EXCEPTION_PRIV_INSTRUCTION
        | 0xC000_00FD // EXCEPTION_STACK_OVERFLOW
        | 0xC000_0374 // STATUS_HEAP_CORRUPTION
        | 0xC000_0409 // STATUS_STACK_BUFFER_OVERRUN
    )
}

unsafe fn describe_exception(info: *mut windows::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS) -> Option<(u32, String)> {
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW, GetModuleHandleExW,
    };
    use windows::core::PCWSTR;

    let info = unsafe { info.as_ref()? };
    let rec = unsafe { info.ExceptionRecord.as_ref()? };
    let code = rec.ExceptionCode.0 as u32;
    if !is_fatal_exception(code) {
        return None;
    }
    let addr = rec.ExceptionAddress as usize;
    let mut module = HMODULE::default();
    let loc = unsafe {
        if GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(rec.ExceptionAddress as *const u16),
            &mut module,
        )
        .is_ok()
        {
            let mut buf = [0u16; 512];
            let len = GetModuleFileNameW(Some(module), &mut buf) as usize;
            let path = String::from_utf16_lossy(&buf[..len]);
            let offset = addr.saturating_sub(module.0 as usize);
            format!("{path}+0x{offset:X}")
        } else {
            "<unknown module>".into()
        }
    };
    Some((code, format!("native exception code={code:#010X} addr={addr:#018X} location={loc}")))
}

unsafe extern "system" fn vectored_exception_handler(info: *mut windows::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS) -> i32 {
    static RECORDED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if let Some((_, msg)) = unsafe { describe_exception(info) } {
        if !RECORDED.swap(true, std::sync::atomic::Ordering::SeqCst) {
            crash_log(&msg);
            exit_log(&msg);
            taskbar::restore();
        }
    }
    windows::Win32::System::Diagnostics::Debug::EXCEPTION_CONTINUE_SEARCH
}

unsafe extern "system" fn unhandled_exception_filter(info: *const windows::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS) -> i32 {
    if let Some((_, msg)) = unsafe { describe_exception(info.cast_mut()) } {
        crash_log(&format!("unhandled: {msg}"));
        taskbar::restore();
    }
    windows::Win32::System::Diagnostics::Debug::EXCEPTION_CONTINUE_SEARCH
}

/// Install a last-chance Win32 vectored exception handler and unhandled exception filter that record
/// fatal native faults to `crash.log` and restore the Windows taskbar before WerFault terminates the process.
pub fn install_exception_handler() {
    static INSTALLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if INSTALLED.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    unsafe {
        let _ = windows::Win32::System::Diagnostics::Debug::AddVectoredExceptionHandler(0, Some(vectored_exception_handler));
        windows::Win32::System::Diagnostics::Debug::SetUnhandledExceptionFilter(Some(unhandled_exception_filter));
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
