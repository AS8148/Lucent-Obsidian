//! « Bureaux » (virtual desktops) tile: how many desktops exist, which one is current and their names,
//! read from Explorer's own registry state (no undocumented COM interface: those change GUIDs with every
//! Windows build). Switching and creating use the documented shortcuts (Ctrl+Win+←/→, Ctrl+Win+D) through
//! `SendInput`, so Windows plays its own transition. Windows has no public API to move another app's
//! window to another desktop, so the tile opens Windows' Task View (Win+Tab), where windows are dragged across.

use serde::Serialize;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RRF_RT_REG_SZ, RegGetValueW};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_D, VK_LCONTROL,
    VK_LEFT, VK_LWIN, VK_RIGHT, VK_TAB,
};
use windows::core::PCWSTR;

use super::{from_wide, wide};

const ROOT: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\VirtualDesktops";

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Desktops {
    /// One entry per desktop, in Task View order: the user's name, or "" (the UI says « Bureau n »).
    pub names: Vec<String>,
    pub current: usize,
}

fn reg_binary(subkey: &str, value: &str) -> Option<Vec<u8>> {
    let (k, v) = (wide(subkey), wide(value));
    let mut size = 0u32;
    unsafe {
        RegGetValueW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), PCWSTR(v.as_ptr()), RRF_RT_REG_BINARY, None, None, Some(&mut size)).ok().ok()?;
        let mut buf = vec![0u8; size as usize];
        RegGetValueW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), PCWSTR(v.as_ptr()), RRF_RT_REG_BINARY, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut size)).ok().ok()?;
        buf.truncate(size as usize);
        Some(buf)
    }
}

fn reg_string(subkey: &str, value: &str) -> Option<String> {
    let (k, v) = (wide(subkey), wide(value));
    let mut buf = vec![0u16; 260];
    let mut size = (buf.len() * 2) as u32;
    unsafe { RegGetValueW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), PCWSTR(v.as_ptr()), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut size)) }.ok().ok()?;
    Some(from_wide(&buf))
}

/// A GUID stored as its 16 in-memory bytes -> `{XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX}` (registry key form).
pub fn guid_key(b: &[u8]) -> String {
    format!(
        "{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
        u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        u16::from_le_bytes([b[4], b[5]]),
        u16::from_le_bytes([b[6], b[7]]),
        b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

/// Index of `current` in the packed id list (0 when unknown, e.g. a single desktop never split).
pub fn current_index(ids: &[u8], current: Option<&[u8]>) -> usize {
    current.and_then(|c| ids.chunks_exact(16).position(|id| id == c)).unwrap_or(0)
}

pub fn list() -> Desktops {
    let ids = reg_binary(ROOT, "VirtualDesktopIDs").unwrap_or_default();
    // Windows 11 keeps the current desktop next to the list; Windows 10 under the logon session.
    let current = reg_binary(ROOT, "CurrentVirtualDesktop").or_else(|| {
        let mut session = 0u32;
        unsafe { ProcessIdToSessionId(std::process::id(), &mut session) }.ok()?;
        reg_binary(&format!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\SessionInfo\\{session}\\VirtualDesktops"), "CurrentVirtualDesktop")
    });
    let names: Vec<String> = ids.chunks_exact(16).map(|id| reg_string(&format!("{ROOT}\\Desktops\\{}", guid_key(id)), "Name").unwrap_or_default()).collect();
    if names.is_empty() {
        return Desktops { names: vec![String::new()], current: 0 };
    }
    Desktops { current: current_index(&ids, current.as_deref()), names }
}

fn key(vk: VIRTUAL_KEY, up: bool) -> INPUT {
    let mut flags = if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) };
    if vk == VK_LEFT || vk == VK_RIGHT || vk == VK_LWIN {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: 0 } } }
}

/// Ctrl+Win held, `keys` tapped one by one (Windows animates each switch), then released.
fn chord(keys: &[VIRTUAL_KEY]) -> Result<(), String> {
    held(&[VK_LCONTROL, VK_LWIN], keys)
}

/// Windows' Task View (Win+Tab): every window of every desktop, dragged from one desktop to another there.
pub fn task_view() -> Result<(), String> {
    held(&[VK_LWIN], &[VK_TAB])
}

/// Tap `keys` one after the other while `modifiers` are held.
fn held(modifiers: &[VIRTUAL_KEY], keys: &[VIRTUAL_KEY]) -> Result<(), String> {
    let send = |inputs: &[INPUT]| unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) } as usize == inputs.len();
    if !send(&modifiers.iter().map(|&k| key(k, false)).collect::<Vec<_>>()) {
        return Err("Windows blocked the shortcut".into());
    }
    let mut ok = true;
    for &k in keys {
        ok &= send(&[key(k, false), key(k, true)]);
        std::thread::sleep(std::time::Duration::from_millis(70));
    }
    // Always release the modifiers, even after a refused tap.
    ok &= send(&modifiers.iter().rev().map(|&k| key(k, true)).collect::<Vec<_>>());
    if ok { Ok(()) } else { Err("Windows blocked the shortcut".into()) }
}

/// Go to desktop `index` (0-based) from the current one.
pub fn switch_to(index: usize) -> Result<Desktops, String> {
    let now = list();
    if index >= now.names.len() {
        return Err("this desktop no longer exists".into());
    }
    let steps = index as isize - now.current as isize;
    if steps != 0 {
        let arrow = if steps > 0 { VK_RIGHT } else { VK_LEFT };
        chord(&vec![arrow; steps.unsigned_abs()])?;
    }
    Ok(Desktops { current: index, names: now.names })
}

/// Previous (-1) / next (+1) desktop, clamped at the ends like Windows.
pub fn step(delta: i32) -> Result<Desktops, String> {
    let now = list();
    let target = (now.current as i64 + delta.signum() as i64).clamp(0, now.names.len() as i64 - 1) as usize;
    switch_to(target)
}

/// A new desktop (Windows switches to it).
pub fn create() -> Result<(), String> {
    chord(&[VK_D])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guids_format_like_their_registry_keys() {
        let bytes = [0x78, 0x56, 0x34, 0x12, 0xbc, 0x9a, 0xf0, 0xde, 1, 2, 3, 4, 5, 6, 7, 8];
        assert_eq!(guid_key(&bytes), "{12345678-9ABC-DEF0-0102-030405060708}");
    }

    #[test]
    fn the_current_desktop_is_found_in_the_list() {
        let ids: Vec<u8> = (0..48).collect();
        assert_eq!(current_index(&ids, Some(&ids[16..32])), 1);
        assert_eq!(current_index(&ids, Some(&ids[32..48])), 2);
        assert_eq!(current_index(&ids, Some(&[9u8; 16])), 0);
        assert_eq!(current_index(&ids, None), 0);
    }
}
