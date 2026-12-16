//! « Alt+Tab and the Windows key over administrator apps » (`adminKeys`, off by default). Windows never calls the keyboard
//! hook of a normal program while an administrator window is in front, so the key helper (`win_key`) has to run as
//! administrator there.
//!
//! Turning it on asks for administrator rights once (`set`): the elevated copy of this exe (`run_setup`) puts itself in
//! Program Files, where a normal program cannot replace it, and registers a scheduled task that starts that copy with the
//! highest rights of this user. The dock then starts the helper through the task (`start`), with no prompt.
//!
//! The helper takes numbers only and reads or writes no file. Windows drops messages from the dock to it, so the dock talks
//! to it with named events: `ready` (helper -> dock), `ack` and `stop` (dock -> helper).

use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, Ordering};

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, OpenEventW, SYNCHRONIZATION_ACCESS_RIGHTS, SetEvent, WaitForMultipleObjects, WaitForSingleObject};
use windows::core::{BSTR, HSTRING, PCWSTR, w};

use super::win_key::WINKEY_FLAG;

/// `--lucent-admin-keys on | off`, run elevated.
pub const SETUP_FLAG: &str = "--lucent-admin-keys";
const TASK: &str = "Lucent Obsidian Keys";
const EXE: &str = "lucent-obsidian-keys.exe";
/// The copy in Program Files outlives updates of the app: raise this when the helper's arguments, keys or events change,
/// and an older copy is left alone (`outdated`: the normal helper takes over, and a toast offers the update).
/// 2: Win + a digit.
const PROTOCOL: i64 = 2;
/// Beside the copy: its `PROTOCOL` (copies older than 2 have no such file).
const PROTOCOL_FILE: &str = "protocol.txt";
const READY_WAIT_MS: u32 = 4000;

fn event_name(kind: &str, dock_pid: u32) -> HSTRING {
    HSTRING::from(format!("Local\\LucentObsidianKeys-{dock_pid}-{kind}"))
}

/// Dock process: the helper's `ack` event while an elevated helper runs (0: none).
static ACK: AtomicIsize = AtomicIsize::new(0);

pub fn active() -> bool {
    ACK.load(Ordering::SeqCst) != 0
}

/// The UI answered an Alt+Tab key. False when no elevated helper runs.
pub fn ack() -> bool {
    let h = ACK.load(Ordering::SeqCst);
    h != 0 && unsafe { SetEvent(HANDLE(h as *mut core::ffi::c_void)) }.is_ok()
}

/// A running elevated helper; dropping it stops the helper.
pub struct Helper {
    ack: HANDLE,
    stop: HANDLE,
}

impl Drop for Helper {
    fn drop(&mut self) {
        ACK.store(0, Ordering::SeqCst);
        unsafe {
            let _ = SetEvent(self.stop);
            let _ = CloseHandle(self.stop);
            // `ack` stays open: the UI thread may be signalling it right now (one handle per restart of the helper).
            let _ = self.ack;
        }
    }
}

/// A helper is set up, but by a version of Lucent whose helper does not know today's keys.
pub fn outdated() -> bool {
    folder().is_ok_and(|dir| outdated_in(&dir))
}

fn outdated_in(dir: &std::path::Path) -> bool {
    dir.join(EXE).exists() && std::fs::read_to_string(dir.join(PROTOCOL_FILE)).ok().and_then(|s| s.trim().parse().ok()) != Some(PROTOCOL)
}

/// Start the elevated helper (`args` as for `win_key::run_helper`). None: no task, an older copy, or no answer.
pub fn start(args: [i64; 4]) -> Option<Helper> {
    if outdated() {
        return None;
    }
    let pid = std::process::id();
    unsafe {
        let ready = CreateEventW(None, false, false, &event_name("ready", pid)).ok()?;
        let ack = match CreateEventW(None, false, false, &event_name("ack", pid)) {
            Ok(h) => h,
            Err(_) => {
                // Close already-opened kernel event handle on partial creation failure.
                let _ = CloseHandle(ready);
                return None;
            }
        };
        let stop = match CreateEventW(None, true, false, &event_name("stop", pid)) {
            Ok(h) => h,
            Err(_) => {
                // Close both prior kernel event handles on partial creation failure.
                let _ = CloseHandle(ready);
                let _ = CloseHandle(ack);
                return None;
            }
        };
        let _ = windows::Win32::System::Threading::ResetEvent(stop);
        let helper = Helper { ack, stop };
        let line = format!("{} {} {} {} {PROTOCOL}", args[0], args[1], args[2], args[3]);
        let ok = run_task(&line).map_err(|e| super::exit_log(&format!("administrator key helper: {}", e.message()))).is_ok() && WaitForSingleObject(ready, READY_WAIT_MS) == WAIT_OBJECT_0;
        let _ = CloseHandle(ready);
        if !ok {
            return None; // dropped: a helper that comes up late stops at once
        }
        ACK.store(ack.0 as isize, Ordering::SeqCst);
        Some(helper)
    }
}

