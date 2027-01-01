//! Read-only Windows device-container inventory. No GATT, radio discovery,
//! pairing, vendor APIs or device writes. Drivers may omit battery properties.
use crate::peripherals::{
    BatterySource, ConnectionStatus, DeviceCategory, PeripheralDevice, Transport,
};

#[derive(Default)]
struct Metadata {
    id: String,
    name: String,
    categories: Vec<String>,
    hardware_ids: Vec<String>,
    local_machine: Option<bool>,
    connected: Option<bool>,
    paired: Option<bool>,
    battery: Option<u8>,
    charging: Option<u8>,
}

fn container_id(s: &str) -> Option<String> {
    let s = s.trim().trim_matches(['{', '}']).to_ascii_lowercase();
    if s.len() != 36 || s == "00000000-0000-0000-0000-000000000000" {
        return None;
    }
    for (i, c) in s.bytes().enumerate() {
        if if [8, 13, 18, 23].contains(&i) {
            c != b'-'
        } else {
            !c.is_ascii_hexdigit()
        } {
            return None;
        }
    }
    Some(s)
}

fn category(ids: &[String]) -> Option<DeviceCategory> {
    for id in ids {
        let id = id.to_ascii_lowercase();
        let root = |prefix: &str| {
            id == prefix
                || id
                    .strip_prefix(prefix)
                    .is_some_and(|suffix| suffix.starts_with('.'))
        };
        if root("input.mouse") || root("input.trackball") {
            return Some(DeviceCategory::Mouse);
        }
        if root("input.keyboard") {
            return Some(DeviceCategory::Keyboard);
        }
        if root("input.gaming") {
            return Some(DeviceCategory::Controller);
        }
        if root("audio.headphone") || root("audio.headset") || root("communication.headset") {
            return Some(DeviceCategory::Headset);
        }
    }
    if ids.iter().any(|id| {
        let id = id.to_ascii_lowercase();
        id == "input" || id == "audio" || id.starts_with("input.") || id.starts_with("audio.")
    }) {
        Some(DeviceCategory::Other)
    } else {
        None
    }
}

fn transport(hardware_ids: &[String]) -> Transport {
    let mut bluetooth = false;
    let mut usb = false;
    for id in hardware_ids {
        let id = id.to_ascii_uppercase();
        bluetooth |= ["BTHENUM\\", "BTHLE\\", "BTHLEDEVICE\\", "BTH\\"]
            .iter()
            .any(|prefix| id.starts_with(prefix));
        usb |= id.starts_with("USB\\");
    }
    match (bluetooth, usb) {
        (true, false) => Transport::Bluetooth,
        (false, true) => Transport::Usb, // host connection only; not proof of receiver radio protocol
        _ => Transport::Unknown,
    }
}

fn normalize(m: Metadata) -> Option<PeripheralDevice> {
    // Never mistake the host computer's own device container/battery for a peripheral.
    if m.local_machine != Some(false) {
        return None;
    }
    let id = container_id(&m.id)?;
    let connection = match (m.connected, m.paired) {
        (Some(true), _) => ConnectionStatus::Connected,
        (Some(false), Some(true)) => ConnectionStatus::Disconnected,
        (None, Some(true)) => ConnectionStatus::Paired,
        _ => return None,
    };
    let battery = if connection == ConnectionStatus::Connected {
        m.battery.filter(|n| *n <= 100)
    } else {
        None
    };
    // Include recognized input/audio categories even when Windows reports no
    // battery. Other external devices require a genuine battery reading.
    let unrelated = m.categories.iter().any(|category| {
        let category = category.to_ascii_lowercase();
        [
            "computer",
            "communication.phone",
            "component.battery",
            "network",
        ]
        .iter()
        .any(|root| {
            category == *root
                || category
                    .strip_prefix(root)
                    .is_some_and(|s| s.starts_with('.'))
        })
    });
    // Explicit host/phone/network/battery component evidence takes
    // precedence over an incidental input/audio interface category. A
    // composite phone can expose headset or keyboard functionality without
    // its system battery becoming an accessory battery.
    if unrelated {
        return None;
    }
    let category =
        category(&m.categories).or_else(|| battery.is_some().then_some(DeviceCategory::Other))?;
    let charging = if connection == ConnectionStatus::Connected {
        match m.charging {
            Some(0) => Some(false),
            Some(1) => Some(true),
            _ => None,
        }
    } else {
        None
    };
    Some(PeripheralDevice {
        id: format!("windows-container:{id}"),
        container_id: Some(id),
        name: m.name,
        category,
        transport: transport(&m.hardware_ids),
        connection,
        battery,
        voltage_mv: None,
        source: if battery.is_some() {
            BatterySource::WindowsDeviceProperty
        } else {
            BatterySource::Unknown
        },
        charging,
    })
}

