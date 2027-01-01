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

use crate::ddc_controls::{
    self, Change, ContinuousValue, Control, Controls, Device, MAX_CAPABILITIES,
};
use crate::model::{Monitor, Setting};

#[path = "monitor_route.rs"]
mod monitor_route;
#[path = "panel_brightness.rs"]
mod panel_brightness;
use monitor_route::{RouteIdentity, RouteSignature, same_inventory, wide_identity};

const BRIGHTNESS: u8 = 0x10;
const CONTRAST: u8 = 0x12;
const VOLUME: u8 = 0x62;

pub fn list() -> Result<Vec<Monitor>, String> {
    list_controls(false)
}

/// Explicit linked brightness operation: obtain live brightness from every
/// verified display without polling unrelated contrast/speaker controls.
pub fn list_brightness() -> Result<Vec<Monitor>, String> {
    list_controls(true)
}

fn list_controls(brightness_only: bool) -> Result<Vec<Monitor>, String> {
    let inventory = active_targets()?;
    let before = inventory.identity_snapshot();
    let paths_before = inventory.paths;
    let targets = inventory.targets;
    let panel_brightness = if targets
        .iter()
        .any(|target| target.internal && target.route.available)
    {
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
    let monitors: Vec<_> = targets
        .into_iter()
        .filter(|target| seen.insert(target.monitor.id.to_ascii_uppercase()))
        .map(|target| {
            let mut monitor = target.monitor;
            if !target.route.available
                || identity_counts.get(&monitor.id.to_ascii_uppercase()) != Some(&1)
            {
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
                monitor.brightness = physical.read(BRIGHTNESS).map(ContinuousValue::percent);
                if !brightness_only {
                    monitor.volume = physical.read(VOLUME).map(ContinuousValue::percent);
                    monitor.contrast = physical.read(CONTRAST).map(ContinuousValue::percent);
                }
            }
            monitor
        })
        .collect();
    // WMI and DDC/CI reads can be slow. Never publish values captured
    // against a stale topology, even if a READ itself happened to succeed.
    let after = active_targets()?;
    if !same_inventory(&paths_before, &after.paths)
        || !same_inventory(&before, &after.identity_snapshot())
    {
        return Err("The display configuration changed while reading monitor values. Refresh to get current controls.".into());
    }
    if monitors.iter().any(|m| {
        (m.brightness.is_some() || m.volume.is_some() || m.contrast.is_some())
            && after.targets.iter().any(|t| {
                t.monitor.id.eq_ignore_ascii_case(&m.id)
                    && !t.internal
                    && !t.ddc_handle.is_some_and(PhysicalMonitor::single)
            })
    }) {
        return Err("A monitor's hardware control route changed while reading its values. Refresh to get current controls.".into());
    }
    Ok(monitors)
}

pub fn set(id: &str, setting: Setting, percent: u8) -> Result<u8, String> {
    set_checked(id, setting, percent, None)
}

/// A linked step is relative to a just-read brightness. Refuse to apply
/// its absolute target if the display was manually changed meanwhile.
/// Other ordinary slider/preset writes retain their absolute semantics.
pub fn set_linked_brightness(id: &str, before: u8, percent: u8) -> Result<u8, String> {
    set_checked(id, Setting::Brightness, percent, Some(before))
}

fn verify_brightness_baseline(before: Option<u8>, actual: u8) -> Result<(), String> {
    if before.is_some_and(|expected| expected != actual) {
        Err("Brightness changed outside the dashboard during the linked step. That display was not changed.".into())
    } else {
        Ok(())
    }
}

fn set_checked(
    id: &str,
    setting: Setting,
    percent: u8,
    brightness_before: Option<u8>,
) -> Result<u8, String> {
    if percent > 100 {
        return Err("Choose a value from 0 to 100.".into());
    }

    let target = target_by_id(id)?;
    let expected = target.identity();

    if target.internal {
        return match setting {
            Setting::Brightness => panel::set_brightness(&expected, percent, brightness_before),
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
    ensure_same_route(&expected)?;
    verify_brightness_baseline(brightness_before, value.percent())?;
    if new_value == value.current() {
        return Ok(value.percent());
    }
    physical.write(code, new_value)?;
    // Some firmware acknowledges a write while in a locked color mode, or
    // rounds the request. Keep the optimistic slider tied to a real readback.
    let observed = physical.read(code);
    ensure_same_route(&expected)?;
    if let Some(actual) = observed {
        actual.same_range(value)?;
        if actual.current() == new_value {
            return Ok(actual.percent());
        }
    }
    std::thread::sleep(std::time::Duration::from_millis(75));
    let actual = physical.read(code)
        .ok_or("The monitor accepted the request but did not confirm its value. Refresh the display to check.")?;
    ensure_same_route(&expected)?;
    actual.confirmed_percent(value, new_value)
}

/// On-demand only: fetching capabilities can take seconds on some DDC drivers.
/// Do not call this while a Windows layout preview is awaiting confirmation.
pub fn ddc_controls(id: &str) -> Result<Controls, String> {
    let device = DdcDevice::open(id)?;
    ddc_controls::inspect(&device)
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
    let expected = target.identity();
    if target.internal {
        return Err("Hardware color presets are unavailable on this built-in display.".into());
    }
    let logical = target
        .ddc_handle
        .ok_or("Monitor controls are unavailable for this display configuration.")?;
    let physical = PhysicalMonitor::open(logical)
        .ok_or("Monitor controls are unavailable for this display configuration.")?;
    let mut monitor = target.monitor;
    monitor.brightness = physical.read(BRIGHTNESS).map(ContinuousValue::percent);
    monitor.volume = physical.read(VOLUME).map(ContinuousValue::percent);
    monitor.contrast = physical.read(CONTRAST).map(ContinuousValue::percent);
    ensure_same_route(&expected)?;
    Ok(monitor)
}

fn target_by_id(id: &str) -> Result<ActiveTarget, String> {
    let mut matches = active_targets()?
        .targets
        .into_iter()
        .filter(|target| target.monitor.id.eq_ignore_ascii_case(id));
    let target = matches
        .next()
        .ok_or("The display is no longer connected.")?;
    if matches.next().is_some() {
        return Err("Windows reported duplicate physical monitor identities. Controls are unavailable for this display configuration.".into());
    }
    if !target.route.available {
        return Err("The display is no longer connected.".into());
    }
    Ok(target)
}

fn ensure_same_route(expected: &RouteIdentity) -> Result<(), String> {
    let current = target_by_id(&expected.id)?;
    if current.identity() != *expected
        || (!expected.internal && !current.ddc_handle.is_some_and(PhysicalMonitor::single))
    {
        return Err(
            "The display configuration changed. Reopen its controls before making a change.".into(),
        );
    }
    Ok(())
}

struct DdcDevice {
    expected: RouteIdentity,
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
            expected: target.identity(),
            physical,
        })
    }
}

