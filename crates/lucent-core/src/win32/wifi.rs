//! « Wi-Fi … » list in the Start menu quick settings: nearby networks through the native WLAN API
//! (wlanapi.dll, Windows Vista+), connect to a network Windows already has a profile for (or an open
//! one), disconnect. A secured network without a saved profile needs its password: the UI sends the user
//! to Windows' own Wi-Fi page instead (Lucent never handles Wi-Fi keys).
//!
//! Windows 11 24H2+ hides SSIDs from desktop apps that lack location access: the list call then fails
//! with ERROR_ACCESS_DENIED and the UI offers the location privacy page.

use serde::Serialize;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::NetworkManagement::WiFi::{
    DOT11_SSID, WLAN_AVAILABLE_NETWORK, WLAN_AVAILABLE_NETWORK_CONNECTED, WLAN_AVAILABLE_NETWORK_HAS_PROFILE, WLAN_AVAILABLE_NETWORK_LIST,
    WLAN_CONNECTION_PARAMETERS, WLAN_INTERFACE_INFO_LIST, WlanCloseHandle, WlanConnect, WlanDisconnect, WlanEnumInterfaces, WlanFreeMemory,
    WlanGetAvailableNetworkList, WlanOpenHandle, WlanScan, wlan_connection_mode_profile, wlan_connection_mode_temporary_profile,
};
use windows::core::{GUID, PCWSTR};

use super::{from_wide, wide};

const ERROR_ACCESS_DENIED: u32 = 5;

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WifiNetwork {
    pub ssid: String,
    /// 0..=100 (Windows' link quality).
    pub signal: u32,
    pub secured: bool,
    pub connected: bool,
    /// Windows has a saved profile: one click connects.
    pub saved: bool,
}

/// One client handle + the first wireless interface; closed on drop.
struct Wlan {
    handle: HANDLE,
    interface: GUID,
}

impl Wlan {
    fn open() -> Result<Wlan, String> {
        unsafe {
            let mut version = 0u32;
            let mut handle = HANDLE::default();
            let code = WlanOpenHandle(2, None, &mut version, &mut handle);
            if code != 0 {
                return Err(format!("the WLAN service is not running ({code})"));
            }
            let mut list: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
            let code = WlanEnumInterfaces(handle, None, &mut list);
            let interface = if code == 0 && !list.is_null() && (*list).dwNumberOfItems > 0 { Some((*list).InterfaceInfo[0].InterfaceGuid) } else { None };
            if !list.is_null() {
                WlanFreeMemory(list as *const _);
            }
            match interface {
                Some(interface) => Ok(Wlan { handle, interface }),
                None => {
                    WlanCloseHandle(handle, None);
                    Err("no Wi-Fi adapter".into())
                }
            }
        }
    }

    fn networks(&self) -> Result<Vec<WLAN_AVAILABLE_NETWORK>, String> {
        unsafe {
            let mut list: *mut WLAN_AVAILABLE_NETWORK_LIST = std::ptr::null_mut();
            let code = WlanGetAvailableNetworkList(self.handle, &self.interface, 0, None, &mut list);
            if code == ERROR_ACCESS_DENIED {
                return Err("location".into());
            }
            if code != 0 || list.is_null() {
                return Err(format!("network list failed ({code})"));
            }
            let n = (*list).dwNumberOfItems as usize;
            let items = std::slice::from_raw_parts((*list).Network.as_ptr(), n).to_vec();
            WlanFreeMemory(list as *const _);
            Ok(items)
        }
    }
}

impl Drop for Wlan {
    fn drop(&mut self) {
        unsafe {
            WlanCloseHandle(self.handle, None);
        }
    }
}

fn ssid_of(n: &WLAN_AVAILABLE_NETWORK) -> String {
    let len = (n.dot11Ssid.uSSIDLength as usize).min(32);
    String::from_utf8_lossy(&n.dot11Ssid.ucSSID[..len]).into_owned()
}

/// One row per SSID (Windows lists a network once per profile plus once bare): the connected / saved
/// entry wins, then the best signal. Hidden networks (empty SSID) are dropped. Connected first, then signal.
pub fn merge(raw: Vec<WifiNetwork>) -> Vec<WifiNetwork> {
    let mut out: Vec<WifiNetwork> = Vec::new();
    for n in raw.into_iter().filter(|n| !n.ssid.is_empty()) {
        match out.iter_mut().find(|o| o.ssid == n.ssid) {
            Some(o) => {
                o.connected |= n.connected;
                o.saved |= n.saved;
                o.signal = o.signal.max(n.signal);
            }
            None => out.push(n),
        }
    }
    out.sort_by(|a, b| b.connected.cmp(&a.connected).then(b.signal.cmp(&a.signal)).then(a.ssid.cmp(&b.ssid)));
    out
}