#[cfg(windows)]
mod native {
    use super::*;
    use std::{
        thread,
        time::{Duration, Instant},
    };
    use windows::{
        Devices::Enumeration::{DeviceInformation, DeviceInformationKind},
        Foundation::{IPropertyValue, PropertyType},
        Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize},
        core::{Array, HSTRING, IInspectable, Interface},
    };
    use windows_collections::{IIterable, IMapView};
    use windows_future::AsyncStatus;

    // Documented canonical property names only. See Microsoft Learn's Device
    // Information Properties and System.Devices.BatteryLife/ChargingState.
    const KEYS: &[&str] = &[
        "System.Devices.CategoryIds",
        "System.Devices.HardwareIds",
        "System.Devices.LocalMachine",
        "System.Devices.Connected",
        "System.Devices.Paired",
        "System.Devices.BatteryLife",
        "System.Devices.ChargingState",
    ];
    const FILTER: &str = "(System.Devices.Connected:=System.StructuredQueryType.Boolean#True OR System.Devices.Paired:=System.StructuredQueryType.Boolean#True) AND System.Devices.LocalMachine:=System.StructuredQueryType.Boolean#False";
    const TIMEOUT: Duration = Duration::from_secs(3);
    const MAX_INVENTORY_ROWS: usize = 256;

    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { RoUninitialize() }
        }
    }
    type Properties = IMapView<HSTRING, IInspectable>;
    fn property(p: &Properties, key: &str, kind: PropertyType) -> Option<IPropertyValue> {
        let value = p
            .Lookup(&HSTRING::from(key))
            .ok()?
            .cast::<IPropertyValue>()
            .ok()?;
        (value.Type().ok()? == kind).then_some(value)
    }
    fn boolean(p: &Properties, key: &str) -> Option<bool> {
        property(p, key, PropertyType::Boolean)?.GetBoolean().ok()
    }
    fn byte(p: &Properties, key: &str) -> Option<u8> {
        property(p, key, PropertyType::UInt8)?.GetUInt8().ok()
    }
    fn strings(p: &Properties, key: &str) -> Vec<String> {
        let Some(value) = property(p, key, PropertyType::StringArray) else {
            return Vec::new();
        };
        let mut values = Array::<HSTRING>::new();
        if value.GetStringArray(&mut values).is_err() {
            return Vec::new();
        }
        values.iter().map(|s| s.to_string_lossy()).collect()
    }

    pub fn scan(active: &dyn Fn() -> bool) -> Result<Vec<PeripheralDevice>, String> {
        if !active() {
            return Err("Peripheral scan canceled".into());
        }
        unsafe { RoInitialize(RO_INIT_MULTITHREADED) }
            .map_err(|e| format!("Windows peripheral inventory unavailable: {e}"))?;
        let _apartment = Apartment;
        let keys: IIterable<HSTRING> = KEYS
            .iter()
            .map(|key| HSTRING::from(*key))
            .collect::<Vec<_>>()
            .into();
        let deadline = Instant::now() + TIMEOUT;
        // DeviceContainer is local PnP inventory, not active association-endpoint
        // discovery. This reads only external connected/paired device records.
        if !active() {
            return Err("Peripheral scan canceled".into());
        }
        let scan = DeviceInformation::FindAllAsyncWithKindAqsFilterAndAdditionalProperties(
            &HSTRING::from(FILTER),
            &keys,
            DeviceInformationKind::DeviceContainer,
        )
        .map_err(|e| format!("Windows peripheral inventory failed: {e}"))?;
        let result = loop {
            if !active() {
                let _ = scan.Cancel();
                return Err("Peripheral scan canceled".into());
            }
            match scan
                .Status()
                .map_err(|e| format!("Windows peripheral inventory failed: {e}"))?
            {
                AsyncStatus::Completed => {
                    break scan
                        .GetResults()
                        .map_err(|e| format!("Windows peripheral inventory failed: {e}"))?;
                }
                AsyncStatus::Started if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(20))
                }
                AsyncStatus::Started => {
                    let _ = scan.Cancel();
                    return Err("Windows peripheral inventory timed out; try refreshing".into());
                }
                _ => {
                    return Err(format!(
                        "Windows peripheral inventory did not complete: {:?}",
                        scan.ErrorCode()
                    ));
                }
            }
        };
        let size = result
            .Size()
            .map_err(|e| format!("Windows peripheral inventory unreadable: {e}"))?;
        let mut devices = Vec::new();
        for i in 0..size {
            if !active() {
                return Err("Peripheral scan canceled".into());
            }
            if Instant::now() >= deadline {
                return Err("Windows peripheral inventory timed out; try refreshing".into());
            }
            let d = result
                .GetAt(i)
                .map_err(|e| format!("Windows peripheral inventory unreadable: {e}"))?;
            let p = d
                .Properties()
                .map_err(|e| format!("Windows peripheral properties unreadable: {e}"))?;
            let metadata = Metadata {
                id: d
                    .Id()
                    .map_err(|e| format!("Windows peripheral identity unreadable: {e}"))?
                    .to_string_lossy(),
                name: d
                    .Name()
                    .map_err(|e| format!("Windows peripheral name unreadable: {e}"))?
                    .to_string_lossy(),
                categories: strings(&p, KEYS[0]),
                hardware_ids: strings(&p, KEYS[1]),
                local_machine: boolean(&p, KEYS[2]),
                connected: boolean(&p, KEYS[3]),
                paired: boolean(&p, KEYS[4]),
                battery: byte(&p, KEYS[5]),
                charging: byte(&p, KEYS[6]),
            };
            if let Some(d) = normalize(metadata) {
                if devices.len() >= MAX_INVENTORY_ROWS {
                    return Err(
                        "Windows peripheral inventory exceeded its 256-device safety limit.".into(),
                    );
                }
                devices.push(d);
            }
        }
        Ok(devices)
    }
}
#[cfg(windows)]
pub use native::scan;

