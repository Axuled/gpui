//! Whether a monitor shows HDR, and how bright it is.

use anyhow::{Context, Result, ensure};
use gpui::HdrDisplayInfo;
use gpui_util::ResultExt;
use windows::Win32::{
    Devices::Display::{
        DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
        DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
        DISPLAYCONFIG_SDR_WHITE_LEVEL, DISPLAYCONFIG_SOURCE_DEVICE_NAME,
        DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS,
        QueryDisplayConfig,
    },
    Foundation::{ERROR_INSUFFICIENT_BUFFER, WIN32_ERROR},
    Graphics::{
        Dxgi::{
            Common::{DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_COLOR_SPACE_TYPE},
            CreateDXGIFactory1, DXGI_OUTPUT_DESC1, IDXGIFactory1, IDXGIOutput6,
        },
        Gdi::HMONITOR,
    },
};
use windows::core::Interface;

use crate::display::get_monitor_info;

/// A GDI device name such as `\\.\DISPLAY1`, padded with zeros.
type DeviceName = [u16; 32];

/// The SDR white level that Windows reports for `HdrDisplayInfo::REFERENCE_WHITE_NITS`.
const REFERENCE_WHITE_LEVEL: f32 = 1000.0;

/// Displays can be connected between asking for their number and listing them.
const MAX_LIST_ATTEMPTS: usize = 3;

/// The current HDR state of a monitor. Anything Windows doesn't report counts as SDR.
pub(crate) fn hdr_display_info(monitor: HMONITOR) -> HdrDisplayInfo {
    query(monitor)
        .context("querying a monitor's HDR state")
        .log_err()
        .unwrap_or_default()
}

fn query(monitor: HMONITOR) -> Result<HdrDisplayInfo> {
    let device_name = get_monitor_info(monitor)?.szDevice;
    let Some(output) = find_output(&device_name)? else {
        // Virtual and remote displays may have no DXGI output.
        return Ok(HdrDisplayInfo::default());
    };
    let white_level = is_hdr(output.ColorSpace)
        .then(|| sdr_white_level(&device_name).log_err())
        .flatten();
    Ok(display_info(
        output.ColorSpace,
        output.MaxLuminance,
        white_level,
    ))
}

fn is_hdr(color_space: DXGI_COLOR_SPACE_TYPE) -> bool {
    color_space == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
}

fn display_info(
    color_space: DXGI_COLOR_SPACE_TYPE,
    max_luminance: f32,
    white_level: Option<u32>,
) -> HdrDisplayInfo {
    let fallback = HdrDisplayInfo::default();
    let is_hdr = is_hdr(color_space);
    let sdr_white_nits = white_level
        .filter(|level| is_hdr && *level > 0)
        .map(|level| level as f32 / REFERENCE_WHITE_LEVEL * HdrDisplayInfo::REFERENCE_WHITE_NITS);
    HdrDisplayInfo {
        is_hdr,
        sdr_white_nits: sdr_white_nits.unwrap_or(fallback.sdr_white_nits),
        max_luminance_nits: if max_luminance.is_finite() && max_luminance > 0.0 {
            max_luminance
        } else {
            fallback.max_luminance_nits
        },
    }
}

/// Finds the output that drives a monitor, on any adapter.
fn find_output(device_name: &DeviceName) -> Result<Option<DXGI_OUTPUT_DESC1>> {
    // An existing factory keeps reporting the displays from when it was created.
    // SAFETY: the call has no preconditions.
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }?;
    // SAFETY: the factory is alive. Enumeration fails past the last adapter.
    let adapters = (0..).map_while(|index| unsafe { factory.EnumAdapters1(index) }.ok());
    let outputs = adapters.flat_map(|adapter| {
        // SAFETY: the adapter is alive. Enumeration fails past the last output.
        (0..).map_while(move |index| unsafe { adapter.EnumOutputs(index) }.ok())
    });
    for output in outputs {
        let output: IDXGIOutput6 = output
            .cast()
            .context("HDR queries need Windows 10 version 1803")?;
        // SAFETY: the output is alive, and the call has no other requirements.
        let desc = unsafe { output.GetDesc1() }?;
        if desc.DeviceName == *device_name {
            return Ok(Some(desc));
        }
    }
    Ok(None)
}