/// A new adapter scan is due: none yet, or the last one is 20 s old. Windows only refreshes its list on its own
/// schedule, so a menu that never asked showed the connected network alone until Wi-Fi was turned off and on.
pub fn scan_due() -> bool {
    static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let due = last.is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(20));
    if due {
        *last = Some(std::time::Instant::now());
    }
    due
}

/// Nearby networks. `rescan` asks the adapter for a fresh scan (results land a few seconds later; the UI
/// lists again then).
pub fn list(rescan: bool) -> Result<Vec<WifiNetwork>, String> {
    let wlan = Wlan::open()?;
    if rescan {
        unsafe {
            WlanScan(wlan.handle, &wlan.interface, None, None, None);
        }
    }
    let raw = wlan
        .networks()?
        .iter()
        .map(|n| WifiNetwork {
            ssid: ssid_of(n),
            signal: n.wlanSignalQuality.min(100),
            secured: n.bSecurityEnabled.as_bool(),
            connected: n.dwFlags & WLAN_AVAILABLE_NETWORK_CONNECTED != 0,
            saved: n.dwFlags & WLAN_AVAILABLE_NETWORK_HAS_PROFILE != 0,
        })
        .collect();
    Ok(merge(raw))
}

/// XML-escape an SSID for the temporary open-network profile.
fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;")
}

/// Connect: a saved profile by name, or an open network through a temporary (unsaved) profile.
/// Err("password") for a secured network Windows has no profile for.
pub fn connect(ssid: &str) -> Result<(), String> {
    let wlan = Wlan::open()?;
    let all = wlan.networks()?;
    let matching: Vec<&WLAN_AVAILABLE_NETWORK> = all.iter().filter(|n| ssid_of(n) == ssid).collect();
    let first = *matching.first().ok_or("this network is out of range")?;
    let profile = matching.iter().find(|n| n.dwFlags & WLAN_AVAILABLE_NETWORK_HAS_PROFILE != 0).map(|n| from_wide(&n.strProfileName));
    let (mode, text) = match profile {
        Some(name) if !name.is_empty() => (wlan_connection_mode_profile, name),
        _ if !first.bSecurityEnabled.as_bool() => (
            wlan_connection_mode_temporary_profile,
            format!(
                "<?xml version=\"1.0\"?><WLANProfile xmlns=\"http://www.microsoft.com/networking/WLAN/profile/v1\"><name>{0}</name><SSIDConfig><SSID><name>{0}</name></SSID></SSIDConfig><connectionType>ESS</connectionType><connectionMode>manual</connectionMode><MSM><security><authEncryption><authentication>open</authentication><encryption>none</encryption><useOneX>false</useOneX></authEncryption></security></MSM></WLANProfile>",
                xml_escape(ssid)
            ),
        ),
        _ => return Err("password".into()),
    };
    let text = wide(&text);
    let mut dot11: DOT11_SSID = first.dot11Ssid;
    let params = WLAN_CONNECTION_PARAMETERS {
        wlanConnectionMode: mode,
        strProfile: PCWSTR(text.as_ptr()),
        pDot11Ssid: &mut dot11,
        pDesiredBssidList: std::ptr::null_mut(),
        dot11BssType: first.dot11BssType,
        dwFlags: 0,
    };
    let code = unsafe { WlanConnect(wlan.handle, &wlan.interface, &params, None) };
    if code == 0 { Ok(()) } else { Err(format!("Windows refused the connection ({code})")) }
}

pub fn disconnect() -> Result<(), String> {
    let wlan = Wlan::open()?;
    let code = unsafe { WlanDisconnect(wlan.handle, &wlan.interface, None) };
    if code == 0 { Ok(()) } else { Err(format!("disconnect failed ({code})")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(ssid: &str, signal: u32, connected: bool, saved: bool) -> WifiNetwork {
        WifiNetwork { ssid: ssid.into(), signal, secured: true, connected, saved }
    }

    #[test]
    fn duplicate_ssids_merge_and_the_connected_one_leads() {
        let out = merge(vec![n("Cafe", 40, false, false), n("Home", 70, false, true), n("Home", 72, true, false), n("", 99, false, false), n("Cafe", 55, false, false)]);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0], n("Home", 72, true, true));
        assert_eq!(out[1], n("Cafe", 55, false, false));
    }

    #[test]
    fn ssids_are_escaped_in_the_open_profile() {
        assert_eq!(xml_escape("A&B <\"x'>"), "A&amp;B &lt;&quot;x&apos;&gt;");
    }
}