unsafe fn run_task(args: &str) -> windows::core::Result<()> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};
    use windows::Win32::System::TaskScheduler::{ITaskService, TaskScheduler};
    use windows::Win32::System::Variant::VARIANT;
    unsafe {
        let init = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let run = || {
            let service: ITaskService = CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
            let none = VARIANT::default();
            service.Connect(&none, &none, &none, &none)?;
            service.GetFolder(&BSTR::from("\\"))?.GetTask(&BSTR::from(TASK))?.Run(&VARIANT::from(BSTR::from(args))).map(drop)
        };
        let out = run();
        if init {
            CoUninitialize();
        }
        out
    }
}

/// Helper process, elevated: follow the dock's events. `on_ack` runs for each answer. False: not ours to run (a normal
/// process, another protocol, or no dock waiting).
pub fn attach(dock_pid: u32, protocol: i64, on_ack: impl Fn() + Send + 'static) -> bool {
    const SYNCHRONIZE: SYNCHRONIZATION_ACCESS_RIGHTS = SYNCHRONIZATION_ACCESS_RIGHTS(0x0010_0000);
    const MODIFY: SYNCHRONIZATION_ACCESS_RIGHTS = SYNCHRONIZATION_ACCESS_RIGHTS(0x0002);
    if protocol != PROTOCOL || !super::win_key::elevated_self() {
        return false;
    }
    unsafe {
        let open = |access, kind| OpenEventW(access, false, &event_name(kind, dock_pid));
        let (Ok(ready), Ok(ack), Ok(stop)) = (open(MODIFY, "ready"), open(SYNCHRONIZE, "ack"), open(SYNCHRONIZE, "stop")) else { return false };
        let events = [stop.0 as isize, ack.0 as isize];
        let _ = std::thread::Builder::new().name("lucent-keys-events".into()).spawn(move || {
            let handles = events.map(|h| HANDLE(h as *mut core::ffi::c_void));
            loop {
                match WaitForMultipleObjects(&handles, false, INFINITE).0 {
                    1 => on_ack(),
                    _ => std::process::exit(0),
                }
            }
        });
        SetEvent(ready).is_ok()
    }
}

// ------------------------------------------------------------------ setup

/// Ask Windows for administrator rights and install (`on`) or remove the helper. Blocks until done.
pub fn set(on: bool) -> Result<(), String> {
    use windows::Win32::System::Threading::GetExitCodeProcess;
    use windows::Win32::UI::Shell::{SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    let exe = HSTRING::from(std::env::current_exe().map_err(|e| e.to_string())?.as_path());
    let args = HSTRING::from(format!("{SETUP_FLAG} {}", if on { "on" } else { "off" }));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(exe.as_ptr()),
        lpParameters: PCWSTR(args.as_ptr()),
        ..Default::default()
    };
    unsafe {
        ShellExecuteExW(&mut info).map_err(|e| e.message().to_string())?;
        WaitForSingleObject(info.hProcess, INFINITE);
        let mut code = 1u32;
        let _ = GetExitCodeProcess(info.hProcess, &mut code);
        let _ = CloseHandle(info.hProcess);
        if code == 0 { Ok(()) } else { Err(format!("setup ended with code {code}")) }
    }
}

/// `%ProgramFiles%\Lucent Obsidian Keys`, asked of Windows (the environment variable can be changed by any program).
fn folder() -> Result<PathBuf, String> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, None).map_err(|e| e.message().to_string())?;
        let path = p.to_string();
        CoTaskMemFree(Some(p.0 as *const _));
        Ok(PathBuf::from(path.map_err(|e| e.to_string())?).join(TASK))
    }
}