/// Reads how bright the user made SDR content on an HDR display, where 1000 is 80 nits.
fn sdr_white_level(device_name: &DeviceName) -> Result<u32> {
    for path in active_display_paths()? {
        let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                size: std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                adapterId: path.sourceInfo.adapterId,
                id: path.sourceInfo.id,
            },
            ..Default::default()
        };
        // SAFETY: the header starts a packet of the type and size it describes.
        check(unsafe { DisplayConfigGetDeviceInfo(&raw mut source.header) })?;
        if source.viewGdiDeviceName != *device_name {
            continue;
        }

        let mut white = DISPLAYCONFIG_SDR_WHITE_LEVEL {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
                size: std::mem::size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32,
                adapterId: path.targetInfo.adapterId,
                id: path.targetInfo.id,
            },
            ..Default::default()
        };
        // SAFETY: the header starts a packet of the type and size it describes.
        check(unsafe { DisplayConfigGetDeviceInfo(&raw mut white.header) })?;
        return Ok(white.SDRWhiteLevel);
    }
    anyhow::bail!("the monitor has no active display path")
}

fn active_display_paths() -> Result<Vec<DISPLAYCONFIG_PATH_INFO>> {
    for _ in 0..MAX_LIST_ATTEMPTS {
        let (mut path_count, mut mode_count) = (0, 0);
        // SAFETY: both counts are writable.
        unsafe {
            GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count)
        }
        .ok()?;
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
        // SAFETY: the counts are the lengths of the arrays they are passed with.
        let result = unsafe {
            QueryDisplayConfig(
                QDC_ONLY_ACTIVE_PATHS,
                &mut path_count,
                paths.as_mut_ptr(),
                &mut mode_count,
                modes.as_mut_ptr(),
                None,
            )
        };
        if result != ERROR_INSUFFICIENT_BUFFER {
            result.ok()?;
            paths.truncate(path_count as usize);
            return Ok(paths);
        }
    }
    anyhow::bail!("the displays kept changing while listing them")
}

fn check(status: i32) -> Result<()> {
    ensure!(
        status == 0,
        windows::core::Error::from(WIN32_ERROR(status as u32))
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709;

    const HDR: DXGI_COLOR_SPACE_TYPE = DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
    const SDR: DXGI_COLOR_SPACE_TYPE = DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709;

    #[test]
    fn white_levels_convert_to_nits() {
        for (level, nits, scale) in [(1000, 80.0, 1.0), (2500, 200.0, 2.5), (6000, 480.0, 6.0)] {
            let info = display_info(HDR, 1000.0, Some(level));
            assert!(info.is_hdr);
            assert_eq!(info.sdr_white_nits, nits);
            assert_eq!(info.sdr_white_scale(), scale);
            assert_eq!(info.max_luminance_nits, 1000.0);
        }
    }

    #[test]
    fn missing_values_fall_back_to_the_reference_white() {
        for level in [None, Some(0)] {
            assert_eq!(display_info(HDR, 600.0, level).sdr_white_nits, 80.0);
        }
        for luminance in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            let info = display_info(HDR, luminance, Some(2500));
            assert_eq!(info.max_luminance_nits, 80.0);
        }
    }

    #[test]
    fn sdr_displays_ignore_the_white_level() {
        let info = display_info(SDR, 270.0, Some(2500));
        assert_eq!(
            info,
            HdrDisplayInfo {
                is_hdr: false,
                sdr_white_nits: 80.0,
                max_luminance_nits: 270.0,
            }
        );
        assert_eq!(info.sdr_white_scale(), 1.0);
    }

    #[test]
    fn unknown_monitors_count_as_sdr() {
        assert_eq!(
            hdr_display_info(HMONITOR::default()),
            HdrDisplayInfo::default()
        );
    }

    /// Every monitor of the machine running the test, whatever it supports.
    #[test]
    fn connected_monitors_report_plausible_values() -> Result<()> {
        for monitor in crate::display::available_monitors() {
            let info = query(monitor)?;
            assert!(info.max_luminance_nits.is_finite() && info.max_luminance_nits > 0.0);
            assert!(info.sdr_white_nits >= 80.0, "{info:?}");
            assert!(info.is_hdr || info.sdr_white_nits == 80.0, "{info:?}");
            // Reading the level has to work wherever it's needed.
            if info.is_hdr {
                sdr_white_level(&get_monitor_info(monitor)?.szDevice)?;
            }
        }
        Ok(())
    }
}