#[cfg(test)]
mod tests {
    use super::*;
    fn mouse() -> Metadata {
        Metadata {
            id: "{12345678-1234-1234-1234-123456789ABC}".into(),
            name: "Wireless mouse".into(),
            categories: vec!["Input.Mouse".into()],
            hardware_ids: vec!["BTHENUM\\DEV_MOUSE".into()],
            local_machine: Some(false),
            connected: Some(true),
            paired: Some(true),
            battery: Some(80),
            charging: Some(1),
        }
    }
    #[test]
    fn exact_identity_and_values() {
        let d = normalize(mouse()).unwrap();
        assert_eq!(
            d.container_id.as_deref(),
            Some("12345678-1234-1234-1234-123456789abc")
        );
        assert_eq!(d.category, DeviceCategory::Mouse);
        assert_eq!(d.transport, Transport::Bluetooth);
        assert_eq!(d.battery, Some(80));
        assert_eq!(d.charging, Some(true));
        assert_eq!(d.source, BatterySource::WindowsDeviceProperty);
    }
    #[test]
    fn bounded_bytes() {
        for (value, expected) in [(0, Some(0)), (100, Some(100)), (101, None), (255, None)] {
            let d = normalize(Metadata {
                battery: Some(value),
                charging: Some(255),
                ..mouse()
            })
            .unwrap();
            assert_eq!(d.battery, expected);
            assert_eq!(d.charging, None);
            assert_eq!(
                d.source,
                if expected.is_some() {
                    BatterySource::WindowsDeviceProperty
                } else {
                    BatterySource::Unknown
                }
            );
        }
    }
    #[test]
    fn stale_disconnected_battery_is_not_shown() {
        for (connected, state) in [
            (Some(false), ConnectionStatus::Disconnected),
            (None, ConnectionStatus::Paired),
        ] {
            let d = normalize(Metadata {
                connected,
                ..mouse()
            })
            .unwrap();
            assert_eq!(d.connection, state);
            assert_eq!(
                (d.battery, d.charging, d.source),
                (None, None, BatterySource::Unknown)
            );
        }
    }
    #[test]
    fn host_unknown_and_invalid_id_excluded() {
        assert!(
            normalize(Metadata {
                local_machine: Some(true),
                ..mouse()
            })
            .is_none()
        );
        assert!(
            normalize(Metadata {
                local_machine: None,
                ..mouse()
            })
            .is_none()
        );
        assert!(
            normalize(Metadata {
                id: "{00000000-0000-0000-0000-000000000000}".into(),
                ..mouse()
            })
            .is_none()
        );
        assert!(
            normalize(Metadata {
                id: "same-name".into(),
                ..mouse()
            })
            .is_none()
        );
    }
    #[test]
    fn official_accessory_categories() {
        for (name, kind) in [
            ("Input.Trackball", DeviceCategory::Mouse),
            ("Communication.Headset.Bluetooth", DeviceCategory::Headset),
            ("Input.Gaming.Controller", DeviceCategory::Controller),
            ("Audio.Headphone", DeviceCategory::Headset),
        ] {
            assert_eq!(category(&[name.into()]), Some(kind));
        }
        assert!(
            normalize(Metadata {
                categories: vec!["Computer".into()],
                ..mouse()
            })
            .is_none()
        );
    }
    #[test]
    fn composite_host_phone_or_network_category_cannot_masquerade_as_peripheral() {
        for unrelated in [
            "Computer",
            "Communication.Phone.Smartphone",
            "Component.Battery",
            "Network.Adapter",
        ] {
            for categories in [
                vec!["Audio.Headset".into(), unrelated.into()],
                vec![unrelated.into(), "Input.Mouse".into()],
            ] {
                assert!(
                    normalize(Metadata {
                        categories,
                        ..mouse()
                    })
                    .is_none(),
                    "{unrelated}"
                );
            }
        }
    }

    #[test]
    fn transport_not_guessed_from_name_or_pairing() {
        let d = normalize(Metadata {
            hardware_ids: vec![],
            ..mouse()
        })
        .unwrap();
        assert_eq!(d.transport, Transport::Unknown);
        let d = normalize(Metadata {
            hardware_ids: vec!["USB\\VID_1234".into()],
            ..mouse()
        })
        .unwrap();
        assert_eq!(d.transport, Transport::Usb);
        let d = normalize(Metadata {
            hardware_ids: vec!["USB\\VID_1234".into(), "BTHENUM\\DEV_MOUSE".into()],
            ..mouse()
        })
        .unwrap();
        assert_eq!(d.transport, Transport::Unknown);
    }
}
