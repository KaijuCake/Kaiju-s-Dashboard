use std::{
    collections::HashMap,
    io, mem,
    ptr::{from_mut, null, null_mut},
};

use windows_sys::Win32::{
    Devices::Display::{
        CapabilitiesRequestAndCapabilitiesReply, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
        DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME, DISPLAYCONFIG_DEVICE_INFO_HEADER,
        DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED,
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EXTERNAL,
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_USB_TUNNEL,
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DVI, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_HD15,
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_HDMI, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_VIRTUAL,
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_WIRED, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL,
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_LVDS, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_MIRACAST,
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EXTERNAL,
        DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SOURCE_DEVICE_NAME,
        DISPLAYCONFIG_TARGET_DEVICE_NAME, DISPLAYCONFIG_VIDEO_OUTPUT_TECHNOLOGY,
        DestroyPhysicalMonitor, DisplayConfigGetDeviceInfo, GetCapabilitiesStringLength,
        GetDisplayConfigBufferSizes, GetNumberOfPhysicalMonitorsFromHMONITOR,
        GetPhysicalMonitorsFromHMONITOR, GetVCPFeatureAndVCPFeatureReply, MC_SET_PARAMETER,
        PHYSICAL_MONITOR, QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig, SetVCPFeature,
    },
    Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, HANDLE, LPARAM, RECT},
    Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW},
    UI::WindowsAndMessaging::MONITORINFOF_PRIMARY,
};

use crate::ddc_controls::{self, Change, Control, Controls, Device, MAX_CAPABILITIES};
use crate::model::{Monitor, Setting};

#[path = "panel_brightness.rs"]
mod panel_brightness;

const BRIGHTNESS: u8 = 0x10;
const CONTRAST: u8 = 0x12;
const VOLUME: u8 = 0x62;

pub fn list() -> Result<Vec<Monitor>, String> {
    let targets = active_targets()?;
    let panel_brightness = if targets.iter().any(|target| target.internal) {
        panel::read_all().unwrap_or_default()
    } else {
        Vec::new()
    };

    // Do not present actionable duplicate physical IDs, even when Windows
    // briefly reports them during a topology change. A single read-only
    // entry is sufficient; the exact-ID write path also rejects ambiguity.
    let mut identity_counts = HashMap::<String, usize>::new();
    for target in &targets {
        *identity_counts
            .entry(target.monitor.id.to_ascii_uppercase())
            .or_default() += 1;
    }
    let mut seen = std::collections::HashSet::new();
    Ok(targets
        .into_iter()
        .filter(|target| seen.insert(target.monitor.id.to_ascii_uppercase()))
        .map(|target| {
            let mut monitor = target.monitor;
            if identity_counts.get(&monitor.id.to_ascii_uppercase()) != Some(&1) {
                return monitor;
            }
            if target.internal {
                monitor.brightness =
                    panel_brightness::unique_match(&monitor.id, panel_brightness.iter().cloned())
                        .ok()
                        .flatten()
                        .and_then(|(_, brightness)| u8::try_from(brightness).ok())
                        .filter(|&brightness| brightness <= 100);
            } else if let Some(physical) = target.ddc_handle.and_then(PhysicalMonitor::open) {
                monitor.brightness = physical.read(BRIGHTNESS).map(DdcValue::percent);
                monitor.volume = physical.read(VOLUME).map(DdcValue::percent);
                monitor.contrast = physical.read(CONTRAST).map(DdcValue::percent);
            }
            monitor
        })
        .collect())
}

