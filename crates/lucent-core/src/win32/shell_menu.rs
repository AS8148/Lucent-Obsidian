//! The shell's own commands for an app: what Windows' taskbar menu runs on Shift + right click.
//!
//! The item is the real thing, not a copy — `IContextMenu` of the app's shell item — so a row runs the shell's own
//! command (« Открыть », « Расположение файла », « Запуск от имени администратора », « Копировать как путь »,
//! « Свойства ») with whatever the machine's shell extensions add. Lucent draws the menu itself, in its own style, and
//! hands the picked verb back to the shell: `verb`, `properties` and `reveal` below.
//!
//! The verbs run on a thread of their own: the shell's calls block while the sheet or the shell itself answers, and the
//! bar keeps drawing.

use std::ffi::c_void;
use std::mem::size_of;

use windows::core::{w, Interface, PCSTR, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    IContextMenu, IContextMenu2, IShellFolder, CMINVOKECOMMANDINFO, CMINVOKECOMMANDINFOEX, CMF_EXTENDEDVERBS, CMF_NORMAL, SHBindToParent, SHObjectProperties,
    SHParseDisplayName, SHOP_FILEPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow, PeekMessageW, RegisterClassW, CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, MSG,
    PM_REMOVE, SW_SHOWNORMAL, WM_INITMENUPOPUP, WNDCLASSW, WS_POPUP,
};

/// Run one verb of the item's shell menu by its canonical name («open», «properties», «copyaspath»), without drawing a
/// menu — the dock's own menu offers those rows in Lucent's style and hands them to the shell this way.
pub fn verb(target: String, verb: &'static str) {
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        run_verb(&target, verb);
        CoUninitialize();
    });
}

/// « Свойства »: the shell's own property sheet, through the API made for it. The sheet is the shell's, not ours —
/// `SHObjectProperties` returns as soon as it is up, and this thread can go.
pub fn properties(target: String) {
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let file = windows::core::HSTRING::from(backslashes(&target));
        let _ = SHObjectProperties(None, SHOP_FILEPATH, PCWSTR(file.as_ptr()), PCWSTR::null());
    });
}

/// `explorer /select,` — what the shell's « Расположение файла » does: the file's folder, with the file selected.
///
/// The command line goes out raw. `Command::arg` re-quotes an argument by the C runtime rules, and `explorer` parses
/// `/select,` itself: a quoted path reached it as `/select,\"C:\…\a b.lnk\"`, which it could not read, and every
/// row opened Documents instead of the file's folder.
pub fn reveal(target: &str) {
    let file = backslashes(target);
    // A packaged app's target is a shell item (`shell:AppsFolder\<AUMID>`), not a file: nothing to show.
    if !std::path::Path::new(&file).exists() {
        return;
    }
    use std::os::windows::process::CommandExt;
    let _ = std::process::Command::new("explorer.exe").raw_arg(select_arg(&file)).spawn();
}

/// The one argument `explorer` gets: `/select,` and the path as a single quoted token, never escaped by Rust.
fn select_arg(file: &str) -> String {
    format!("/select,\"{file}\"")
}

unsafe fn run_verb(target: &str, verb: &str) {
    unsafe {
        let Some(hwnd) = owner() else { return };
        let Some((folder, child)) = item(target) else {
            let _ = DestroyWindow(hwnd);
            return;
        };
        let Some(ctx) = context_menu(&folder, child, hwnd) else {
            let _ = DestroyWindow(hwnd);
            return;
        };
        let Ok(menu) = CreatePopupMenu() else {
            let _ = DestroyWindow(hwnd);
            return;
        };
        // The item's own menu, only to read it: the command to run is the one carrying this verb.
        if ctx.QueryContextMenu(menu, 0, 1, 0x7FFF, CMF_NORMAL | CMF_EXTENDEDVERBS).is_err() {
            let _ = DestroyMenu(menu);
            let _ = DestroyWindow(hwnd);
            return;
        }
        if let Ok(ctx2) = ctx.cast::<IContextMenu2>() {
            let _ = ctx2.HandleMenuMsg(WM_INITMENUPOPUP, WPARAM(menu.0 as usize), LPARAM(0));
        }
        if let Some(ordinal) = (0..0x200u32).find(|&i| verb_at(&ctx, i).as_deref() == Some(verb)) {
            invoke(&ctx, hwnd, ordinal as usize);
        }
        let _ = DestroyMenu(menu);
        let _ = DestroyWindow(hwnd);
    }
}