fn schtasks(args: &[&str]) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
    let mut buf = [0u16; 260];
    let n = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
    let exe = PathBuf::from(String::from_utf16_lossy(&buf[..n.min(buf.len())])).join("schtasks.exe");
    let out = std::process::Command::new(exe).args(args).creation_flags(0x0800_0000).output().map_err(|e| e.to_string())?;
    if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).trim().to_string()) }
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// The task: this user, highest rights, no trigger, no time limit, `$(Arg0)` = the numbers the dock passes.
fn task_xml(user: &str, exe: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <Principals><Principal id="User"><UserId>{}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>HighestAvailable</RunLevel></Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>Parallel</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>4</Priority>
  </Settings>
  <Actions Context="User"><Exec><Command>{}</Command><Arguments>{WINKEY_FLAG} $(Arg0)</Arguments></Exec></Actions>
</Task>"#,
        escape(user),
        escape(exe)
    )
}

/// The elevated copy (`args` = what follows `SETUP_FLAG`). Returns the exit code.
pub fn run_setup(args: &[String]) -> i32 {
    let out = match args.first().map(String::as_str) {
        Some("on") => install(),
        Some("off") => remove(),
        _ => Err("on or off".into()),
    };
    match out {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("lucent-obsidian: administrator key helper: {e}");
            1
        }
    }
}

fn install() -> Result<(), String> {
    let text = |e: std::io::Error| e.to_string();
    let dir = folder()?;
    std::fs::create_dir_all(&dir).map_err(text)?;
    let exe = dir.join(EXE);
    // A copy that still runs cannot be overwritten, only renamed.
    let old = dir.join("old.exe");
    let _ = std::fs::remove_file(&old);
    let _ = std::fs::rename(&exe, &old);
    std::fs::copy(std::env::current_exe().map_err(text)?, &exe).map_err(text)?;
    let _ = std::fs::remove_file(&old);
    let user = format!("{}\\{}", std::env::var("USERDOMAIN").unwrap_or_default(), std::env::var("USERNAME").map_err(|e| e.to_string())?);
    let xml = dir.join("task.xml");
    let bytes: Vec<u8> = std::iter::once(0xFEFF).chain(task_xml(&user, &exe.to_string_lossy()).encode_utf16()).flat_map(u16::to_le_bytes).collect();
    std::fs::write(&xml, bytes).map_err(text)?;
    let made = schtasks(&["/Create", "/F", "/TN", TASK, "/XML", &xml.to_string_lossy()]);
    let _ = std::fs::remove_file(&xml);
    made?;
    std::fs::write(dir.join(PROTOCOL_FILE), PROTOCOL.to_string()).map_err(text)
}

fn remove() -> Result<(), String> {
    let dir = folder()?;
    let task = schtasks(&["/Delete", "/F", "/TN", TASK]);
    // The helper was just told to stop: its file is free a moment later.
    for _ in 0..20 {
        if !dir.exists() || std::fs::remove_dir_all(&dir).is_ok() {
            return task;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    Err(format!("{} is in use", dir.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_task_runs_only_the_helper_and_its_names_are_escaped() {
        let x = task_xml("PC\\Tom & <Ann>", r"C:\Program Files\Lucent Obsidian Keys\lucent-obsidian-keys.exe");
        assert!(x.contains("<UserId>PC\\Tom &amp; &lt;Ann&gt;</UserId>"));
        assert!(x.contains("<Arguments>--lucent-winkey $(Arg0)</Arguments>") && x.contains("HighestAvailable"));
    }

    #[test]
    fn a_helper_from_an_older_lucent_is_outdated() {
        let dir = std::env::temp_dir().join(format!("lucent-keys-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!outdated_in(&dir), "nothing set up");
        std::fs::write(dir.join(EXE), "x").unwrap();
        assert!(outdated_in(&dir), "set up before the version was written down");
        std::fs::write(dir.join(PROTOCOL_FILE), (PROTOCOL - 1).to_string()).unwrap();
        assert!(outdated_in(&dir));
        std::fs::write(dir.join(PROTOCOL_FILE), PROTOCOL.to_string()).unwrap();
        assert!(!outdated_in(&dir));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_normal_process_never_passes_for_the_elevated_helper() {
        assert!(!attach(std::process::id(), PROTOCOL + 1, || {}));
        // No dock made the events.
        assert!(!attach(u32::MAX, PROTOCOL, || {}));
    }
}