impl Device for DdcDevice {
    fn validate(&self) -> Result<(), String> {
        ensure_same_route(&self.expected)
    }

    fn capabilities(&self) -> Result<String, String> {
        ensure_same_route(&self.expected)?;
        let capabilities = self.physical.capabilities()?;
        // Capabilities may take seconds to fetch. A stale table must not
        // enable writes or even present obsolete choices to the user.
        ensure_same_route(&self.expected)?;
        Ok(capabilities)
    }

    fn read(&self, control: Control) -> Option<u8> {
        // The maximum field is undefined for a non-continuous VCP code.
        // Do not treat an input/preset enumeration as a percentage.
        ensure_same_route(&self.expected).ok()?;
        let current = self
            .physical
            .raw_read(control.code())
            .and_then(|(current, _)| u8::try_from(current).ok())?;
        ensure_same_route(&self.expected).ok()?;
        Some(current)
    }

    fn write(&self, control: Control, value: u8) -> Result<(), String> {
        // Capability reads may have taken seconds. Re-check the physical
        // display's route before a discrete write; never act on a stale source.
        ensure_same_route(&self.expected)?;
        self.physical.write(control.code(), u32::from(value))
    }

    fn settle(&self) {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

struct ActiveTarget {
    monitor: Monitor,
    route: RouteSignature,
    internal: bool,
    ddc_handle: Option<HMONITOR>,
}

impl ActiveTarget {
    fn identity(&self) -> RouteIdentity {
        RouteIdentity {
            id: self.monitor.id.to_ascii_uppercase(),
            device_name: self.monitor.device_name.to_ascii_uppercase(),
            route: self.route,
            logical_handle: self.ddc_handle.map(|handle| handle as usize),
            internal: self.internal,
            primary: self.monitor.primary,
        }
    }
}

struct ActiveInventory {
    paths: Vec<RouteSignature>,
    targets: Vec<ActiveTarget>,
}
impl ActiveInventory {
    fn identity_snapshot(&self) -> Vec<RouteIdentity> {
        self.targets.iter().map(ActiveTarget::identity).collect()
    }
}

fn route_signature(path: &DISPLAYCONFIG_PATH_INFO) -> RouteSignature {
    let source = path.sourceInfo;
    let target = path.targetInfo;
    RouteSignature {
        source: (
            source.adapterId.HighPart,
            source.adapterId.LowPart,
            source.id,
        ),
        target: (
            target.adapterId.HighPart,
            target.adapterId.LowPart,
            target.id,
        ),
        technology: target.outputTechnology,
        available: target.targetAvailable != 0,
    }
}

fn active_targets() -> Result<ActiveInventory, String> {
    let paths = query_active_paths()?;
    let path_signatures = paths.iter().map(route_signature).collect();
    let mut displays = HashMap::<String, Option<LogicalDisplay>>::new();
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
        let source_result = unsafe { DisplayConfigGetDeviceInfo(from_mut(&mut source).cast()) };
        if source_result != ERROR_SUCCESS as i32 {
            return Err(format!(
                "Windows could not confirm a display source ({}). Refresh the monitor list.",
                io::Error::from_raw_os_error(source_result)
            ));
        }
        let device_name = wide_identity(&source.viewGdiDeviceName)
            .ok_or("Windows returned an invalid display source identifier.")?;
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
        let target_result = unsafe { DisplayConfigGetDeviceInfo(from_mut(&mut target).cast()) };
        if target_result != ERROR_SUCCESS as i32 {
            return Err(format!(
                "Windows could not confirm a display target ({}). Refresh the monitor list.",
                io::Error::from_raw_os_error(target_result)
            ));
        }

        // A virtual/forced target may have no PnP interface at all. It
        // remains in the route-count/signature inventory but is not a
        // hardware control target.
        if target.monitorDevicePath.first() == Some(&0) {
            continue;
        }
        let id = wide_identity(&target.monitorDevicePath)
            .ok_or("Windows returned an invalid monitor device identifier.")?;

        let (connection, internal) = connection_label(target.outputTechnology);
        let friendly_name: String = wide_string(&target.monitorFriendlyDeviceName)
            .chars()
            .filter(|c| !c.is_control())
            .collect();
        let name = if friendly_name.trim().is_empty() {
            if internal {
                "Built-in display".into()
            } else {
                device_name.clone()
            }
        } else {
            friendly_name
        };

        let display = displays.get(&source_key).and_then(Option::as_ref);
        let route = route_signature(&path);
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
            route,
            internal,
            ddc_handle: if route.available
                && route_counts.get(&(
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
    Ok(ActiveInventory {
        paths: path_signatures,
        targets,
    })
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

        // Fail closed rather than allocate unbounded driver-provided sizes.
        if path_count > 256 || mode_count > 2048 {
            return Err("Windows returned an unreasonable active display path count.".into());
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

        if path_count as usize > paths.len() || mode_count as usize > modes.len() {
            return Err("Windows returned an inconsistent active display path count.".into());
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
        let displays = unsafe { &mut *(context as *mut HashMap<String, Option<LogicalDisplay>>) };
        if let Some(name) = wide_identity(&info.szDevice) {
            displays
                .entry(name.to_ascii_uppercase())
                .and_modify(|entry| *entry = None)
                .or_insert_with(|| {
                    Some(LogicalDisplay {
                        handle: monitor,
                        primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
                    })
                });
        }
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
    fn single(monitor: HMONITOR) -> bool {
        let mut count = 0;
        unsafe { GetNumberOfPhysicalMonitorsFromHMONITOR(monitor, &mut count) != 0 && count == 1 }
    }

    fn open(monitor: HMONITOR) -> Option<Self> {
        if !Self::single(monitor) {
            return None;
        }
        // Keep the packed Windows structure aligned for display drivers that read the handle in place.
        #[repr(C, align(8))]
        struct PhysicalMonitorBuffer(PHYSICAL_MONITOR);
        let mut physical = PhysicalMonitorBuffer(PHYSICAL_MONITOR::default());
        let opened = unsafe { GetPhysicalMonitorsFromHMONITOR(monitor, 1, &mut physical.0) };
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

    fn read(&self, code: u8) -> Option<ContinuousValue> {
        let (current, maximum) = self.raw_read(code)?;
        ContinuousValue::new(current, maximum)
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

mod panel {
    use super::{RouteIdentity, ensure_same_route, panel_brightness, verify_brightness_baseline};
    use std::{
        mem::ManuallyDrop,
        ptr::null_mut,
        time::{Duration, Instant},
    };

    use windows::{
        Win32::System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
                CoSetProxyBlanket, CoUninitialize, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL,
                RPC_C_IMP_LEVEL_IMPERSONATE,
            },
            Variant::{
                VARENUM, VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_ARRAY, VT_BSTR, VT_I4,
                VT_UI1, VT_UI4, VariantClear, VariantGetElementCount, VariantToBuffer,
            },
            Wmi::{
                IEnumWbemClassObject, IWbemClassObject, IWbemLocator, IWbemServices,
                WBEM_FLAG_CONNECT_USE_MAX_WAIT, WBEM_FLAG_FORWARD_ONLY,
                WBEM_FLAG_RETURN_IMMEDIATELY, WBEM_GENERIC_FLAG_TYPE, WBEM_S_FALSE,
                WBEM_S_TIMEDOUT, WbemLocator,
            },
        },
        core::{BSTR, PCWSTR, w},
    };

    const RPC_C_AUTHN_WINNT: u32 = 10;
    const RPC_C_AUTHZ_NONE: u32 = 0;
    const MAX_WMI_ROWS: usize = 128;
    const ENUMERATION_WAIT: Duration = Duration::from_secs(3);

    pub(super) fn read_all() -> Result<Vec<(String, u32)>, String> {
        with_service(read_brightness)
    }

    fn read_brightness(service: &IWbemServices) -> Result<Vec<(String, u32)>, String> {
        let displays = query(
            service,
            "SELECT InstanceName, CurrentBrightness, Level FROM WmiMonitorBrightness WHERE Active = TRUE",
        )?;
        let mut result = Vec::new();
        let deadline = Instant::now() + ENUMERATION_WAIT;
        while let Some(display) = next(&displays, deadline)? {
            if result.len() == MAX_WMI_ROWS {
                return Err("Windows reported too many panel brightness records.".into());
            }
            let instance = Property::get(&display, w!("InstanceName"))?.string()?;
            // Use the same validity gate as the write path, so a malformed
            // provider table is unavailable in the inventory as well. Keep
            // its identity with an invalid sentinel for duplicate detection.
            let current = (|| {
                let current = Property::get(&display, w!("CurrentBrightness"))?.brightness()?;
                let levels = Property::get(&display, w!("Level"))?.levels()?;
                panel_brightness::validated_current(&levels, current)
            })()
            .map(u32::from)
            .unwrap_or(u32::MAX);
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
        let mut count = 0;
        let deadline = Instant::now() + ENUMERATION_WAIT;
        while let Some(object) = next(&objects, deadline)? {
            count += 1;
            if count > MAX_WMI_ROWS {
                return Err("Windows reported too many panel brightness records.".into());
            }
            let instance = Property::get(&object, w!("InstanceName"))?.string()?;
            if panel_brightness::matches(device_path, &instance) {
                matches.push((instance, object));
            }
        }
        panel_brightness::unique_match(device_path, matches)?
            .ok_or_else(|| "Windows could not find the brightness control for this panel.".into())
    }

    pub(super) fn set_brightness(
        expected: &RouteIdentity,
        percent: u8,
        brightness_before: Option<u8>,
    ) -> Result<u8, String> {
        let device_path = expected.id.as_str();
        with_service(|service| {
            let (instance, display) = read_matching_objects(
                service,
                "SELECT InstanceName, CurrentBrightness, Level FROM WmiMonitorBrightness WHERE Active = TRUE",
                device_path,
            )?;
            let current = Property::get(&display, w!("CurrentBrightness"))?.brightness()?;
            let levels = Property::get(&display, w!("Level"))?.levels()?;
            let brightness = panel_brightness::choose_level(&levels, current, percent)?;
            ensure_same_route(expected)?;
            verify_brightness_baseline(brightness_before, current as u8)?;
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
            apply_brightness(service, &path, expected, brightness)?;
            // Even ReturnValue 0 only indicates that the request succeeded;
            // read CurrentBrightness for this exact instance to report it.
            panel_brightness::confirm_brightness(
                device_path,
                &instance,
                brightness,
                || {
                    let rows = read_brightness(service)?;
                    ensure_same_route(expected)?;
                    Ok(rows)
                },
                || std::thread::sleep(std::time::Duration::from_millis(125)),
            )
        })
    }

    fn apply_brightness(
        service: &IWbemServices,
        path: &str,
        expected: &RouteIdentity,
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
            ensure_same_route(expected)?;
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
            let status = Property::get(&result, w!("ReturnValue"))?.method_status()?;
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
                WBEM_FLAG_CONNECT_USE_MAX_WAIT.0,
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

    fn next(
        items: &IEnumWbemClassObject,
        deadline: Instant,
    ) -> Result<Option<IWbemClassObject>, String> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("Windows did not finish reading the panel brightness.".into());
        }
        let timeout = remaining.as_millis().clamp(1, 1500) as i32;
        let mut objects = [None];
        let mut returned = 0;
        let result = unsafe { items.Next(timeout, &mut objects, &mut returned) };
        if result.0 == WBEM_S_TIMEDOUT.0 && returned == 0 {
            return Err("Windows did not respond while reading the panel brightness.".into());
        }
        result.ok().map_err(wmi_error)?;
        match (returned, objects[0].take()) {
            (1, Some(object)) => Ok(Some(object)),
            (0, None) if result.0 == WBEM_S_FALSE.0 => Ok(None),
            _ => Err("Windows returned an inconsistent panel brightness record count.".into()),
        }
    }

    struct Property(VARIANT);

    impl Property {
        fn get(object: &IWbemClassObject, name: PCWSTR) -> Result<Self, String> {
            let mut property = Self(VARIANT::default());
            unsafe { object.Get(name, 0, &mut property.0, None, None) }.map_err(wmi_error)?;
            Ok(property)
        }

        fn kind(&self) -> VARENUM {
            // The VARIANT tag determines which union arm may be read.
            unsafe { self.0.Anonymous.Anonymous.vt }
        }

        fn string(&self) -> Result<String, String> {
            if self.kind() != VT_BSTR {
                return Err("Windows returned an invalid panel identifier type.".into());
            }
            // BSTR is length-prefixed. Do not use a NUL-terminated converted
            // string or lossy UTF-16: either could collapse malformed
            // metadata onto a different panel's valid identity.
            let raw: &BSTR = unsafe { &self.0.Anonymous.Anonymous.Anonymous.bstrVal };
            if raw.is_empty() || raw.len() > 4096 {
                return Err("Windows returned an invalid panel identifier length.".into());
            }
            let text = String::from_utf16(raw)
                .map_err(|_| "Windows returned an invalid panel identifier.")?;
            if text.chars().any(char::is_control) {
                return Err("Windows returned a malformed panel identifier.".into());
            }
            Ok(text)
        }

        fn brightness(&self) -> Result<u32, String> {
            // CurrentBrightness is CIM uint8 (VT_UI1). Coercing boolean,
            // floating-point or numeric-string metadata could make an
            // unsupported control falsely appear to be at a valid level.
            if self.kind() != VT_UI1 {
                return Err("Windows returned an invalid panel brightness type.".into());
            }
            Ok(u32::from(unsafe {
                self.0.Anonymous.Anonymous.Anonymous.bVal
            }))
        }

        fn method_status(&self) -> Result<u32, String> {
            // WMI's CIM uint32 uses VT_I4 (the same 32-bit pattern);
            // also accept an explicitly unsigned 32-bit variant.
            match self.kind() {
                VT_I4 => Ok(unsafe { self.0.Anonymous.Anonymous.Anonymous.lVal as u32 }),
                VT_UI4 => Ok(unsafe { self.0.Anonymous.Anonymous.Anonymous.ulVal }),
                _ => Err("Windows returned an invalid panel method result type.".into()),
            }
        }

        fn levels(&self) -> Result<Vec<u8>, String> {
            if self.kind().0 != (VT_ARRAY.0 | VT_UI1.0) {
                return Err("Windows returned an invalid panel brightness level type.".into());
            }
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

    #[cfg(test)]
    #[test]
    fn panel_metadata_rejects_coerced_numbers_and_truncated_identifiers() {
        use windows::Win32::System::Variant::VT_R8;
        let make = |vt, value| {
            Property(VARIANT {
                Anonymous: VARIANT_0 {
                    Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                        vt,
                        Anonymous: value,
                        ..Default::default()
                    }),
                },
            })
        };
        let current = make(VT_UI1, VARIANT_0_0_0 { bVal: 50 });
        assert_eq!(current.brightness(), Ok(50));
        assert!(current.method_status().is_err());
        assert!(current.levels().is_err());
        let float = make(VT_R8, VARIANT_0_0_0 { dblVal: 0.0 });
        assert!(float.brightness().is_err());
        assert!(float.method_status().is_err());
        let malformed = make(
            VT_BSTR,
            VARIANT_0_0_0 {
                bstrVal: ManuallyDrop::new(BSTR::from_wide(&[65, 0, 66])),
            },
        );
        assert!(malformed.string().is_err());
        assert!(malformed.brightness().is_err());
        let valid = make(
            VT_BSTR,
            VARIANT_0_0_0 {
                bstrVal: ManuallyDrop::new(BSTR::from("DISPLAY\\panel_0")),
            },
        );
        assert_eq!(valid.string(), Ok("DISPLAY\\panel_0".into()));
        assert_eq!(
            make(VT_I4, VARIANT_0_0_0 { lVal: 0 }).method_status(),
            Ok(0)
        );
        assert_eq!(
            make(VT_I4, VARIANT_0_0_0 { lVal: -1 }).method_status(),
            Ok(u32::MAX)
        );
        assert_eq!(
            make(VT_UI4, VARIANT_0_0_0 { ulVal: 7 }).method_status(),
            Ok(7)
        );
    }

    fn wmi_error(error: windows::core::Error) -> String {
        format!("Windows could not access the panel brightness ({error}).")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linked_write_requires_the_read_brightness_baseline_to_remain_current() {
        assert!(verify_brightness_baseline(Some(50), 50).is_ok());
        assert!(verify_brightness_baseline(Some(50), 70).is_err());
        assert!(verify_brightness_baseline(None, 70).is_ok());
    }

    #[test]
    fn scales_ddc_values_with_a_non_percent_maximum() {
        let value = ContinuousValue::new(128, 255).unwrap();
        assert_eq!(value.raw_from_percent(0), 0);
        assert_eq!(value.raw_from_percent(50), 128);
        assert_eq!(value.raw_from_percent(100), 255);
        assert_eq!(value.percent(), 50);
    }

    #[test]
    fn ignored_continuous_write_is_not_counted_as_success_but_rounding_is() {
        let before = ContinuousValue::new(50, 100).unwrap();
        assert!(
            ContinuousValue::new(50, 100)
                .unwrap()
                .confirmed_percent(before, 75)
                .is_err()
        );
        assert_eq!(
            ContinuousValue::new(74, 100)
                .unwrap()
                .confirmed_percent(before, 75),
            Ok(74)
        );
        assert_eq!(
            ContinuousValue::new(75, 100)
                .unwrap()
                .confirmed_percent(before, 75),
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