/// The canonical name of command `ordinal` (`GCS_VERBW`): «open», «properties», «copyaspath», «runas».
unsafe fn verb_at(ctx: &IContextMenu, ordinal: u32) -> Option<String> {
    unsafe {
        // The name comes back as UTF-16 through the byte buffer of `GCS_VERBW`.
        let mut buf = [0u8; 128];
        ctx.GetCommandString(ordinal as usize, 4 /* GCS_VERBW */, None, windows::core::PSTR(buf.as_mut_ptr()), buf.len() as u32).ok()?;
        let wide: Vec<u16> = buf.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&c| c != 0).collect();
        (!wide.is_empty()).then(|| String::from_utf16_lossy(&wide))
    }
}

/// The shell takes backslashes; with forward slashes it answers E_INVALIDARG and nothing would run.
fn backslashes(target: &str) -> String {
    if target.contains('/') && !target.contains("://") {
        target.replace('/', "\\")
    } else {
        target.to_string()
    }
}

/// The shell item of `target`, and the folder that owns it.
unsafe fn item(target: &str) -> Option<(IShellFolder, *const ITEMIDLIST)> {
    unsafe {
        let name = windows::core::HSTRING::from(backslashes(target));
        let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
        SHParseDisplayName(&name, None, &mut pidl, 0, None).ok()?;
        if pidl.is_null() {
            return None;
        }
        let mut child: *mut ITEMIDLIST = std::ptr::null_mut();
        let folder: IShellFolder = SHBindToParent(pidl, Some(&mut child)).ok()?;
        let _ = CoTaskMemFree(Some(pidl as *const c_void));
        (!child.is_null()).then_some((folder, child as *const ITEMIDLIST))
    }
}

unsafe fn context_menu(folder: &IShellFolder, child: *const ITEMIDLIST, owner: HWND) -> Option<IContextMenu> {
    unsafe {
        let ids = [child];
        folder.GetUIObjectOf::<IContextMenu>(owner, &ids, None).ok()
    }
}

/// Run the command the user picked. The ordinal goes in as a `MAKEINTRESOURCE` verb: the low word of a pointer.
unsafe fn invoke(ctx: &IContextMenu, hwnd: HWND, ordinal: usize) {
    unsafe {
        let info = CMINVOKECOMMANDINFOEX {
            cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
            // CMIC_MASK_UNICODE: the shell reads the ordinal from `lpVerbW`, not from `lpVerb`.
            fMask: 0x0000_4000,
            hwnd,
            lpVerb: PCSTR(ordinal as *const u8),
            nShow: SW_SHOWNORMAL.0,
            lpVerbW: PCWSTR(ordinal as *const u16),
            ..Default::default()
        };
        let _ = ctx.InvokeCommand(&info as *const CMINVOKECOMMANDINFOEX as *const CMINVOKECOMMANDINFO);
    }
}

/// A window for the menu to own, and to send its submenu messages to.
unsafe fn owner() -> Option<HWND> {
    unsafe {
        let class = WNDCLASSW { style: CS_HREDRAW | CS_VREDRAW, lpfnWndProc: Some(proc), lpszClassName: w!("lucent.shellmenu"), ..Default::default() };
        RegisterClassW(&class);
        let hwnd = CreateWindowExW(
            Default::default(),
            w!("lucent.shellmenu"),
            w!(""),
            WS_POPUP,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            None,
            None,
            None,
            None,
        )
        .ok()?;
        // The menu runs its own modal loop; this only drains what the owner window was sent before it started.
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, Some(hwnd), 0, 0, PM_REMOVE).as_bool() {}
        Some(hwnd)
    }
}

/// The owner window only exists to be the menu's parent for the shell's calls: it never draws and never handles a
/// message itself.
unsafe extern "system" fn proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, w, l) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_select_argument_is_one_quoted_token() {
        // Exactly what explorer reads: `Command::arg` would hand it `/select,\"C:\…\a b.lnk\"` and it opens Documents.
        assert_eq!(select_arg(r"C:\Program Files\App\a b.lnk"), r#"/select,"C:\Program Files\App\a b.lnk""#);
    }
}
