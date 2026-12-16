//! Per-monitor Windows HDR (Advanced Color) and SDR white level query via DisplayConfig.
//!
//! Used by the native dock renderer to opt into an `Rgba16Float` scRGB DirectComposition swapchain on
//! HDR-enabled monitors so liquid-glass specular highlights can gleam above SDR white (`> 1.0`) while
//! matching every SDR window's white point (`SDRWhiteLevel / 1000.0`, where `1.0 = 80 nits`).

use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO, DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_HEADER,
    DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
    DISPLAYCONFIG_SDR_WHITE_LEVEL, DISPLAYCONFIG_SOURCE_DEVICE_NAME, DisplayConfigGetDeviceInfo,
    GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig,
};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, HMONITOR, MONITORINFOEXW};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HdrInfo {
    /// True when Windows HDR ("Use HDR") is active on this monitor (excluding SDR Auto Color Management).
    pub enabled: bool,
    /// SDR white level in scRGB linear units (`1.0` = 80 nits, e.g. `2.5` = 200 nits).
    pub sdr_white_scale: f32,
}

impl Default for HdrInfo {
    fn default() -> Self {
        Self { enabled: false, sdr_white_scale: 1.0 }
    }
}

/// Query whether Windows HDR is currently active on `hmonitor`, and its SDR content brightness scale.
pub fn monitor_hdr(hmonitor: isize) -> HdrInfo {
    if hmonitor == 0 {
        return HdrInfo::default();
    }
    let mut mi = MONITORINFOEXW::default();
    mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    if !unsafe { GetMonitorInfoW(HMONITOR(hmonitor as *mut core::ffi::c_void), (&raw mut mi).cast()) }.as_bool() {
        return HdrInfo::default();
    }

    let mut path_count = 0u32;
    let mut mode_count = 0u32;
    if unsafe { GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count) } != ERROR_SUCCESS || path_count == 0 {
        return HdrInfo::default();
    }
    let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
    let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
    if unsafe { QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut path_count, paths.as_mut_ptr(), &mut mode_count, modes.as_mut_ptr(), None) } != ERROR_SUCCESS {
        return HdrInfo::default();
    }

    for path in &paths[..path_count as usize] {
        let mut src_name = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                size: std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                adapterId: path.sourceInfo.adapterId,
                id: path.sourceInfo.id,
            },
            ..Default::default()
        };
        if unsafe { DisplayConfigGetDeviceInfo(&mut src_name.header) } != 0 {
            continue;
        }
        if src_name.viewGdiDeviceName != mi.szDevice {
            continue;
        }

        let mut color_info = DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
                size: std::mem::size_of::<DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO>() as u32,
                adapterId: path.targetInfo.adapterId,
                id: path.targetInfo.id,
            },
            ..Default::default()
        };
        if unsafe { DisplayConfigGetDeviceInfo(&mut color_info.header) } != 0 {
            return HdrInfo::default();
        }
        // Bit 1: advancedColorEnabled; Bit 2: wideColorEnforced (SDR ACM, not HDR); Bit 3: forceDisabled.
        let bits = unsafe { color_info.Anonymous.value };
        let enabled = (bits & 0x2) != 0 && (bits & 0x4) == 0 && (bits & 0x8) == 0;
        if !enabled {
            return HdrInfo::default();
        }

        let mut sdr = DISPLAYCONFIG_SDR_WHITE_LEVEL {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
                size: std::mem::size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32,
                adapterId: path.targetInfo.adapterId,
                id: path.targetInfo.id,
            },
            SDRWhiteLevel: 1000,
        };
        let scale = if unsafe { DisplayConfigGetDeviceInfo(&mut sdr.header) } == 0 && sdr.SDRWhiteLevel > 0 {
            (sdr.SDRWhiteLevel as f32 / 1000.0).clamp(1.0, 12.0)
        } else {
            1.0
        };
        return HdrInfo { enabled: true, sdr_white_scale: scale };
    }

    HdrInfo::default()
}
