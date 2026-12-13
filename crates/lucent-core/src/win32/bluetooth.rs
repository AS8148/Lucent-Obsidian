//! « Bluetooth … » list (Start menu quick settings, Quick Toggles flyout): paired Bluetooth Classic and LE devices with
//! their connection state and kind (from their device nodes, instant), then the unpaired ones Windows sees nearby
//! (association-endpoint watcher, a few seconds). A nearby device can be paired from Lucent (`pair`, no-PIN pairing; one that
//! needs a PIN fails and the UI opens Windows' page). Windows has no public API to connect / disconnect a paired
//! device for another app: a click opens Windows' Bluetooth page. Battery: the level Windows' own Bluetooth page shows
//! (`DEVPKEY_Bluetooth_Battery`, undocumented), read off any Bluetooth device node of the same address.

use serde::Serialize;
use windows::Devices::Enumeration::{DeviceInformation, DeviceInformationKind};
use windows_collections::{IIterable, IMapView};
use windows::Foundation::IReference;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::core::{HSTRING, IInspectable, Interface};

/// Unpaired Bluetooth Classic and LE association endpoints (nearby devices).
const NEARBY_AQS: &str = "(System.Devices.Aep.ProtocolId:=\"{e0cbf06c-cd8b-4647-bb8a-263b43f0f974}\" OR System.Devices.Aep.ProtocolId:=\"{bb7bb05e-5972-42b5-94fc-76eaa7084d49}\") AND System.Devices.Aep.IsPaired:=System.StructuredQueryType.Boolean#False";
/// Paired devices' own device nodes (Classic \`BTHENUM\Dev_…\`, LE \`BTHLE\Dev_…\`; their service children are excluded).
/// The association-endpoint query for the same list waited 30 s on a test PC with the radio on.
const PAIRED_AQS: &str = r#"System.Devices.DeviceInstanceId:~<"BTHENUM\DEV_" OR System.Devices.DeviceInstanceId:~<"BTHLE\DEV_""#;
/// DEVPKEY_Bluetooth device-node properties: connected now, and the Classic class of device.
const NODE_CONNECTED: &str = "{83DA6326-97A6-4088-9453-A1923F573B29} 15";
const NODE_COD: &str = "{2BD67D8B-8BEB-48D5-87E0-6CDA3428040A} 10";
const COD_MAJOR: &str = "System.Devices.Aep.Bluetooth.Cod.Major";
/// `DEVPKEY_Bluetooth_Battery` (a byte, 0..100): set by Windows on the device or one of its service nodes.
const NODE_BATTERY: &str = "{104EA319-6EE2-4701-BD47-8DDBF425BBE5} 2";
/// Every Bluetooth node, service children included (Classic hands-free, LE GATT): where the battery lives.
const ALL_BT_AQS: &str = r#"System.Devices.DeviceInstanceId:~<"BTH""#;
const LE_CATEGORY: &str = "System.Devices.Aep.Bluetooth.Le.Appearance.Category";

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BtDevice {
    pub id: String,
    pub name: String,
    /// "audio" | "mouse" | "keyboard" | "phone" | "controller" | "computer" | "other".
    pub kind: &'static str,
    pub connected: bool,
    /// false = seen nearby, not paired yet.
    pub paired: bool,
    /// Charge 0..100 when Windows knows it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub battery: Option<u8>,
}

/// The Bluetooth address in a device instance id (`BTHLE\DEV_A0B1C2D3E4F5`, `…&0&A0B1C2D3E4F5_C00000000`): the last
/// run of exactly 12 hex digits that is not the Bluetooth base UUID's tail.
pub fn address(id: &str) -> Option<String> {
    let mut found = None;
    for run in id.split(|c: char| !c.is_ascii_hexdigit()) {
        if run.len() == 12 && !run.eq_ignore_ascii_case("00805f9b34fb") {
            found = Some(run.to_ascii_uppercase());
        }
    }
    found
}