pub fn set(id: &str, setting: Setting, percent: u8) -> Result<u8, String> {
    if percent > 100 {
        return Err("Choose a value from 0 to 100.".into());
    }

    let target = target_by_id(id)?;

    if target.internal {
        return match setting {
            Setting::Brightness => {
                panel::set_brightness(&target.monitor.id, &target.monitor.device_name, percent)
            }
            _ => Err("This control is unavailable on the built-in display.".into()),
        };
    }

    let logical = target
        .ddc_handle
        .ok_or("Monitor controls are unavailable for this display configuration.")?;
    let physical = PhysicalMonitor::open(logical)
        .ok_or("Monitor controls are unavailable for this display configuration.")?;
    let code = match setting {
        Setting::Brightness => BRIGHTNESS,
        Setting::Volume => VOLUME,
        Setting::Contrast => CONTRAST,
    };

    let value = physical
        .read(code)
        .ok_or("This monitor did not return a value for that control.")?;
    let new_value = value.raw_from_percent(percent);
    // Even a no-op must still refer to the same live target when a slow
    // driver finishes its read; never return a stale confirmed readback.
    ensure_same_route(&target.monitor.id, &target.monitor.device_name, logical)?;
    if new_value == value.current {
        return Ok(value.percent());
    }
    physical.write(code, new_value)?;
    // Some firmware acknowledges a write while in a locked color mode, or
    // rounds the request. Keep the optimistic slider tied to a real readback.
    let observed = physical.read(code);
    ensure_same_route(&target.monitor.id, &target.monitor.device_name, logical)?;
    if observed
        .as_ref()
        .is_some_and(|value| value.current == new_value)
    {
        return Ok(observed.expect("readback checked").percent());
    }
    std::thread::sleep(std::time::Duration::from_millis(75));
    let actual = physical.read(code)
        .ok_or("The monitor accepted the request but did not confirm its value. Refresh the display to check.")?;
    ensure_same_route(&target.monitor.id, &target.monitor.device_name, logical)?;
    actual.confirmed_percent(value.current, new_value)
}

/// On-demand only: fetching capabilities can take seconds on some DDC drivers.
/// Do not call this while a Windows layout preview is awaiting confirmation.
pub fn ddc_controls(id: &str) -> Result<Controls, String> {
    let device = DdcDevice::open(id)?;
    Ok(ddc_controls::inspect(&device))
}

/// Discrete input/preset values must be fresh, firmware-advertised choices.
/// The caller must obtain explicit confirmation before invoking InputSource.
/// Never try another value or retry a switch if the display stops responding.
pub fn set_ddc(id: &str, control: Control, value: u8) -> Result<Change, String> {
    let device = DdcDevice::open(id)?;
    ddc_controls::change(&device, control, value)
}

/// A color-mode change can alter brightness, contrast and speaker gain,
/// including whether the monitor allows those controls at all. Refresh only
/// the affected hardware; this is never used after an input switch.
pub fn ddc_readback(id: &str) -> Result<Monitor, String> {
    let target = target_by_id(id)?;
    if target.internal {
        return Err("Hardware color presets are unavailable on this built-in display.".into());
    }
    let logical = target
        .ddc_handle
        .ok_or("Monitor controls are unavailable for this display configuration.")?;
    let physical = PhysicalMonitor::open(logical)
        .ok_or("Monitor controls are unavailable for this display configuration.")?;
    let mut monitor = target.monitor;
    monitor.brightness = physical.read(BRIGHTNESS).map(DdcValue::percent);
    monitor.volume = physical.read(VOLUME).map(DdcValue::percent);
    monitor.contrast = physical.read(CONTRAST).map(DdcValue::percent);
    ensure_same_route(&monitor.id, &monitor.device_name, logical)?;
    Ok(monitor)
}

fn target_by_id(id: &str) -> Result<ActiveTarget, String> {
    let mut matches = active_targets()?
        .into_iter()
        .filter(|target| target.monitor.id.eq_ignore_ascii_case(id));
    let target = matches
        .next()
        .ok_or("The display is no longer connected.")?;
    if matches.next().is_some() {
        return Err("Windows reported duplicate physical monitor identities. Controls are unavailable for this display configuration.".into());
    }
    Ok(target)
}

