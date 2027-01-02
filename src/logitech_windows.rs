//! Conservative native Logitech battery transport. Original implementation of
//! Logitech's public Unifying/HID++ specifications and Windows HID APIs.
//! No raw keyboard/mouse collections, setting changes or pairing commands.
//! https://lekensteyn.nl/files/logitech/logitech_hidpp10_specification_for_Unifying_Receivers.pdf
//! https://github.com/Logitech/cpg-docs/blob/master/hidpp20/README.rst
//! https://github.com/Logitech/fw_updates/blob/master/RQR12/RQR12.09/RQR12.09_B0030.txt
//! https://learn.microsoft.com/windows-hardware/drivers/hid/opening-hid-collections
//! The newer receiver read-only pairing layouts are independently documented
//! protocol observations (not an official Logitech specification):
//! https://openlogi.org/hidpp/receivers
//! Direct FF43 collection evidence (Windows device reports, not vendor spec):
//! https://github.com/hex-dump/perihub/blob/main/docs/protocols/logitech-usb-hidpp.md
use crate::logitech_protocol::{BatteryReading, ReplyMatch, Report, Request};
use crate::peripherals::{
    BatterySource, ConnectionStatus, DeviceCategory, PeripheralDevice, Transport,
};

const VID: u16 = 0x046d;
const UNIFYING: u16 = 0xc52b;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReceiverFamily {
    OriginalUnifying,
    Unifying,
    Bolt,
    Nano,
    Lightspeed,
}
impl ReceiverFamily {
    fn label(self) -> &'static str {
        match self {
            Self::OriginalUnifying | Self::Unifying => "Unifying",
            Self::Bolt => "Bolt",
            Self::Nano => "Nano",
            Self::Lightspeed => "LIGHTSPEED",
        }
    }
}
// C539 (G903/G903 HERO) is a Unifying-compatible LIGHTSPEED receiver,
// not a Bolt receiver. Its read-only pairing records use the standard
// 0x20/0x30 slot register layout, as observed in Solaar's receiver code.
fn standard_pairing(pid: u16) -> bool {
    matches!(pid, UNIFYING | 0xc539)
}
// C539 is a single-slot LIGHTSPEED receiver in public G903 reports.
// Avoid timing out against five nonexistent records after the only slot.
// https://github.com/pwr-Solaar/Solaar/issues/3205
fn receiver_slots(pid: u16) -> std::ops::RangeInclusive<u8> {
    1..=if pid == 0xc539 { 1 } else { 6 }
}
fn receiver_family(pid: u16) -> Option<ReceiverFamily> {
    match pid {
        UNIFYING => Some(ReceiverFamily::OriginalUnifying),
        0xc532 => Some(ReceiverFamily::Unifying),
        0xc548 => Some(ReceiverFamily::Bolt),
        0xc534 | 0xc537 | 0xc53e => Some(ReceiverFamily::Nano),
        0xc539 | 0xc53a | 0xc53f | 0xc541 | 0xc547 | 0xc54d => Some(ReceiverFamily::Lightspeed),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Shape {
    report: Report,
    usage_page: u16,
    usage: u16,
    bytes: usize,
    report_id: u8,
}

// The vendor's Unifying spec §6 describes these two exact collections.
fn shape(vid: u16, page: u16, usage: u16, input: u16, output: u16, feature: u16) -> Option<Shape> {
    if vid != VID || feature != 0 || input != output {
        return None;
    }
    let (report, report_id, bytes) = match (page, usage, input) {
        (0xff00, 1, 7) => (Report::Short, 0x10, 7),
        (0xff00, 2, 20) | (0xff43, 0x0202 | 0x0602, 20) => (Report::Long, 0x11, 20),
        _ => return None,
    };
    Some(Shape {
        report,
        usage_page: page,
        usage,
        bytes,
        report_id,
    })
}

fn direct_peripheral<'a>(
    rows: &'a [PeripheralDevice],
    container: &str,
    pid: u16,
    product: &str,
) -> Option<&'a PeripheralDevice> {
    // Unknown receiver families are not direct devices. Require independent
    // Windows container evidence and a direct device indication: Bluetooth
    // transport or an explicit mouse/keyboard/trackball USB product string.
    if receiver_family(pid).is_some() || pid == 0xc232 {
        return None;
    }
    let product = product.to_ascii_lowercase();
    if ["receiver", "dongle", "transceiver", "bootloader", "dfu"]
        .iter()
        .any(|s| product.contains(s))
    {
        return None;
    }
    let row = rows.iter().find(|d| {
        d.is_connected()
            && matches!(d.category, DeviceCategory::Mouse | DeviceCategory::Keyboard)
            && d.container_id
                .as_deref()
                .is_some_and(|id| id.trim_matches(['{', '}']).eq_ignore_ascii_case(container))
    })?;
    if row.transport == Transport::Bluetooth
        || (row.transport == Transport::Usb
            && ["mouse", "keyboard", "trackball"]
                .iter()
                .any(|s| product.contains(s)))
    {
        Some(row)
    } else {
        None
    }
}

// Newer HID++ shapes are direct-only. Confirm transport and actual Windows
// input-container category independently, plus either a positive product
// description or the exact product IDs reported in firsthand captures.
fn direct_shape_peripheral<'a>(
    rows: &'a [PeripheralDevice],
    container: &str,
    pid: u16,
    product: &str,
    shape: Shape,
) -> Option<&'a PeripheralDevice> {
    if shape.usage_page == 0xff00 {
        return direct_peripheral(rows, container, pid, product);
    }
    if receiver_family(pid).is_some() || pid == 0xc232 || shape.usage_page != 0xff43 {
        return None;
    }
    let product = product.to_ascii_lowercase();
    if [
        "receiver",
        "dongle",
        "transceiver",
        "bootloader",
        "dfu",
        "virtual",
    ]
    .iter()
    .any(|s| product.contains(s))
    {
        return None;
    }
    let row = rows.iter().find(|d| {
        d.is_connected()
            && matches!(d.category, DeviceCategory::Mouse | DeviceCategory::Keyboard)
            && d.container_id
                .as_deref()
                .is_some_and(|id| id.trim_matches(['{', '}']).eq_ignore_ascii_case(container))
    })?;
    let described = match row.category {
        DeviceCategory::Mouse => product.contains("mouse") || product.contains("trackball"),
        DeviceCategory::Keyboard => product.contains("keyboard"),
        _ => false,
    };
    match (shape.usage, row.transport, row.category) {
        (0x0202, Transport::Bluetooth, DeviceCategory::Mouse) if described || pid == 0xb02a => {
            Some(row)
        }
        (0x0202, Transport::Bluetooth, DeviceCategory::Keyboard)
            if described || matches!(pid, 0xb369 | 0xb390) =>
        {
            Some(row)
        }
        (0x0602, Transport::Usb, DeviceCategory::Mouse) if described => Some(row),
        (0x0602, Transport::Usb, DeviceCategory::Keyboard)
            if described || matches!(pid, 0xc339 | 0xc33f | 0xc335) =>
        {
            Some(row)
        }
        _ => None,
    }
}