/// Bluetooth Classic major device class (Cod bits 8..12) + LE appearance category -> icon kind; the
/// name separates keyboards / mice / gamepads, which share the peripheral class.
pub fn kind_of(cod_major: Option<u16>, le_category: Option<u16>, name: &str) -> &'static str {
    let lower = name.to_lowercase();
    let named = |words: &[&str]| words.iter().any(|w| lower.contains(w));
    match (cod_major, le_category) {
        (Some(4), _) => "audio",
        (Some(2), _) => "phone",
        (Some(1), _) => "computer",
        (Some(5), _) if named(&["keyboard", "clavier", "keys"]) => "keyboard",
        (Some(5), _) if named(&["controller", "gamepad", "manette", "xbox", "dualsense", "dualshock", "joy"]) => "controller",
        (Some(5), _) => "mouse",
        // LE appearance categories (Bluetooth Assigned Numbers): 15 HID, 1 phone, 2 computer, 33 audio sink, 37 earbud…
        (_, Some(15)) if named(&["keyboard", "clavier", "keys"]) => "keyboard",
        (_, Some(15)) if named(&["controller", "gamepad", "manette", "xbox"]) => "controller",
        (_, Some(15)) => "mouse",
        (_, Some(1)) => "phone",
        (_, Some(2)) => "computer",
        (_, Some(33..=37)) => "audio",
        _ if named(&["buds", "airpods", "headphone", "headset", "casque", "speaker", "enceinte", "earbuds", "wh-", "wf-"]) => "audio",
        _ if named(&["controller", "gamepad", "manette", "xbox", "dualsense"]) => "controller",
        _ => "other",
    }
}

fn prop<T: windows::core::RuntimeType + 'static>(map: &IMapView<HSTRING, IInspectable>, key: &str) -> Option<T> {
    let value = map.Lookup(&HSTRING::from(key)).ok()?;
    value.cast::<IReference<T>>().ok()?.Value().ok()
}

fn keys(keys: &[&str]) -> IIterable<HSTRING> {
    IIterable::<HSTRING>::from(keys.iter().map(|k| HSTRING::from(*k)).collect::<Vec<_>>())
}

/// Connected first, then by name; the same device is often listed twice (Classic + LE): one row per name, the
/// connected one, else the one whose kind is known.
fn tidy(mut out: Vec<BtDevice>) -> Vec<BtDevice> {
    out.sort_by(|a, b| {
        b.connected.cmp(&a.connected).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())).then((a.kind == "other").cmp(&(b.kind == "other")))
    });
    out.dedup_by(|b, a| a.name.eq_ignore_ascii_case(&b.name));
    out
}

pub(crate) fn with_com<T>(f: impl FnOnce() -> windows::core::Result<T>) -> Result<T, String> {
    let init = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    let out = f().map_err(|e| e.message().to_string());
    if init {
        unsafe { CoUninitialize() };
    }
    out
}

/// Paired devices, from their device nodes (milliseconds, radio on or off).
pub fn devices() -> Result<Vec<BtDevice>, String> {
    with_com(|| {
        let found = DeviceInformation::FindAllAsyncWithKindAqsFilterAndAdditionalProperties(&HSTRING::from(PAIRED_AQS), &keys(&[NODE_CONNECTED, NODE_COD]), DeviceInformationKind::Device)?.join()?;
        let mut out = Vec::new();
        for info in found {
            let name = info.Name()?.to_string();
            if name.is_empty() {
                continue;
            }
            let map = info.Properties()?;
            let connected = prop::<bool>(&map, NODE_CONNECTED).unwrap_or(false);
            // Class of device: major class in bits 8..12 (LE nodes carry none: the name decides).
            let major = prop::<u32>(&map, NODE_COD).map(|cod| ((cod >> 8) & 0x1f) as u16);
            out.push(BtDevice { id: info.Id()?.to_string(), kind: kind_of(major, None, &name), name, connected, paired: true, battery: None });
        }
        // Battery levels by address, from whichever node of the device carries one.
        if out.iter().any(|d| d.connected) {
            let nodes = DeviceInformation::FindAllAsyncWithKindAqsFilterAndAdditionalProperties(&HSTRING::from(ALL_BT_AQS), &keys(&[NODE_BATTERY]), DeviceInformationKind::Device)?.join()?;
            let mut levels = std::collections::HashMap::new();
            for info in nodes {
                if let (Some(a), Some(b)) = (address(&info.Id()?.to_string()), prop::<u8>(&info.Properties()?, NODE_BATTERY)) {
                    levels.insert(a, b.min(100));
                }
            }
            for d in &mut out {
                d.battery = address(&d.id).and_then(|a| levels.get(&a).copied());
            }
        }
        Ok(tidy(out))
    })
}