fn ensure_same_route(id: &str, device_name: &str, logical: HMONITOR) -> Result<(), String> {
    let current = target_by_id(id)?;
    if current.internal
        || current.ddc_handle != Some(logical)
        || !current
            .monitor
            .device_name
            .eq_ignore_ascii_case(device_name)
    {
        return Err(
            "The display configuration changed. Reopen its controls before making a change.".into(),
        );
    }
    Ok(())
}

struct DdcDevice {
    id: String,
    device_name: String,
    logical: HMONITOR,
    physical: PhysicalMonitor,
}

impl DdcDevice {
    fn open(id: &str) -> Result<Self, String> {
        let target = target_by_id(id)?;
        if target.internal {
            return Err(
                "Hardware input and color presets are unavailable on this built-in display.".into(),
            );
        }
        let logical = target
            .ddc_handle
            .ok_or("Monitor controls are unavailable for this display configuration.")?;
        let physical = PhysicalMonitor::open(logical)
            .ok_or("Monitor controls are unavailable for this display configuration.")?;
        Ok(Self {
            id: target.monitor.id,
            device_name: target.monitor.device_name,
            logical,
            physical,
        })
    }
}

impl Device for DdcDevice {
    fn capabilities(&self) -> Result<String, String> {
        self.physical.capabilities()
    }

    fn read(&self, control: Control) -> Option<u8> {
        // The maximum field is undefined for a non-continuous VCP code.
        // Do not treat an input/preset enumeration as a percentage.
        let current = self
            .physical
            .raw_read(control.code())
            .and_then(|(current, _)| u8::try_from(current).ok())?;
        ensure_same_route(&self.id, &self.device_name, self.logical).ok()?;
        Some(current)
    }

    fn write(&self, control: Control, value: u8) -> Result<(), String> {
        // Capability reads may have taken seconds. Re-check the physical
        // display's route before a discrete write; never act on a stale source.
        ensure_same_route(&self.id, &self.device_name, self.logical)?;
        self.physical.write(control.code(), u32::from(value))
    }

    fn settle(&self) {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

struct ActiveTarget {
    monitor: Monitor,
    internal: bool,
    ddc_handle: Option<HMONITOR>,
}

fn active_targets() -> Result<Vec<ActiveTarget>, String> {
    let paths = query_active_paths()?;
    let mut displays = HashMap::<String, LogicalDisplay>::new();
    let success = unsafe {
        EnumDisplayMonitors(
            null_mut(),
            null(),
            Some(collect_display),
            from_mut(&mut displays) as LPARAM,
        )
    };
    if success == 0 {
        return Err("Windows could not enumerate the desktop displays.".into());
    }

    let mut route_counts = HashMap::new();
    for path in &paths {
        let source = path.sourceInfo;
        *route_counts
            .entry((
                source.adapterId.HighPart,
                source.adapterId.LowPart,
                source.id,
            ))
            .or_insert(0) += 1;
    }
    let mut source_counts = HashMap::new();
    let mut targets = Vec::new();
    for path in paths {
        let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                size: mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                adapterId: path.sourceInfo.adapterId,
                id: path.sourceInfo.id,
            },
            ..Default::default()
        };
        if unsafe { DisplayConfigGetDeviceInfo(from_mut(&mut source).cast()) }
            != ERROR_SUCCESS as i32
        {
            continue;
        }
        let device_name = wide_string(&source.viewGdiDeviceName);
        let source_key = device_name.to_ascii_uppercase();
        *source_counts.entry(source_key.clone()).or_insert(0) += 1;

        let mut target = DISPLAYCONFIG_TARGET_DEVICE_NAME {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
                size: mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
                adapterId: path.targetInfo.adapterId,
                id: path.targetInfo.id,
            },
            ..Default::default()
        };
        if unsafe { DisplayConfigGetDeviceInfo(from_mut(&mut target).cast()) }
            != ERROR_SUCCESS as i32
        {
            continue;
        }

        let id = wide_string(&target.monitorDevicePath);
        if id.is_empty() {
            continue;
        }