// Some verified direct BLE endpoints answer a request addressed to FF using
// index 00. Translate this documented alias only after exact tuple/nonce
// matching; lock the observed index for subsequent requests in that probe.
fn direct_ble_reply(request: &Request, response: &[u8], observed: Option<u8>) -> Option<Vec<u8>> {
    let actual = *response.get(1)?;
    if request.bytes().get(1) != Some(&0xff)
        || !matches!(actual, 0 | 0xff)
        || observed.is_some_and(|v| v != actual)
        || (observed.is_none() && (request.bytes()[2] != 0 || request.bytes()[3] >> 4 != 1))
    {
        return None;
    }
    let mut canonical = response.to_vec();
    canonical[1] = 0xff;
    match request.classify(&canonical) {
        ReplyMatch::Matched => Some(canonical),
        // Before an index is established, only a correctly echoed ping can
        // establish it. An error cannot authenticate an alternate index.
        ReplyMatch::Error(_) if observed.is_some() => Some(canonical),
        _ => None,
    }
}

// Receiver-local GET_LONG_REGISTER only. Slot information is read before any
// device-specific HID++ 2.0 command; there is no speculative battery sweep.
fn receiver_read(slot: u8, base: u8) -> Option<[u8; 7]> {
    if !(1..=6).contains(&slot) || !matches!(base, 0x20 | 0x30 | 0x40) {
        return None;
    }
    Some([0x10, 0xff, 0x83, 0xb5, base + slot - 1, 0, 0])
}
fn receiver_reply(request: &[u8; 7], response: &[u8]) -> bool {
    response.len() == 20 && response[0] == 0x11 && response[1..5] == request[1..5]
}
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct Paired {
    wpid: u16,
    category: DeviceCategory,
}
fn paired_slot(slot: u8, response: &[u8]) -> Option<Paired> {
    if !receiver_reply(&receiver_read(slot, 0x20)?, response) {
        return None;
    }
    let wpid = u16::from_be_bytes([response[7], response[8]]);
    let category = match response[11] {
        1 => DeviceCategory::Keyboard,
        2 | 8 => DeviceCategory::Mouse,
        _ => return None,
    };
    if wpid == 0 || wpid == u16::MAX {
        return None;
    }
    Some(Paired { wpid, category })
}
fn paired_serial(slot: u8, response: &[u8]) -> Option<u32> {
    if !receiver_reply(&receiver_read(slot, 0x30)?, response) {
        return None;
    }
    let serial = u32::from_be_bytes(response[5..9].try_into().ok()?);
    if serial == 0 || serial == u32::MAX {
        None
    } else {
        Some(serial)
    }
}
fn paired_name(slot: u8, response: &[u8]) -> Option<String> {
    if !receiver_reply(&receiver_read(slot, 0x40)?, response) {
        return None;
    }
    let len = response[5] as usize;
    if !(1..=14).contains(&len) {
        return None;
    }
    let name = std::str::from_utf8(&response[6..6 + len]).ok()?.trim();
    if name.is_empty() || name.chars().any(char::is_control) {
        None
    } else {
        Some(name.into())
    }
}
// The independent public receiver protocol describes one-based 0x5N slots
// with device flags, little-endian WPID, and four opaque unit-ID bytes. Bolt
// alone documents the 0x6N codename getter. No trigger/notification writes.
fn compatible_read(family: ReceiverFamily, slot: u8, name: bool) -> Option<[u8; 7]> {
    if !(1..=6).contains(&slot)
        || family == ReceiverFamily::OriginalUnifying
        || (name && family != ReceiverFamily::Bolt)
    {
        return None;
    }
    Some([
        0x10,
        0xff,
        0x83,
        0xb5,
        if name { 0x60 | slot } else { 0x50 | slot },
        u8::from(name),
        0,
    ])
}
fn compatible_identity(family: ReceiverFamily, slot: u8, response: &[u8]) -> Option<(Paired, u32)> {
    if !receiver_reply(&compatible_read(family, slot, false)?, response) {
        return None;
    }
    let info = response[5];
    // Do not probe a slot with an indicated inactive link; the correlated live
    // battery reply is the final connection evidence, not cached metadata.
    if info & 0x40 != 0 {
        return None;
    }
    let category = match info & 0x0f {
        1 => DeviceCategory::Keyboard,
        2 => DeviceCategory::Mouse,
        8 if family == ReceiverFamily::Bolt => DeviceCategory::Mouse,
        6 if family != ReceiverFamily::Bolt => DeviceCategory::Mouse,
        _ => return None,
    };
    let wpid = u16::from_le_bytes([response[6], response[7]]);
    // Preserve the opaque byte sequence (no serial-number interpretation).
    let unit = u32::from_be_bytes(response[8..12].try_into().ok()?);
    if wpid == 0 || wpid == u16::MAX || unit == 0 || unit == u32::MAX {
        return None;
    }
    Some((Paired { wpid, category }, unit))
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PairingLayout {
    Standard,
    Compatible,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PairingIdentity {
    layout: PairingLayout,
    paired: Paired,
    unit: u32,
}

// Receiver-local reads only, on the already validated collection. The same
// layout must establish the identity both before and after a battery query.
fn exact_pairing(
    layout: PairingLayout,
    family: ReceiverFamily,
    slot: u8,
    mut read: impl FnMut([u8; 7]) -> Option<Vec<u8>>,
) -> Option<PairingIdentity> {
    let (paired, unit) = match layout {
        PairingLayout::Standard => (
            paired_slot(slot, &read(receiver_read(slot, 0x20)?)?)?,
            paired_serial(slot, &read(receiver_read(slot, 0x30)?)?)?,
        ),
        PairingLayout::Compatible => {
            compatible_identity(family, slot, &read(compatible_read(family, slot, false)?)?)?
        }
    };
    Some(PairingIdentity {
        layout,
        paired,
        unit,
    })
}

// Both standard Unifying records and the newer compatible 0x5N pairing
// record have public documentation for LIGHTSPEED. C539 prefers the standard
// records. If those cannot establish identity, try the previously supported
// read-only 0x5N record once. Never switch layouts after a live battery query,
// and do not proceed if a partial standard record disagrees on WPID/category.
fn choose_pairing(
    pid: u16,
    family: ReceiverFamily,
    slot: u8,
    mut read: impl FnMut([u8; 7]) -> Option<Vec<u8>>,
) -> Option<PairingIdentity> {
    if !standard_pairing(pid) {
        return exact_pairing(PairingLayout::Compatible, family, slot, read);
    }
    let paired = receiver_read(slot, 0x20)
        .and_then(&mut read)
        .and_then(|response| paired_slot(slot, &response));
    if let Some(paired) = paired
        && let Some(unit) = receiver_read(slot, 0x30)
            .and_then(&mut read)
            .and_then(|response| paired_serial(slot, &response))
    {
        return Some(PairingIdentity {
            layout: PairingLayout::Standard,
            paired,
            unit,
        });
    }
    if pid != 0xc539 {
        return None;
    }
    let alternate = exact_pairing(PairingLayout::Compatible, family, slot, read)?;
    if paired.is_some_and(|part| part != alternate.paired) {
        return None;
    }
    Some(alternate)
}

fn bolt_name(slot: u8, response: &[u8]) -> Option<String> {
    if !receiver_reply(
        &compatible_read(ReceiverFamily::Bolt, slot, true)?,
        response,
    ) {
        return None;
    }
    let len = response[6] as usize;
    if !(1..=13).contains(&len) {
        return None;
    }
    let name = std::str::from_utf8(&response[7..7 + len]).ok()?.trim();
    if name.is_empty() || name.chars().any(char::is_control) {
        None
    } else {
        Some(name.into())
    }
}
fn receiver_row(
    family: ReceiverFamily,
    container: &str,
    slot: u8,
    paired: Paired,
    serial: u32,
    name: Option<String>,
    reading: BatteryReading,
) -> PeripheralDevice {
    let name = name
        .or_else(|| match (family, paired.wpid, paired.category) {
            (ReceiverFamily::Lightspeed, 0x4067, DeviceCategory::Mouse) => {
                Some("G903 LIGHTSPEED".into())
            }
            (ReceiverFamily::Lightspeed, 0x4087, DeviceCategory::Mouse) => {
                Some("G903 LIGHTSPEED HERO".into())
            }
            _ => None,
        })
        .unwrap_or_else(|| {
            format!(
                "Logitech wireless {}",
                paired.category.label().to_lowercase()
            )
        });
    PeripheralDevice {
        id: format!(
            "logitech-{}:{container}:{slot}:{:04x}:{serial:08x}",
            family.label().to_ascii_lowercase(),
            paired.wpid
        ),
        container_id: None,
        name: format!("{name} · {} slot {slot}", family.label()),
        category: paired.category,
        transport: Transport::Wireless,
        connection: ConnectionStatus::Connected,
        battery: reading.percent,
        voltage_mv: reading.voltage_mv,
        source: if reading.estimated {
            BatterySource::LogitechVoltageEstimate
        } else {
            BatterySource::LogitechHidpp
        },
        charging: reading.charging,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
enum LightspeedDiagnostic {
    #[default]
    Collection,
    Access,
    Pairing,
    Readout,
    FeatureRead,
    InvalidReply,
    NoBatteryFeature,
    Revalidate,
    UnknownLevel,
}
impl LightspeedDiagnostic {
    fn text(self) -> &'static str {
        match self {
            Self::Collection => {
                "LIGHTSPEED C539 found, but the required short/long vendor HID collections were not verified."
            }
            Self::Access => {
                "LIGHTSPEED C539 vendor collections found, but shared query access failed."
            }
            Self::Pairing => {
                "LIGHTSPEED C539 accessible; no verified paired device identity answered."
            }
            Self::Readout => {
                "LIGHTSPEED C539 pairing verified; the device did not return a valid current battery report. Wake the device and refresh."
            }
            Self::FeatureRead => {
                "LIGHTSPEED C539 answered discovery, but a battery feature query failed or timed out. Wake the device and refresh."
            }
            Self::InvalidReply => {
                "LIGHTSPEED C539 returned unsupported or invalid HID++ battery data; no level was assumed."
            }
            Self::NoBatteryFeature => {
                "LIGHTSPEED C539 answered discovery, but exposed no supported battery feature."
            }
            Self::Revalidate => {
                "LIGHTSPEED C539 device answered, but pairing identity changed or could not be rechecked."
            }
            Self::UnknownLevel => {
                "LIGHTSPEED C539 returned a current battery response, but the battery level is unavailable."
            }
        }
    }

    fn note(self, receiver_seen: bool, valid_level: bool) -> Option<String> {
        (receiver_seen && !valid_level).then(|| self.text().into())
    }
}

#[cfg(windows)]
mod native {
    use super::*;
    use crate::logitech_protocol::{ProbeError, Target, probe, probe_with_ping_report};
    use std::{
        collections::BTreeMap,
        mem::{offset_of, size_of},
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
        ptr::{null, null_mut},
        sync::{
            Arc,
            atomic::{AtomicU8, AtomicUsize, Ordering},
        },
        thread,
        time::{Duration, Instant},
    };
    use windows_sys::{
        Win32::{
            Devices::{DeviceAndDriverInstallation::*, HumanInterfaceDevice::*, Properties::*},
            Foundation::*,
            Storage::FileSystem::*,
            System::{IO::*, Threading::CreateEventW},
        },
        core::GUID,
    };
    const GLOBAL: Duration = Duration::from_secs(5);
    const REQUEST: Duration = Duration::from_millis(250);
    const CLEANUP: Duration = Duration::from_millis(25);
    const SCAN_CAP: u32 = 256;
    static NONCE: AtomicU8 = AtomicU8::new(1);
    static REAPERS: AtomicUsize = AtomicUsize::new(0);
    struct DeviceSet(HDEVINFO);
    impl Drop for DeviceSet {
        fn drop(&mut self) {
            unsafe {
                SetupDiDestroyDeviceInfoList(self.0);
            }
        }
    }
    struct Preparsed(PHIDP_PREPARSED_DATA);
    impl Drop for Preparsed {
        fn drop(&mut self) {
            unsafe {
                HidD_FreePreparsedData(self.0);
            }
        }
    }
    fn handle(h: &OwnedHandle) -> HANDLE {
        h.as_raw_handle() as HANDLE
    }
    fn owned(h: HANDLE) -> Option<OwnedHandle> {
        if h.is_null() || h == INVALID_HANDLE_VALUE {
            None
        } else {
            Some(unsafe { OwnedHandle::from_raw_handle(h) })
        }
    }
    fn open(path: &[u16], access: u32, overlapped: bool) -> Option<OwnedHandle> {
        owned(unsafe {
            CreateFileW(
                path.as_ptr(),
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                null(),
                OPEN_EXISTING,
                if overlapped { FILE_FLAG_OVERLAPPED } else { 0 },
                null_mut(),
            )
        })
    }
    fn guid_text(g: GUID) -> String {
        format!(
            "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            g.data1,
            g.data2,
            g.data3,
            g.data4[0],
            g.data4[1],
            g.data4[2],
            g.data4[3],
            g.data4[4],
            g.data4[5],
            g.data4[6],
            g.data4[7]
        )
    }
    fn inspect(h: &OwnedHandle) -> Option<(u16, Shape)> {
        let mut a = HIDD_ATTRIBUTES {
            Size: size_of::<HIDD_ATTRIBUTES>() as u32,
            ..Default::default()
        };
        if !unsafe { HidD_GetAttributes(handle(h), &mut a) } || a.VendorID != VID {
            return None;
        }
        let mut p = 0;
        if !unsafe { HidD_GetPreparsedData(handle(h), &mut p) } || p == 0 {
            return None;
        }
        let p = Preparsed(p);
        let mut c = HIDP_CAPS::default();
        if unsafe { HidP_GetCaps(p.0, &mut c) } != HIDP_STATUS_SUCCESS {
            return None;
        }
        let s = shape(
            a.VendorID,
            c.UsagePage,
            c.Usage,
            c.InputReportByteLength,
            c.OutputReportByteLength,
            c.FeatureReportByteLength,
        )?;
        // Prove all input/output data capabilities use the single documented
        // report ID and vendor page, never mixed mouse/keyboard collections.
        for (kind, buttons, values) in [
            (HidP_Input, c.NumberInputButtonCaps, c.NumberInputValueCaps),
            (
                HidP_Output,
                c.NumberOutputButtonCaps,
                c.NumberOutputValueCaps,
            ),
        ] {
            if buttons > 64 || values > 64 || (buttons == 0 && values == 0) {
                return None;
            }
            if buttons > 0 {
                let mut list = vec![HIDP_BUTTON_CAPS::default(); buttons as usize];
                let mut n = buttons;
                if unsafe { HidP_GetButtonCaps(kind, list.as_mut_ptr(), &mut n, p.0) }
                    != HIDP_STATUS_SUCCESS
                    || n != buttons
                    || list
                        .iter()
                        .any(|v| v.ReportID != s.report_id || v.UsagePage != s.usage_page)
                {
                    return None;
                }
            }
            if values > 0 {
                let mut list = vec![HIDP_VALUE_CAPS::default(); values as usize];
                let mut n = values;
                if unsafe { HidP_GetValueCaps(kind, list.as_mut_ptr(), &mut n, p.0) }
                    != HIDP_STATUS_SUCCESS
                    || n != values
                    || list.iter().any(|v| {
                        v.ReportID != s.report_id || v.UsagePage != s.usage_page || v.BitSize != 8
                    })
                {
                    return None;
                }
            }
        }
        Some((a.ProductID, s))
    }
    #[derive(Clone)]
    struct Endpoint {
        path: Vec<u16>,
        pid: u16,
        shape: Shape,
        product: String,
    }
    fn enumerate(
        deadline: Instant,
        active: &dyn Fn() -> bool,
    ) -> Result<(BTreeMap<String, Vec<Endpoint>>, bool), String> {
        if !active() {
            return Err("Peripheral scan canceled".into());
        }
        let mut guid = GUID::default();
        unsafe { HidD_GetHidGuid(&mut guid) };
        let set = unsafe {
            SetupDiGetClassDevsW(
                &guid,
                null(),
                null_mut(),
                DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
            )
        };
        if set == -1 {
            return Err("Windows HID inventory unavailable".into());
        }
        let set = DeviceSet(set);
        let mut candidates: BTreeMap<String, Vec<Endpoint>> = BTreeMap::new();
        let mut c539_seen = false;
        for i in 0..SCAN_CAP {
            if !active() {
                return Err("Peripheral scan canceled".into());
            }
            if Instant::now() >= deadline {
                break;
            }
            let mut iface = SP_DEVICE_INTERFACE_DATA {
                cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
                ..Default::default()
            };
            if unsafe { SetupDiEnumDeviceInterfaces(set.0, null(), &guid, i, &mut iface) } == 0 {
                if unsafe { GetLastError() } == ERROR_NO_MORE_ITEMS {
                    break;
                }
                return Err("Windows HID inventory could not be read".into());
            }
            let mut required = 0u32;
            unsafe {
                SetupDiGetDeviceInterfaceDetailW(
                    set.0,
                    &iface,
                    null_mut(),
                    0,
                    &mut required,
                    null_mut(),
                );
            }
            if required < (size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32)
                || required > 65536
            {
                continue;
            }
            // Native-aligned backing memory; DevicePath begins at its actual C offset.
            let mut detail = vec![0usize; (required as usize).div_ceil(size_of::<usize>())];
            let ptr = detail
                .as_mut_ptr()
                .cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
            unsafe {
                (*ptr).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
            }
            let mut dev = SP_DEVINFO_DATA {
                cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
                ..Default::default()
            };
            if unsafe {
                SetupDiGetDeviceInterfaceDetailW(
                    set.0,
                    &iface,
                    ptr,
                    required,
                    &mut required,
                    &mut dev,
                )
            } == 0
            {
                continue;
            }
            let offset = offset_of!(SP_DEVICE_INTERFACE_DETAIL_DATA_W, DevicePath);
            if required as usize <= offset || required as usize > detail.len() * size_of::<usize>()
            {
                continue;
            }
            let path = unsafe {
                std::slice::from_raw_parts(
                    detail.as_ptr().cast::<u8>().add(offset).cast::<u16>(),
                    (required as usize - offset) / 2,
                )
            };
            let Some(n) = path.iter().position(|&v| v == 0) else {
                continue;
            };
            let path = path[..=n].to_vec();
            let text = String::from_utf16_lossy(&path[..n]).to_ascii_lowercase();
            // This prefilter avoids even opening metadata handles for unrelated
            // hardware. HID attributes independently verify the manufacturer.
            if !text.contains("vid_046d")
                && !text.contains("vid&0002046d")
                && !text.contains("vid&0001046d")
            {
                continue;
            }
            // Non-identifying diagnostic: the receiver may be present but
            // fail the strict collection gate or access check.
            c539_seen |= text.contains("vid_046d&pid_c539");
            if !active() {
                return Err("Peripheral scan canceled".into());
            }
            let Some(meta) = open(&path, 0, false) else {
                continue;
            };
            let Some((pid, shape)) = inspect(&meta) else {
                continue;
            };
            let mut id = GUID::default();
            let mut kind = 0;
            let mut bytes = 0;
            if unsafe {
                SetupDiGetDevicePropertyW(
                    set.0,
                    &dev,
                    &DEVPKEY_Device_ContainerId,
                    &mut kind,
                    (&mut id as *mut GUID).cast(),
                    size_of::<GUID>() as u32,
                    &mut bytes,
                    0,
                )
            } == 0
                || kind != DEVPROP_TYPE_GUID
                || bytes != size_of::<GUID>() as u32
            {
                continue;
            }
            let container = guid_text(id);
            if container == "00000000-0000-0000-0000-000000000000" {
                continue;
            }
            let mut product = [0u16; 256];
            let product = if unsafe {
                HidD_GetProductString(
                    handle(&meta),
                    product.as_mut_ptr().cast(),
                    (product.len() * 2) as u32,
                )
            } {
                let end = product
                    .iter()
                    .position(|&v| v == 0)
                    .unwrap_or(product.len());
                String::from_utf16_lossy(&product[..end])
            } else {
                String::new()
            };
            candidates.entry(container).or_default().push(Endpoint {
                path,
                pid,
                shape,
                product,
            });
        }
        Ok((candidates, c539_seen))
    }
    // Each pending OS operation owns its buffer/event/file until completion.
    // A noncooperative kernel cancellation transfers ownership to a single
    // bounded-count cleanup thread, never frees an in-flight OVERLAPPED.
    struct Pending {
        file: Arc<OwnedHandle>,
        _event: OwnedHandle,
        overlapped: OVERLAPPED,
        buffer: Vec<u8>,
    }
    // All fields are owned, pointers target the same stable Box allocation and
    // Windows HANDLEs support cross-thread completion/cancellation.
    unsafe impl Send for Pending {}
    struct Operation(Option<Box<Pending>>);
    impl Operation {
        fn start(file: Arc<OwnedHandle>, bytes: Vec<u8>, write: bool) -> Option<Self> {
            let event = owned(unsafe { CreateEventW(null(), 1, 0, null()) })?;
            let mut p = Box::new(Pending {
                file,
                _event: event,
                overlapped: OVERLAPPED::default(),
                buffer: bytes,
            });
            p.overlapped.hEvent = handle(&p._event);
            let ok = unsafe {
                if write {
                    WriteFile(
                        handle(&p.file),
                        p.buffer.as_ptr(),
                        p.buffer.len() as u32,
                        null_mut(),
                        &mut p.overlapped,
                    )
                } else {
                    ReadFile(
                        handle(&p.file),
                        p.buffer.as_mut_ptr(),
                        p.buffer.len() as u32,
                        null_mut(),
                        &mut p.overlapped,
                    )
                }
            };
            if ok == 0 && unsafe { GetLastError() } != ERROR_IO_PENDING {
                return None;
            }
            Some(Self(Some(p)))
        }
        fn complete(&mut self) -> Option<Result<Vec<u8>, ()>> {
            let p = self.0.as_ref()?;
            let mut bytes = 0;
            let ok = unsafe { GetOverlappedResult(handle(&p.file), &p.overlapped, &mut bytes, 0) };
            if ok == 0 && unsafe { GetLastError() } == ERROR_IO_INCOMPLETE {
                return None;
            }
            let mut p = self.0.take().expect("pending");
            if ok == 0 || bytes as usize > p.buffer.len() {
                return Some(Err(()));
            }
            p.buffer.truncate(bytes as usize);
            Some(Ok(std::mem::take(&mut p.buffer)))
        }
    }
    impl Drop for Operation {
        fn drop(&mut self) {
            let Some(p) = self.0.take() else {
                return;
            };
            unsafe {
                CancelIoEx(handle(&p.file), &p.overlapped);
            }
            let until = Instant::now() + CLEANUP;
            let mut op = Operation(Some(p));
            while Instant::now() < until {
                if op.complete().is_some() {
                    return;
                }
                thread::sleep(Duration::from_millis(1));
            }
            let Some(p) = op.0.take() else {
                return;
            };
            REAPERS.fetch_add(1, Ordering::AcqRel);
            let raw = Box::into_raw(p) as usize;
            // If thread creation itself fails, keep the pinned buffer/handle alive
            // and fail closed on future scans rather than release in-flight memory.
            let _ = thread::Builder::new()
                .name("logitech-cancel".into())
                .spawn(move || {
                    let p = unsafe { Box::from_raw(raw as *mut Pending) };
                    let mut bytes = 0;
                    unsafe {
                        GetOverlappedResult(handle(&p.file), &p.overlapped, &mut bytes, 1);
                    }
                    drop(p);
                    REAPERS.fetch_sub(1, Ordering::AcqRel);
                });
        }
    }
    struct Io<'a> {
        short: Option<Arc<OwnedHandle>>,
        long: Arc<OwnedHandle>,
        deadline: Instant,
        active: &'a dyn Fn() -> bool,
    }
    impl<'a> Io<'a> {
        fn new(
            short: Option<&Endpoint>,
            long: &Endpoint,
            deadline: Instant,
            active: &'a dyn Fn() -> bool,
        ) -> Option<Self> {
            let checked = |e: &Endpoint| {
                if !active() {
                    return None;
                }
                let h = open(&e.path, GENERIC_READ | GENERIC_WRITE, true)?;
                let (pid, shape) = inspect(&h)?;
                if pid == e.pid && shape == e.shape {
                    Some(Arc::new(h))
                } else {
                    None
                }
            };
            let short = match short {
                Some(e) => Some(checked(e)?),
                None => None,
            };
            let long = checked(long)?;
            Some(Self {
                short,
                long,
                deadline,
                active,
            })
        }
        fn exchange(&self, request: &[u8], matching: impl Fn(&[u8]) -> bool) -> Option<Vec<u8>> {
            if !(self.active)()
                || REAPERS.load(Ordering::Acquire) != 0
                || Instant::now() >= self.deadline
            {
                return None;
            }
            let deadline = self.deadline.min(Instant::now() + REQUEST);
            let writer = match (request.first(), request.len()) {
                (Some(0x10), 7) => Arc::clone(self.short.as_ref()?),
                (Some(0x11), 20) => Arc::clone(&self.long),
                _ => return None,
            };
            // Arm both documented vendor-only collections before write; some
            // devices answer a long request using a legitimate short report.
            let mut reads: Vec<(Arc<OwnedHandle>, usize, Operation)> = Vec::new();
            for (file, size) in self
                .short
                .iter()
                .map(|h| (h, 7))
                .chain(std::iter::once((&self.long, 20)))
            {
                if !(self.active)() {
                    return None;
                }
                reads.push((
                    Arc::clone(file),
                    size,
                    Operation::start(Arc::clone(file), vec![0; size], false)?,
                ));
            }
            // Discard only already-completed reports on our newly opened
            // file queues before sending. Never flush another driver's queue.
            // The bounded drain avoids accepting buffered replies as current.
            for (file, size, read) in &mut reads {
                for n in 0..=32 {
                    if !(self.active)() || Instant::now() >= deadline {
                        return None;
                    }
                    match read.complete() {
                        Some(result) => {
                            let _ = result.ok()?;
                            if n == 32 {
                                return None;
                            }
                            *read = Operation::start(Arc::clone(file), vec![0; *size], false)?;
                        }
                        None => break,
                    }
                }
            }
            if !(self.active)() {
                return None;
            }
            let mut write = Operation::start(writer, request.to_vec(), true)?;
            loop {
                if !(self.active)() || Instant::now() >= deadline {
                    return None;
                }
                if let Some(result) = write.complete() {
                    if result.ok()?.len() != request.len() {
                        return None;
                    }
                    break;
                }
                thread::sleep(Duration::from_millis(1));
            }
            while (self.active)() && Instant::now() < deadline {
                for (file, size, read) in &mut reads {
                    if let Some(result) = read.complete() {
                        let bytes = result.ok()?;
                        if matching(&bytes) {
                            return Some(bytes);
                        }
                        *read = Operation::start(Arc::clone(file), vec![0; *size], false)?;
                    }
                }
                thread::sleep(Duration::from_millis(2));
            }
            None
        }
        fn probe(
            &self,
            target: Target,
            direct_ble: bool,
            c539: bool,
        ) -> Result<Option<BatteryReading>, LightspeedDiagnostic> {
            let nonce = loop {
                let current = NONCE.load(Ordering::Relaxed);
                if NONCE
                    .compare_exchange_weak(
                        current,
                        current.wrapping_add(1).max(1),
                        Ordering::Relaxed,
                        Ordering::Relaxed,
                    )
                    .is_ok()
                {
                    break current;
                }
            };
            let mut observed = None;
            let mut calls = 0;
            let exchange = |r: &Request| {
                calls += 1;
                if direct_ble && target == Target::Direct {
                    let raw = self.exchange(r.bytes(), |bytes| {
                        direct_ble_reply(r, bytes, observed).is_some()
                    })?;
                    let canonical = direct_ble_reply(r, &raw, observed)?;
                    observed = Some(raw[1]);
                    Some(canonical)
                } else {
                    self.exchange(r.bytes(), |bytes| {
                        !matches!(r.classify(bytes), ReplyMatch::Unmatched)
                    })
                }
            };
            // C539's actual Windows G903 HERO capture uses a long HID++ ping.
            // Do not retry after timeout, and retain the exact pairing checks.
            let result = if c539 {
                probe_with_ping_report(target, Report::Long, Report::Long, nonce, exchange)
            } else {
                probe(target, Report::Long, nonce, exchange)
            };
            result.map_err(|error| match error {
                ProbeError::UnsupportedProtocol
                | ProbeError::InvalidResponse
                | ProbeError::Unmatched => LightspeedDiagnostic::InvalidReply,
                _ if calls > 1 => LightspeedDiagnostic::FeatureRead,
                _ => LightspeedDiagnostic::Readout,
            })
        }
        fn receiver_info(&self, request: [u8; 7]) -> Option<Vec<u8>> {
            let result = self.exchange(&request, |b| {
                receiver_reply(&request, b)
                    || (b.len() == 7 && b[..5] == [0x10, 0xff, 0x8f, 0x83, 0xb5])
            })?;
            receiver_reply(&request, &result).then_some(result)
        }
    }
    pub fn scan(
        existing: &[PeripheralDevice],
        active: &dyn Fn() -> bool,
    ) -> Result<(Vec<PeripheralDevice>, Option<String>), String> {
        if !active() {
            return Err("Peripheral scan canceled".into());
        }
        if REAPERS.load(Ordering::Acquire) != 0 {
            return Err("Logitech device is still completing a canceled read".into());
        }
        let deadline = Instant::now() + GLOBAL;
        let (candidates, c539_seen) = enumerate(deadline, active)?;
        let mut c539_stage = LightspeedDiagnostic::default();
        let mut c539_valid_level = false;
        let mut rows = Vec::new();
        let mut attempted = false;
        // The user's validated C539 candidate must get its query budget
        // before unrelated devices consume the global bounded deadline.
        let mut candidates: Vec<_> = candidates.into_iter().collect();
        candidates.sort_by_key(|(_, endpoints)| !endpoints.iter().any(|e| e.pid == 0xc539));
        for (container, endpoints) in candidates {
            if !active() {
                return Err("Peripheral scan canceled".into());
            }
            if Instant::now() >= deadline {
                break;
            }
            // One exact long collection, optional one exact short, all from
            // the same physical container and same PID. Ambiguities fail closed.
            let long: Vec<_> = endpoints
                .iter()
                .filter(|e| e.shape.report == Report::Long)
                .collect();
            let short: Vec<_> = endpoints
                .iter()
                .filter(|e| e.shape.report == Report::Short)
                .collect();
            if long.len() != 1 || short.len() > 1 {
                continue;
            }
            let long = long[0];
            let short = short.first().copied();
            if short.is_some_and(|s| s.pid != long.pid) {
                continue;
            }
            if let Some(family) = receiver_family(long.pid) {
                if long.shape.usage_page != 0xff00
                    || short.is_none_or(|s| s.shape.usage_page != 0xff00)
                {
                    continue;
                }
                attempted = true;
                if long.pid == 0xc539 {
                    c539_stage = c539_stage.max(LightspeedDiagnostic::Access);
                }
                let Some(io) = Io::new(short, long, deadline, active) else {
                    continue;
                };
                if long.pid == 0xc539 {
                    c539_stage = c539_stage.max(LightspeedDiagnostic::Pairing);
                }
                // Exact single slot for C539; other supported models retain
                // at most six receiver-local record reads. No unknown slot
                // receives a device-targeted command.
                for slot in receiver_slots(long.pid) {
                    if !active() {
                        return Err("Peripheral scan canceled".into());
                    }
                    if Instant::now() >= deadline {
                        break;
                    }
                    let Some(identity) =
                        choose_pairing(long.pid, family, slot, |request| io.receiver_info(request))
                    else {
                        continue;
                    };
                    if long.pid == 0xc539 {
                        c539_stage = c539_stage.max(LightspeedDiagnostic::Readout);
                    }
                    // Known G903 products have independently verified model
                    // names. Skip optional name round-trips before critical
                    // battery/identity verification.
                    let name =
                        if long.pid == 0xc539 && matches!(identity.paired.wpid, 0x4067 | 0x4087) {
                            None
                        } else {
                            match identity.layout {
                                PairingLayout::Standard => receiver_read(slot, 0x40)
                                    .and_then(|request| io.receiver_info(request))
                                    .and_then(|reply| paired_name(slot, &reply)),
                                PairingLayout::Compatible => compatible_read(family, slot, true)
                                    .and_then(|request| io.receiver_info(request))
                                    .and_then(|reply| bolt_name(slot, &reply)),
                            }
                        };
                    let reading =
                        match io.probe(Target::ReceiverSlot(slot), false, long.pid == 0xc539) {
                            Ok(Some(reading)) => reading,
                            Ok(None) => {
                                if long.pid == 0xc539 {
                                    c539_stage = c539_stage.max(LightspeedDiagnostic::UnknownLevel);
                                }
                                continue;
                            }
                            Err(stage) => {
                                if long.pid == 0xc539 {
                                    c539_stage = c539_stage.max(stage);
                                }
                                continue;
                            }
                        };
                    if long.pid == 0xc539 {
                        c539_stage = c539_stage.max(LightspeedDiagnostic::Revalidate);
                    }
                    // Re-pairing can occur from another program during the
                    // scan. Recheck the very same receiver-local record layout;
                    // do not reselect an alternate layout after the live read.
                    if exact_pairing(identity.layout, family, slot, |request| {
                        io.receiver_info(request)
                    }) != Some(identity)
                    {
                        continue;
                    }
                    if long.pid == 0xc539 {
                        c539_valid_level |= reading.percent.is_some();
                        c539_stage = c539_stage.max(LightspeedDiagnostic::UnknownLevel);
                    }
                    rows.push(receiver_row(
                        family,
                        &container,
                        slot,
                        identity.paired,
                        identity.unit,
                        name,
                        reading,
                    ));
                }
            } else if let Some(existing) =
                direct_shape_peripheral(existing, &container, long.pid, &long.product, long.shape)
            {
                attempted = true;
                let is_ble = long.shape.usage_page == 0xff43 && long.shape.usage == 0x0202;
                let short = if long.shape.usage_page == 0xff43 {
                    None
                } else {
                    short
                };
                let Some(io) = Io::new(short, long, deadline, active) else {
                    continue;
                };
                if let Ok(Some(reading)) = io.probe(Target::Direct, is_ble, false) {
                    let mut row = existing.clone();
                    row.battery = reading.percent;
                    row.voltage_mv = reading.voltage_mv;
                    row.charging = reading.charging;
                    row.source = if reading.estimated {
                        BatterySource::LogitechVoltageEstimate
                    } else {
                        BatterySource::LogitechHidpp
                    };
                    rows.push(row);
                }
            }
        }
        let note = c539_stage.note(c539_seen, c539_valid_level);
        if rows.is_empty() && note.is_some() {
            Err(note.expect("C539 diagnostic"))
        } else if attempted && rows.is_empty() {
            Err("Device may be asleep, unsupported, or busy in vendor software".into())
        } else {
            // A valid Logitech keyboard must not hide a separate C539
            // failure, and the latter must not erase its good reading.
            Ok((rows, note))
        }
    }
}
#[cfg(windows)]
pub use native::scan;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_descriptor_only() {
        assert!(shape(VID, 0xff00, 1, 7, 7, 0).is_some());
        assert!(shape(VID, 0xff00, 2, 20, 20, 0).is_some());
        assert!(shape(VID, 0xff43, 0x0202, 20, 20, 0).is_some());
        assert!(shape(VID, 0xff43, 0x0602, 20, 20, 0).is_some());
        for (vid, page, usage, input, output, feature) in [
            (0xffff, 0xff00, 2, 20, 20, 0),
            (VID, 1, 2, 20, 20, 0),
            (VID, 0xff00, 1, 20, 20, 0),
            (VID, 0xff00, 2, 20, 7, 0),
            (VID, 0xff00, 2, 20, 20, 64),
            (VID, 0xff43, 2, 20, 20, 0),
            (VID, 0xff43, 0x0604, 64, 64, 0),
            (VID, 0xff43, 0x0202, 7, 7, 0),
            (VID, 0xff43, 0x0602, 20, 20, 1),
        ] {
            assert!(shape(vid, page, usage, input, output, feature).is_none());
        }
    }
    #[test]
    fn receiver_pairing_metadata_correlated_and_typed() {
        let mut r = [0u8; 20];
        r[..5].copy_from_slice(&[0x11, 0xff, 0x83, 0xb5, 0x20]);
        r[7] = 0x40;
        r[8] = 0x31;
        r[11] = 2;
        assert_eq!(
            paired_slot(1, &r),
            Some(Paired {
                wpid: 0x4031,
                category: DeviceCategory::Mouse
            })
        );
        assert!(paired_slot(2, &r).is_none());
        r[11] = 0;
        assert!(paired_slot(1, &r).is_none());
        r[11] = 2;
        r[7] = 0;
        r[8] = 0;
        assert!(paired_slot(1, &r).is_none());
        assert!(receiver_read(0, 0x20).is_none());
        assert!(receiver_read(7, 0x20).is_none());
        assert!(receiver_read(1, 0x10).is_none());
    }
    #[test]
    fn receiver_serial_and_name_only_exact() {
        let mut r = [0; 20];
        r[..5].copy_from_slice(&[0x11, 0xff, 0x83, 0xb5, 0x30]);
        assert!(paired_serial(1, &r).is_none());
        r[5] = 1;
        r[8] = 2;
        assert_eq!(paired_serial(1, &r), Some(0x01000002));
        r[4] = 0x40;
        r[5] = 3;
        r[6..9].copy_from_slice(b"MX3");
        assert_eq!(paired_name(1, &r).as_deref(), Some("MX3"));
        r[5] = 15;
        assert!(paired_name(1, &r).is_none());
    }
    #[test]
    fn direct_and_receiver_identity_gate() {
        let row = PeripheralDevice {
            id: "win".into(),
            container_id: Some("exact".into()),
            name: "Mouse".into(),
            category: DeviceCategory::Mouse,
            transport: Transport::Usb,
            connection: ConnectionStatus::Connected,
            battery: None,
            voltage_mv: None,
            source: BatterySource::Unknown,
            charging: None,
        };
        let devices = vec![row];
        assert!(direct_peripheral(&devices, "exact", 0xabcd, "Gaming Mouse").is_some());
        assert!(direct_peripheral(&devices, "other", 0xabcd, "Gaming Mouse").is_none());
        assert!(direct_peripheral(&devices, "exact", 0xabcd, "USB Receiver").is_none());
        assert!(direct_peripheral(&devices, "exact", UNIFYING, "Gaming Mouse").is_none());
        let p = Paired {
            wpid: 0x4031,
            category: DeviceCategory::Mouse,
        };
        let a = receiver_row(
            ReceiverFamily::OriginalUnifying,
            "container",
            1,
            p,
            12,
            None,
            BatteryReading {
                percent: Some(41),
                charging: None,
                estimated: false,
                voltage_mv: None,
            },
        );
        let b = receiver_row(
            ReceiverFamily::OriginalUnifying,
            "container",
            2,
            p,
            12,
            None,
            BatteryReading {
                percent: Some(41),
                charging: None,
                estimated: false,
                voltage_mv: None,
            },
        );
        assert_ne!(a.id, b.id);
        assert!(a.container_id.is_none());
        assert_eq!(a.source, BatterySource::LogitechHidpp);
    }
    #[test]
    fn g903_uses_standard_slot_records_and_preserves_verified_identity() {
        assert!(standard_pairing(0xc539));
        assert!(standard_pairing(UNIFYING));
        assert!(!standard_pairing(0xc548));
        for wpid in [0x4067u16, 0x4087] {
            let mut r = [0; 20];
            r[..5].copy_from_slice(&[0x11, 0xff, 0x83, 0xb5, 0x20]);
            r[7..9].copy_from_slice(&wpid.to_be_bytes());
            r[11] = 2;
            let paired = paired_slot(1, &r).unwrap();
            assert_eq!(paired.wpid, wpid);
            assert_eq!(paired.category, DeviceCategory::Mouse);
            assert!(paired_slot(2, &r).is_none());
            let row = receiver_row(
                ReceiverFamily::Lightspeed,
                "confirmed",
                1,
                paired,
                12,
                None,
                BatteryReading {
                    percent: Some(50),
                    charging: Some(false),
                    estimated: true,
                    voltage_mv: Some(3805),
                },
            );
            assert!(row.name.starts_with("G903 LIGHTSPEED"));
            assert_eq!(row.source, BatterySource::LogitechVoltageEstimate);
            assert_eq!(row.battery, Some(50));
        }
    }

    #[test]
    fn c539_alternate_pairing_is_bounded_and_rechecked_using_same_layout() {
        let family = ReceiverFamily::Lightspeed;
        let mut requested = Vec::new();
        let mut reply = |request: [u8; 7]| {
            requested.push(request[4]);
            let mut response = vec![0; 20];
            response[..5].copy_from_slice(&[0x11, 0xff, 0x83, 0xb5, request[4]]);
            match request[4] {
                0x20 => {
                    response[7..9].copy_from_slice(&0x4087u16.to_be_bytes());
                    response[11] = 2;
                }
                0x51 => {
                    response[5] = 2;
                    response[6..8].copy_from_slice(&0x4087u16.to_le_bytes());
                    response[8..12].copy_from_slice(&12u32.to_be_bytes());
                }
                // Standard extended pairing record is unavailable.
                _ => return None,
            }
            Some(response)
        };
        let identity = choose_pairing(0xc539, family, 1, &mut reply).unwrap();
        assert_eq!(identity.layout, PairingLayout::Compatible);
        assert_eq!(identity.unit, 12);
        assert_eq!(identity.paired.wpid, 0x4087);
        assert_eq!(requested, [0x20, 0x30, 0x51]);

        let mut rechecked = Vec::new();
        let revalidated = exact_pairing(identity.layout, family, 1, |request| {
            rechecked.push(request[4]);
            let mut response = vec![0; 20];
            response[..5].copy_from_slice(&[0x11, 0xff, 0x83, 0xb5, request[4]]);
            response[5] = 2;
            response[6..8].copy_from_slice(&0x4087u16.to_le_bytes());
            response[8..12].copy_from_slice(&13u32.to_be_bytes());
            Some(response)
        });
        assert_eq!(rechecked, [0x51]);
        assert_ne!(revalidated, Some(identity));

        // A contradictory partial standard record must not authorize a
        // device-targeted command through the other layout.
        assert!(
            choose_pairing(0xc539, family, 1, |request| {
                let mut response = vec![0; 20];
                response[..5].copy_from_slice(&[0x11, 0xff, 0x83, 0xb5, request[4]]);
                match request[4] {
                    0x20 => {
                        response[7..9].copy_from_slice(&0x4067u16.to_be_bytes());
                        response[11] = 2;
                    }
                    0x51 => {
                        response[5] = 2;
                        response[6..8].copy_from_slice(&0x4087u16.to_le_bytes());
                        response[8..12].copy_from_slice(&12u32.to_be_bytes());
                    }
                    _ => return None,
                }
                Some(response)
            })
            .is_none()
        );

        // With a verified standard identity, never query the alternate.
        let mut requested = Vec::new();
        let standard = choose_pairing(0xc539, family, 1, |request| {
            requested.push(request[4]);
            let mut response = vec![0; 20];
            response[..5].copy_from_slice(&[0x11, 0xff, 0x83, 0xb5, request[4]]);
            match request[4] {
                0x20 => {
                    response[7..9].copy_from_slice(&0x4087u16.to_be_bytes());
                    response[11] = 2;
                }
                0x30 => response[5..9].copy_from_slice(&12u32.to_be_bytes()),
                _ => panic!("unexpected alternative request"),
            }
            Some(response)
        })
        .unwrap();
        assert_eq!(standard.layout, PairingLayout::Standard);
        assert_eq!(requested, [0x20, 0x30]);
    }

    #[test]
    fn lightspeed_diagnostic_survives_a_less_advanced_slot_failure() {
        let stage = LightspeedDiagnostic::Readout.max(LightspeedDiagnostic::Pairing);
        assert_eq!(stage, LightspeedDiagnostic::Readout);
        assert!(
            stage
                .note(true, false)
                .unwrap()
                .contains("current battery report")
        );
        assert!(stage.note(true, true).is_none());
        assert!(stage.note(false, false).is_none());
    }

    #[test]
    fn c539_scans_only_its_reported_single_pairing_slot() {
        assert_eq!(receiver_slots(0xc539).collect::<Vec<_>>(), vec![1]);
        assert_eq!(
            receiver_slots(0xc52b).collect::<Vec<_>>(),
            vec![1, 2, 3, 4, 5, 6]
        );
        assert!(
            LightspeedDiagnostic::FeatureRead
                .note(true, false)
                .unwrap()
                .contains("answered discovery")
        );
        assert!(
            LightspeedDiagnostic::InvalidReply
                .note(true, false)
                .unwrap()
                .contains("no level was assumed")
        );
    }

    #[test]
    fn receiver_pid_allowlist_is_exact() {
        for pid in [
            0xc52b, 0xc532, 0xc548, 0xc534, 0xc537, 0xc53e, 0xc539, 0xc53a, 0xc53f, 0xc541, 0xc547,
            0xc54d,
        ] {
            assert!(receiver_family(pid).is_some());
        }
        for pid in [0xc542, 0xc543, 0xc52f, 0x1234, 0xffff] {
            assert!(receiver_family(pid).is_none());
        }
        assert_eq!(receiver_family(0xc548), Some(ReceiverFamily::Bolt));
        assert_eq!(receiver_family(0xc539), Some(ReceiverFamily::Lightspeed));
    }
    #[test]
    fn compatible_pairing_is_slot_bound_little_endian_and_online_only() {
        let f = ReceiverFamily::Bolt;
        let request = compatible_read(f, 3, false).unwrap();
        assert_eq!(request, [0x10, 0xff, 0x83, 0xb5, 0x53, 0, 0]);
        assert_eq!(
            compatible_read(f, 3, true).unwrap(),
            [0x10, 0xff, 0x83, 0xb5, 0x63, 1, 0]
        );
        assert!(compatible_read(f, 0, false).is_none());
        assert!(compatible_read(f, 7, false).is_none());
        assert!(compatible_read(ReceiverFamily::Lightspeed, 3, true).is_none());
        let mut r = [0; 20];
        r[..5].copy_from_slice(&[0x11, 0xff, 0x83, 0xb5, 0x53]);
        r[5] = 0x22;
        r[6..8].copy_from_slice(&[0x34, 0x12]);
        r[8..12].copy_from_slice(&[1, 2, 3, 4]);
        assert_eq!(
            compatible_identity(f, 3, &r),
            Some((
                Paired {
                    wpid: 0x1234,
                    category: DeviceCategory::Mouse
                },
                0x01020304
            ))
        );
        assert!(compatible_identity(f, 2, &r).is_none());
        r[5] = 0x62;
        assert!(compatible_identity(f, 3, &r).is_none());
        r[5] = 8;
        assert!(compatible_identity(f, 3, &r).is_some());
        assert!(compatible_identity(ReceiverFamily::Lightspeed, 3, &r).is_none());
        r[5] = 6;
        assert!(compatible_identity(ReceiverFamily::Lightspeed, 3, &r).is_some());
        assert!(compatible_identity(f, 3, &r).is_none());
        r[8..12].fill(0);
        assert!(compatible_identity(ReceiverFamily::Lightspeed, 3, &r).is_none());
    }
    #[test]
    fn bolt_name_bounded_and_correlated() {
        let mut r = [0; 20];
        r[..5].copy_from_slice(&[0x11, 0xff, 0x83, 0xb5, 0x62]);
        r[6] = 3;
        r[7..10].copy_from_slice(b"MX3");
        assert_eq!(bolt_name(2, &r).as_deref(), Some("MX3"));
        assert!(bolt_name(1, &r).is_none());
        r[6] = 14;
        assert!(bolt_name(2, &r).is_none());
        r[6] = 3;
        r[7] = 0xff;
        assert!(bolt_name(2, &r).is_none());
    }
    #[test]
    fn ff43_direct_gate_requires_compatible_transport_product_container() {
        let mut row = PeripheralDevice {
            id: "win".into(),
            container_id: Some("exact".into()),
            name: "Signature M650".into(),
            category: DeviceCategory::Mouse,
            transport: Transport::Bluetooth,
            connection: ConnectionStatus::Connected,
            battery: None,
            voltage_mv: None,
            source: BatterySource::Unknown,
            charging: None,
        };
        let ble = shape(VID, 0xff43, 0x0202, 20, 20, 0).unwrap();
        let usb = shape(VID, 0xff43, 0x0602, 20, 20, 0).unwrap();
        let devices = vec![row.clone()];
        assert!(
            direct_shape_peripheral(&devices, "exact", 0xb02a, "Signature M650", ble).is_some()
        );
        assert!(
            direct_shape_peripheral(&devices, "exact", 0xb02a, "Signature M650", usb).is_none()
        );
        assert!(direct_shape_peripheral(&devices, "other", 0xb02a, "Mouse", ble).is_none());
        assert!(direct_shape_peripheral(&devices, "exact", 0xc548, "Mouse", ble).is_none());
        assert!(direct_shape_peripheral(&devices, "exact", 0xabcd, "USB Receiver", ble).is_none());
        assert!(
            direct_shape_peripheral(&devices, "exact", 0xabcd, "Unverified product", ble).is_none()
        );
        row.transport = Transport::Usb;
        row.category = DeviceCategory::Keyboard;
        assert!(direct_shape_peripheral(&[row], "exact", 0xc33f, "G815", usb).is_some());
    }
    #[test]
    fn ble_response_alias_matches_only_nonce_and_locks_observed_index() {
        use crate::logitech_protocol::{ProbeError, Target, probe, probe_with_ping_report};
        let mut calls = 0;
        let result = probe(Target::Direct, Report::Long, 9, |request| {
            calls += 1;
            let request_bytes = request.bytes();
            let mut reply = [0; 20];
            reply[..4].copy_from_slice(&request_bytes[..4]);
            reply[1] = 0;
            reply[4] = 2;
            reply[6] = 8;
            assert!(direct_ble_reply(request, &reply, None).is_none());
            reply[6] = 9;
            assert!(direct_ble_reply(request, &reply, None).is_some());
            assert!(direct_ble_reply(request, &reply, Some(0xff)).is_none());
            assert!(direct_ble_reply(request, &reply, Some(0)).is_some());
            reply[1] = 1;
            assert!(direct_ble_reply(request, &reply, None).is_none());
            None
        });
        assert!(result.is_err());
        assert_eq!(calls, 1);
    }
    #[test]
    fn ble_alias_requires_ping_before_feature_and_rejects_index_changes() {
        use crate::logitech_protocol::{ProbeError, Target, probe, probe_with_ping_report};
        let mut count = 0;
        let _ = probe(Target::Direct, Report::Long, 19, |request| {
            count += 1;
            let mut reply = [0; 20];
            reply[..4].copy_from_slice(&request.bytes()[..4]);
            reply[1] = 0;
            if count == 1 {
                reply[4] = 2;
                reply[6] = 19;
                return direct_ble_reply(request, &reply, None);
            }
            assert!(direct_ble_reply(request, &reply, None).is_none());
            assert!(direct_ble_reply(request, &reply, Some(0)).is_some());
            reply[1] = 0xff;
            assert!(direct_ble_reply(request, &reply, Some(0)).is_none());
            None
        });
        assert_eq!(count, 2);
    }
}