/// Charge of connected devices Windows shows none for, asked of the device itself: the standard GATT Battery Service
/// (most Bluetooth LE mice, keyboards, pads, earbuds). `(address, percent)`.
fn gatt_level(address: &str) -> windows::core::Result<u8> {
    use windows::Devices::Bluetooth::GenericAttributeProfile::{GattCharacteristicUuids, GattServiceUuids};
    use windows::Devices::Bluetooth::{BluetoothCacheMode, BluetoothLEDevice};
    use windows::Storage::Streams::DataReader;
    let none = || windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL);
    let addr = u64::from_str_radix(address, 16).map_err(|_| none())?;
    let device = BluetoothLEDevice::FromBluetoothAddressAsync(addr)?.join()?;
    let service = device.GetGattServicesForUuidAsync(GattServiceUuids::Battery()?)?.join()?.Services()?.into_iter().next().ok_or_else(none)?;
    let level = (|| {
        let c = service.GetCharacteristicsForUuidAsync(GattCharacteristicUuids::BatteryLevel()?)?.join()?.Characteristics()?.into_iter().next().ok_or_else(none)?;
        DataReader::FromBuffer(&c.ReadValueWithCacheModeAsync(BluetoothCacheMode::Uncached)?.join()?.Value()?)?.ReadByte()
    })();
    // Closed at once: a held service keeps the device's radio link up.
    let _ = service.Close();
    let _ = device.Close();
    level.map(|b| b.min(100))
}

/// The connected devices, with every charge that can be had. A device that answers nothing never holds the caller: the
/// readings are waited for 5 s, and no second round starts while one is stuck.
pub fn connected_with_battery() -> Vec<BtDevice> {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, Ordering};
    static BUSY: AtomicBool = AtomicBool::new(false);
    static LAST: std::sync::Mutex<Option<HashMap<String, u8>>> = std::sync::Mutex::new(None);
    let mut out: Vec<BtDevice> = devices().unwrap_or_default().into_iter().filter(|d| d.connected).collect();
    let ask: Vec<String> = out.iter().filter(|d| d.battery.is_none()).filter_map(|d| address(&d.id)).collect();
    if !ask.is_empty() && !BUSY.swap(true, Ordering::SeqCst) {
        let (tx, rx) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new().name("lucent-bt-battery".into()).spawn(move || {
            let _ = with_com(|| {
                let read: HashMap<String, u8> = ask.into_iter().filter_map(|a| gatt_level(&a).ok().map(|b| (a, b))).collect();
                *LAST.lock().unwrap_or_else(|e| e.into_inner()) = Some(read);
                Ok(())
            });
            BUSY.store(false, Ordering::SeqCst);
            let _ = tx.send(());
        });
        if spawned.is_err() {
            BUSY.store(false, Ordering::SeqCst);
        }
        let _ = rx.recv_timeout(std::time::Duration::from_secs(5));
    }
    if let Some(levels) = LAST.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        for d in out.iter_mut().filter(|d| d.battery.is_none()) {
            d.battery = address(&d.id).and_then(|a| levels.get(&a).copied());
        }
    }
    out
}

/// Wireless XInput pads (Xbox, and third-party pads on their own 2.4 GHz dongle such as GameSir, which report an
/// "unknown" battery type): Windows only tells empty / low / medium / full.
pub fn xbox_pads() -> Vec<u8> {
    use windows::Win32::UI::Input::XboxController::{BATTERY_DEVTYPE_GAMEPAD, BATTERY_TYPE_DISCONNECTED, BATTERY_TYPE_WIRED, XINPUT_BATTERY_INFORMATION, XInputGetBatteryInformation};
    (0..4)
        .filter_map(|i| {
            let mut b = XINPUT_BATTERY_INFORMATION::default();
            let ok = unsafe { XInputGetBatteryInformation(i, BATTERY_DEVTYPE_GAMEPAD, &mut b) } == 0;
            (ok && b.BatteryType != BATTERY_TYPE_DISCONNECTED && b.BatteryType != BATTERY_TYPE_WIRED).then(|| [5, 35, 70, 100][b.BatteryLevel.0.min(3) as usize])
        })
        .collect()
}

/// How long a nearby scan listens at most. A `FindAll` over the same query waits for the whole Bluetooth inquiry
/// and never returned on a test PC (60 s+): a watcher collects what shows up in this window instead.
const NEARBY_SCAN: std::time::Duration = std::time::Duration::from_secs(6);