        let (connection, internal) = connection_label(target.outputTechnology);
        let friendly_name = wide_string(&target.monitorFriendlyDeviceName);
        let name = if friendly_name.trim().is_empty() {
            if internal {
                "Built-in display".into()
            } else {
                device_name.clone()
            }
        } else {
            friendly_name
        };

        let display = displays.get(&source_key);
        targets.push(ActiveTarget {
            monitor: Monitor {
                id,
                device_name,
                name,
                connection: connection.into(),
                primary: display.is_some_and(|display| display.primary),
                brightness: None,
                volume: None,
                contrast: None,
            },
            internal,
            ddc_handle: if route_counts.get(&(
                path.sourceInfo.adapterId.HighPart,
                path.sourceInfo.adapterId.LowPart,
                path.sourceInfo.id,
            )) == Some(&1)
            {
                display.map(|display| display.handle)
            } else {
                None
            },
        });
    }

    // A cloned source can have several targets even if Win32 returns one physical handle.
    for target in &mut targets {
        if source_counts.get(&target.monitor.device_name.to_ascii_uppercase()) != Some(&1) {
            target.ddc_handle = None;
        }
    }
    Ok(targets)
}

fn query_active_paths() -> Result<Vec<DISPLAYCONFIG_PATH_INFO>, String> {
    for _ in 0..3 {
        let mut path_count = 0;
        let mut mode_count = 0;
        let result = unsafe {
            GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count)
        };
        if result != ERROR_SUCCESS {
            return Err(format!(
                "Windows could not enumerate active display paths ({}).",
                io::Error::from_raw_os_error(result as i32)
            ));
        }

        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
        let result = unsafe {
            QueryDisplayConfig(
                QDC_ONLY_ACTIVE_PATHS,
                &mut path_count,
                paths.as_mut_ptr(),
                &mut mode_count,
                modes.as_mut_ptr(),
                null_mut(),
            )
        };
        if result == ERROR_INSUFFICIENT_BUFFER {
            continue;
        }
        if result != ERROR_SUCCESS {
            return Err(format!(
                "Windows could not read active display paths ({}).",
                io::Error::from_raw_os_error(result as i32)
            ));
        }

        paths.truncate(path_count as usize);
        return Ok(paths);
    }
    Err("The display configuration changed while Windows was reading it.".into())
}

struct LogicalDisplay {
    handle: HMONITOR,
    primary: bool,
}

unsafe extern "system" fn collect_display(
    monitor: HMONITOR,
    _dc: HDC,
    _rect: *mut RECT,
    context: LPARAM,
) -> i32 {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = mem::size_of::<MONITORINFOEXW>() as u32;

    // EnumDisplayMonitors calls this synchronously with the live map supplied above.
    if unsafe { GetMonitorInfoW(monitor, from_mut(&mut info).cast()) } != 0 {
        let displays = unsafe { &mut *(context as *mut HashMap<String, LogicalDisplay>) };
        displays.insert(
            wide_string(&info.szDevice).to_ascii_uppercase(),
            LogicalDisplay {
                handle: monitor,
                primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
            },
        );
    }
    1
}

fn wide_string(buffer: &[u16]) -> String {
    let end = buffer
        .iter()
        .position(|&item| item == 0)
        .unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..end])
}

fn connection_label(technology: DISPLAYCONFIG_VIDEO_OUTPUT_TECHNOLOGY) -> (&'static str, bool) {
    match technology {
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL
        | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED
        | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED
        | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_LVDS => ("Built-in", true),
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_HDMI => ("HDMI", false),
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EXTERNAL => ("DisplayPort", false),
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_USB_TUNNEL => ("USB-C / DisplayPort", false),
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DVI => ("DVI", false),
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_HD15 => ("VGA", false),
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EXTERNAL => ("UDI", false),
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_MIRACAST => ("Wireless", false),
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_WIRED => ("Wired", false),
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_VIRTUAL => ("Virtual", false),
        _ => ("Display", false),
    }
}

struct PhysicalMonitor(HANDLE);

impl PhysicalMonitor {
    fn open(monitor: HMONITOR) -> Option<Self> {
        let mut count = 0;
        if unsafe { GetNumberOfPhysicalMonitorsFromHMONITOR(monitor, &mut count) } == 0
            || count != 1
        {
            return None;
        }
        // Keep the packed Windows structure aligned for display drivers that read the handle in place.
        #[repr(C, align(8))]
        struct PhysicalMonitorBuffer(PHYSICAL_MONITOR);
        let mut physical = PhysicalMonitorBuffer(PHYSICAL_MONITOR::default());
        let opened = unsafe { GetPhysicalMonitorsFromHMONITOR(monitor, count, &mut physical.0) };
        // A driver can open a physical monitor successfully with a zero-valued token.
        // Feature probes decide whether that token supports DDC/CI.
        if opened == 0 {
            return None;
        }
        Some(Self(physical.0.hPhysicalMonitor))
    }

    fn raw_read(&self, code: u8) -> Option<(u32, u32)> {
        let mut kind = 0;
        let mut current = 0;
        let mut maximum = 0;
        let read = unsafe {
            GetVCPFeatureAndVCPFeatureReply(self.0, code, &mut kind, &mut current, &mut maximum)
        };
        (read != 0 && kind == MC_SET_PARAMETER).then_some((current, maximum))
    }

    fn read(&self, code: u8) -> Option<DdcValue> {
        let (current, maximum) = self.raw_read(code)?;
        (maximum > 0 && current <= maximum).then_some(DdcValue { current, maximum })
    }

    fn write(&self, code: u8, value: u32) -> Result<(), String> {
        if unsafe { SetVCPFeature(self.0, code, value) } == 0 {
            return Err(format!(
                "The monitor rejected or did not acknowledge the request ({}).",
                io::Error::last_os_error()
            ));
        }
        Ok(())
    }

    fn capabilities(&self) -> Result<String, String> {
        let mut size = 0;
        if unsafe { GetCapabilitiesStringLength(self.0, &mut size) } == 0 {
            return Err("This monitor did not provide a DDC capability table.".into());
        }
        if size < 2 || size as usize > MAX_CAPABILITIES {
            return Err("The monitor returned an invalid capability table size.".into());
        }
        let mut output = vec![0; size as usize];
        if unsafe { CapabilitiesRequestAndCapabilitiesReply(self.0, output.as_mut_ptr(), size) }
            == 0
        {
            return Err("The monitor did not return its DDC capability table.".into());
        }
        let end = output
            .iter()
            .position(|byte| *byte == 0)
            .ok_or("The monitor returned a non-terminated capability table.")?;
        if end == 0 || !output[..end].is_ascii() || output[end..].iter().any(|byte| *byte != 0) {
            return Err("The monitor returned a malformed capability table.".into());
        }
        String::from_utf8(output[..end].to_vec())
            .map_err(|_| "The monitor returned an invalid capability table.".into())
    }
}

impl Drop for PhysicalMonitor {
    fn drop(&mut self) {
        unsafe { DestroyPhysicalMonitor(self.0) };
    }
}

struct DdcValue {
    current: u32,
    maximum: u32,
}

impl DdcValue {
    fn percent(self) -> u8 {
        let maximum = u64::from(self.maximum);
        ((u64::from(self.current) * 100 + maximum / 2) / maximum) as u8
    }

    fn confirmed_percent(self, previous_raw: u32, requested_raw: u32) -> Result<u8, String> {
        if previous_raw != requested_raw && self.current == previous_raw {
            return Err("The monitor acknowledged the request but left the control unchanged. Check whether its current mode locks this setting.".into());
        }
        Ok(self.percent())
    }

    fn raw_from_percent(&self, percent: u8) -> u32 {
        ((u64::from(self.maximum) * u64::from(percent) + 50) / 100) as u32
    }
}