/// Unpaired devices seen nearby within `NEARBY_SCAN` (sooner if Windows ends its enumeration first).
pub fn nearby() -> Result<Vec<BtDevice>, String> {
    use std::sync::{Arc, Mutex, mpsc};
    use windows::Devices::Enumeration::DeviceWatcher;
    use windows::Foundation::TypedEventHandler;
    with_com(|| {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let watcher = DeviceInformation::CreateWatcherWithKindAqsFilterAndAdditionalProperties(&HSTRING::from(NEARBY_AQS), &keys(&[COD_MAJOR, LE_CATEGORY]), DeviceInformationKind::AssociationEndpoint)?;
        let sink = seen.clone();
        watcher.Added(&TypedEventHandler::<DeviceWatcher, DeviceInformation>::new(move |_, info| {
            let Some(info) = info.as_ref() else { return Ok(()) };
            let name = info.Name()?.to_string();
            if !name.is_empty() {
                let map = info.Properties()?;
                let kind = kind_of(prop::<u16>(&map, COD_MAJOR), prop::<u16>(&map, LE_CATEGORY), &name);
                sink.lock().unwrap_or_else(|e| e.into_inner()).push(BtDevice { id: info.Id()?.to_string(), name, kind, connected: false, paired: false, battery: None });
            }
            Ok(())
        }))?;
        let (done, wait) = mpsc::channel();
        watcher.EnumerationCompleted(&TypedEventHandler::<DeviceWatcher, IInspectable>::new(move |_, _| {
            let _ = done.send(());
            Ok(())
        }))?;
        watcher.Start()?;
        let _ = wait.recv_timeout(NEARBY_SCAN);
        let _ = watcher.Stop();
        let out = std::mem::take(&mut *seen.lock().unwrap_or_else(|e| e.into_inner()));
        Ok(tidy(out))
    })
}

/// Pairs a nearby device (no-PIN pairing). `Err("pin")` when it needs a PIN or a confirmation Lucent cannot show:
/// the UI then opens Windows' Bluetooth page.
pub fn pair(id: &str) -> Result<(), String> {
    use windows::Devices::Enumeration::DevicePairingResultStatus as S;
    let status = with_com(|| DeviceInformation::CreateFromIdAsync(&HSTRING::from(id))?.join()?.Pairing()?.PairAsync()?.join()?.Status())?;
    match status {
        S::Paired | S::AlreadyPaired => Ok(()),
        S::AuthenticationFailure | S::AuthenticationNotAllowed | S::RejectedByHandler | S::PairingCanceled | S::NoSupportedProfiles => Err("pin".into()),
        other => Err(format!("pairing failed ({})", other.0)),
    }
}

#[cfg(test)]
mod tests {
    use super::{address, kind_of};

    #[test]
    fn the_address_is_read_from_any_node_id() {
        assert_eq!(address(r"BTHLE\DEV_A0B1C2D3E4F5\7&1A2B3C4D&0&A0B1C2D3E4F5").as_deref(), Some("A0B1C2D3E4F5"));
        assert_eq!(address(r"BTHENUM\{0000111e-0000-1000-8000-00805f9b34fb}_LOCALMFG&0002\7&2B&0&a0b1c2d3e4f5_C00000000").as_deref(), Some("A0B1C2D3E4F5"));
        assert_eq!(address(r"USB\VID_046D&PID_C539"), None);
    }

    /// Live: paired devices with the battery Windows shows.
    #[test]
    #[ignore]
    fn live_batteries() {
        println!("xbox pads: {:?}", super::xbox_pads());
        let t = std::time::Instant::now();
        let all = super::connected_with_battery();
        println!("{} connected in {:?}", all.len(), t.elapsed());
        for d in all {
            println!("{:<32} {:<10} connected={} battery={:?}  {}", d.name, d.kind, d.connected, d.battery, d.id);
        }
    }

    #[test]
    fn device_classes_map_to_icons() {
        assert_eq!(kind_of(Some(4), None, "WH-1000XM4"), "audio");
        assert_eq!(kind_of(Some(5), None, "MX Keys"), "keyboard");
        assert_eq!(kind_of(Some(5), None, "MX Master 3"), "mouse");
        assert_eq!(kind_of(Some(5), None, "Xbox Wireless Controller"), "controller");
        assert_eq!(kind_of(Some(2), None, "Pixel 8"), "phone");
        assert_eq!(kind_of(None, Some(15), "Logi POP Keys"), "keyboard");
        assert_eq!(kind_of(None, Some(15), "Pebble M350"), "mouse");
        assert_eq!(kind_of(None, None, "Galaxy Buds2"), "audio");
        assert_eq!(kind_of(None, None, "Thermostat"), "other");
    }

    /// Live: the nearby scan ends on its own (it used to hang) and lists only unpaired devices.
    #[test]
    #[ignore]
    fn nearby_scan_returns_in_time() {
        let t = std::time::Instant::now();
        let found = super::nearby().expect("scan");
        assert!(t.elapsed() < super::NEARBY_SCAN + std::time::Duration::from_secs(3));
        assert!(found.iter().all(|d| !d.paired));
        println!("{} nearby in {:?}: {:?}", found.len(), t.elapsed(), found.iter().map(|d| &d.name).collect::<Vec<_>>());
        let t = std::time::Instant::now();
        let paired = super::devices().expect("paired");
        println!("{} paired in {:?}", paired.len(), t.elapsed());
        assert!(paired.iter().all(|d| d.paired) && t.elapsed() < std::time::Duration::from_secs(2));
    }
}