mod panel {
    use super::{panel_brightness, target_by_id};
    use std::{mem::ManuallyDrop, ptr::null_mut};

    use windows::{
        Win32::System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
                CoSetProxyBlanket, CoTaskMemFree, CoUninitialize, EOAC_NONE,
                RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE,
            },
            Variant::{
                VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_I4, VT_UI1, VariantClear,
                VariantGetElementCount, VariantToBuffer, VariantToStringAlloc, VariantToUInt32,
            },
            Wmi::{
                IEnumWbemClassObject, IWbemClassObject, IWbemLocator, IWbemServices,
                WBEM_FLAG_FORWARD_ONLY, WBEM_FLAG_RETURN_IMMEDIATELY, WBEM_GENERIC_FLAG_TYPE,
                WBEM_S_TIMEDOUT, WbemLocator,
            },
        },
        core::{BSTR, PCWSTR, w},
    };

    const RPC_C_AUTHN_WINNT: u32 = 10;
    const RPC_C_AUTHZ_NONE: u32 = 0;

    pub(super) fn read_all() -> Result<Vec<(String, u32)>, String> {
        with_service(read_brightness)
    }

    fn read_brightness(service: &IWbemServices) -> Result<Vec<(String, u32)>, String> {
        let displays = query(
            service,
            "SELECT InstanceName, CurrentBrightness FROM WmiMonitorBrightness WHERE Active = TRUE",
        )?;
        let mut result = Vec::new();
        while let Some(display) = next(&displays)? {
            let instance = Property::get(&display, w!("InstanceName"))?.string()?;
            let current = Property::get(&display, w!("CurrentBrightness"))?.number()?;
            // Preserve invalid rows too: a second record must prevent a
            // first-match write even if that second value is malformed.
            result.push((instance, current));
        }
        Ok(result)
    }

    fn read_matching_objects(
        service: &IWbemServices,
        query_text: &str,
        device_path: &str,
    ) -> Result<(String, IWbemClassObject), String> {
        let objects = query(service, query_text)?;
        let mut matches = Vec::new();
        while let Some(object) = next(&objects)? {
            let instance = Property::get(&object, w!("InstanceName"))?.string()?;
            if panel_brightness::matches(device_path, &instance) {
                matches.push((instance, object));
            }
        }
        panel_brightness::unique_match(device_path, matches)?
            .ok_or_else(|| "Windows could not find the brightness control for this panel.".into())
    }

    fn ensure_same_panel(device_path: &str, device_name: &str) -> Result<(), String> {
        let current = target_by_id(device_path)?;
        if !current.internal
            || !current
                .monitor
                .device_name
                .eq_ignore_ascii_case(device_name)
        {
            return Err(
                "The built-in display configuration changed. Refresh before making a change."
                    .into(),
            );
        }
        Ok(())
    }

    pub(super) fn set_brightness(
        device_path: &str,
        device_name: &str,
        percent: u8,
    ) -> Result<u8, String> {
        with_service(|service| {
            let (instance, display) = read_matching_objects(
                service,
                "SELECT InstanceName, CurrentBrightness, Level FROM WmiMonitorBrightness WHERE Active = TRUE",
                device_path,
            )?;
            let current = Property::get(&display, w!("CurrentBrightness"))?.number()?;
            let levels = Property::get(&display, w!("Level"))?.levels()?;
            let brightness = panel_brightness::choose_level(&levels, current, percent)?;
            ensure_same_panel(device_path, device_name)?;
            if u32::from(brightness) == current {
                return Ok(brightness);
            }

            let (method_instance, method) = read_matching_objects(
                service,
                "SELECT * FROM WmiMonitorBrightnessMethods WHERE Active = TRUE",
                device_path,
            )?;
            // Both WMI classes identify the specific instance. Do not
            // translate an ambiguous provider suffix into a write target.
            if !instance.eq_ignore_ascii_case(&method_instance) {
                return Err("Windows reported a different panel brightness control instance. No change was made.".into());
            }
            let path = Property::get(&method, w!("__RELPATH"))?.string()?;
            apply_brightness(service, &path, device_path, device_name, brightness)?;
            // Even ReturnValue 0 only indicates that the request succeeded;
            // read CurrentBrightness for this exact instance to report it.
            panel_brightness::confirm_brightness(
                device_path,
                &instance,
                brightness,
                || {
                    let rows = read_brightness(service)?;
                    ensure_same_panel(device_path, device_name)?;
                    Ok(rows)
                },
                || std::thread::sleep(std::time::Duration::from_millis(125)),
            )
        })
    }

    fn apply_brightness(
        service: &IWbemServices,
        path: &str,
        device_path: &str,
        device_name: &str,
        brightness: u8,
    ) -> Result<(), String> {
        let mut class = None;
        let mut signature = None;
        let mut result = None;
        unsafe {
            service
                .GetObject(
                    &BSTR::from("WmiMonitorBrightnessMethods"),
                    WBEM_GENERIC_FLAG_TYPE(0),
                    None,
                    Some(&mut class),
                    None,
                )
                .map_err(wmi_error)?;
            let class = class.ok_or("Windows did not return the panel control class.")?;
            class
                .GetMethod(w!("WmiSetBrightness"), 0, &mut signature, null_mut())
                .map_err(wmi_error)?;
            let params = signature
                .ok_or("Windows did not return the panel brightness parameters.")?
                .SpawnInstance(0)
                .map_err(wmi_error)?;

            let timeout = VARIANT {
                Anonymous: VARIANT_0 {
                    Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                        vt: VT_I4,
                        Anonymous: VARIANT_0_0_0 { lVal: 0 },
                        ..Default::default()
                    }),
                },
            };
            let level = VARIANT {
                Anonymous: VARIANT_0 {
                    Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                        vt: VT_UI1,
                        Anonymous: VARIANT_0_0_0 { bVal: brightness },
                        ..Default::default()
                    }),
                },
            };
            params
                .Put(w!("Timeout"), 0, &timeout, 0)
                .map_err(wmi_error)?;
            params
                .Put(w!("Brightness"), 0, &level, 0)
                .map_err(wmi_error)?;
            // Class/method lookup may be slow. Recheck the display route
            // immediately before executing the brightness control method.
            ensure_same_panel(device_path, device_name)?;
            service
                .ExecMethod(
                    &BSTR::from(path),
                    &BSTR::from("WmiSetBrightness"),
                    WBEM_GENERIC_FLAG_TYPE(0),
                    None,
                    &params,
                    Some(&mut result),
                    None,
                )
                .map_err(wmi_error)?;
        }

        if let Some(result) = result {
            let status = Property::get(&result, w!("ReturnValue"))?.number()?;
            if status != 0 {
                return Err(format!(
                    "Windows rejected the panel brightness change (code {status})."
                ));
            }
        }
        // Some WMI providers apply the method asynchronously and omit its
        // output object. Explicit readback is required in either case.
        Ok(())
    }

    fn with_service<T>(
        action: impl FnOnce(&IWbemServices) -> Result<T, String>,
    ) -> Result<T, String> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok() }.map_err(wmi_error)?;
        let _apartment = ComApartment;
        let locator: IWbemLocator =
            unsafe { CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER) }
                .map_err(wmi_error)?;
        let empty = BSTR::new();
        let service = unsafe {
            locator.ConnectServer(
                &BSTR::from(r"ROOT\WMI"),
                &empty,
                &empty,
                &empty,
                0,
                &empty,
                None,
            )
        }
        .map_err(wmi_error)?;
        unsafe {
            CoSetProxyBlanket(
                &service,
                RPC_C_AUTHN_WINNT,
                RPC_C_AUTHZ_NONE,
                PCWSTR::null(),
                RPC_C_AUTHN_LEVEL_CALL,
                RPC_C_IMP_LEVEL_IMPERSONATE,
                None,
                EOAC_NONE,
            )
        }
        .map_err(wmi_error)?;
        action(&service)
    }

    struct ComApartment;

    impl Drop for ComApartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }

    fn query(service: &IWbemServices, query: &str) -> Result<IEnumWbemClassObject, String> {
        unsafe {
            service.ExecQuery(
                &BSTR::from("WQL"),
                &BSTR::from(query),
                WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                None,
            )
        }
        .map_err(wmi_error)
    }

    fn next(items: &IEnumWbemClassObject) -> Result<Option<IWbemClassObject>, String> {
        let mut objects = [None];
        let mut returned = 0;
        let result = unsafe { items.Next(1500, &mut objects, &mut returned) };
        if result.0 == WBEM_S_TIMEDOUT.0 && returned == 0 {
            return Err("Windows did not respond while reading the panel brightness.".into());
        }
        result.ok().map_err(wmi_error)?;
        Ok(objects[0].take())
    }

    struct Property(VARIANT);

    impl Property {
        fn get(object: &IWbemClassObject, name: PCWSTR) -> Result<Self, String> {
            let mut property = Self(VARIANT::default());
            unsafe { object.Get(name, 0, &mut property.0, None, None) }.map_err(wmi_error)?;
            Ok(property)
        }

        fn string(&self) -> Result<String, String> {
            let text = unsafe { VariantToStringAlloc(&self.0) }.map_err(wmi_error)?;
            let result = unsafe { text.to_string() };
            unsafe { CoTaskMemFree(Some(text.0.cast())) };
            result.map_err(|_| "Windows returned an invalid panel identifier.".into())
        }

        fn number(&self) -> Result<u32, String> {
            unsafe { VariantToUInt32(&self.0) }.map_err(wmi_error)
        }

        fn levels(&self) -> Result<Vec<u8>, String> {
            let count = unsafe { VariantGetElementCount(&self.0) };
            // A percentage has at most 101 distinct levels. Bound a
            // malformed provider's reported count before allocating.
            if !(1..=101).contains(&count) {
                return Err("Windows returned an invalid panel brightness level count.".into());
            }
            let mut levels = vec![0u8; count as usize];
            unsafe { VariantToBuffer(&self.0, levels.as_mut_ptr().cast(), count) }
                .map_err(wmi_error)?;
            Ok(levels)
        }
    }

    impl Drop for Property {
        fn drop(&mut self) {
            let _ = unsafe { VariantClear(&mut self.0) };
        }
    }

    fn wmi_error(error: windows::core::Error) -> String {
        format!("Windows could not access the panel brightness ({error}).")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scales_ddc_values_with_a_non_percent_maximum() {
        let value = DdcValue {
            current: 128,
            maximum: 255,
        };
        assert_eq!(value.raw_from_percent(0), 0);
        assert_eq!(value.raw_from_percent(50), 128);
        assert_eq!(value.raw_from_percent(100), 255);
        assert_eq!(value.percent(), 50);
    }

    #[test]
    fn ignored_continuous_write_is_not_counted_as_success_but_rounding_is() {
        assert!(
            DdcValue {
                current: 50,
                maximum: 100
            }
            .confirmed_percent(50, 75)
            .is_err()
        );
        assert_eq!(
            DdcValue {
                current: 74,
                maximum: 100
            }
            .confirmed_percent(50, 75),
            Ok(74)
        );
        assert_eq!(
            DdcValue {
                current: 75,
                maximum: 100
            }
            .confirmed_percent(50, 75),
            Ok(75)
        );
    }

    #[test]
    fn matches_panel_instance_by_full_pnp_identity() {
        let device = r"\\?\DISPLAY#AUO1234#4&1&0&UID7#{address}";
        assert!(panel_brightness::matches(
            device,
            r"Display\AUO1234\4&1&0&UID7_0"
        ));
        assert!(!panel_brightness::matches(
            device,
            r"Display\AUO1234\4&1&0&UID70_0"
        ));
    }
}
