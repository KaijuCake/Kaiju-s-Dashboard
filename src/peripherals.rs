//! Read-only peripheral battery data. Voltage-derived estimates are explicitly identified; unknown is never a synthetic percentage.
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Instant,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum DeviceCategory {
    Mouse,
    Keyboard,
    Headset,
    Controller,
    Other,
}
impl DeviceCategory {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Mouse => "Mouse",
            Self::Keyboard => "Keyboard",
            Self::Headset => "Headset",
            Self::Controller => "Controller",
            Self::Other => "Peripheral",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Transport {
    Bluetooth,
    Usb,
    Wireless,
    Unknown,
}
impl Transport {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Bluetooth => "Bluetooth",
            Self::Usb => "USB",
            Self::Wireless => "Wireless",
            Self::Unknown => "Unknown connection",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum BatterySource {
    WindowsDeviceProperty,
    LogitechHidpp,
    LogitechVoltageEstimate,
    LogitechGHubQuery,
    BatteryHubSnapshot,
    BatteryHubLastKnown,
    Unknown,
}
impl BatterySource {
    pub const fn is_batteryhub(self) -> bool {
        matches!(self, Self::BatteryHubSnapshot | Self::BatteryHubLastKnown)
    }
    pub const fn is_logitech(self) -> bool {
        matches!(
            self,
            Self::LogitechHidpp | Self::LogitechVoltageEstimate | Self::LogitechGHubQuery
        )
    }
    pub const fn is_ghub_query(self) -> bool {
        matches!(self, Self::LogitechGHubQuery)
    }
    pub const fn is_estimate(self) -> bool {
        matches!(self, Self::LogitechVoltageEstimate)
    }
    pub const fn is_last_known(self) -> bool {
        matches!(self, Self::BatteryHubLastKnown)
    }
    pub const fn label(self) -> &'static str {
        match self {
            Self::WindowsDeviceProperty => "Windows device property",
            Self::LogitechHidpp => "Logitech HID++",
            Self::LogitechVoltageEstimate => "Logitech voltage estimate",
            Self::LogitechGHubQuery => "G HUB reported · unique model",
            Self::BatteryHubSnapshot => "BatteryHub snapshot",
            Self::BatteryHubLastKnown => "BatteryHub last known",
            Self::Unknown => "Unknown source",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ConnectionStatus {
    Connected,
    Paired,
    Unknown,
    Disconnected,
}
impl ConnectionStatus {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Connected => "Connected",
            Self::Paired => "Paired · connection unknown",
            Self::Unknown => "Connection unknown",
            Self::Disconnected => "Disconnected",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeripheralDevice {
    /// Provider-scoped stable instance identity; never keyed by the friendly name.
    pub id: String,
    /// Windows physical-device container identity, if reported and usable.
    pub container_id: Option<String>,
    pub name: String,
    pub category: DeviceCategory,
    pub transport: Transport,
    pub connection: ConnectionStatus,
    /// A current reported percentage or source-marked live voltage estimate.
    pub battery: Option<u8>,
    /// Raw verified millivolts when this reading is a voltage-derived estimate.
    pub voltage_mv: Option<u16>,
    pub source: BatterySource,
    /// Confirmed charging state, if the provider actually exposes it.
    pub charging: Option<bool>,
}
impl PeripheralDevice {
    pub const fn is_connected(&self) -> bool {
        matches!(self.connection, ConnectionStatus::Connected) && !self.source.is_last_known()
    }
    /// Stable provider-scoped grouping key. Windows instance/container IDs are
    /// case-insensitive; companion IDs are opaque. A coincidental friendly name,
    /// identifier text or unverified container never implies cross-provider identity.
    pub fn identity(&self) -> String {
        if self.source.is_batteryhub() {
            return format!("companion:batteryhub:{}", self.id);
        }
        // This is an explicit logical source, never a Windows device ID.
        // Its stable key references the native receiver observation, not
        // G HUB's volatile devNNNNNNNN session ID.
        if self.source.is_ghub_query() {
            return format!("query:ghub:{}", self.id);
        }
        valid_container(self.container_id.as_deref())
            .map(|id| format!("container:{id}"))
            .unwrap_or_else(|| format!("instance:{}", canonical_id(&self.id)))
    }
}

/// Local refresh intent only; it never reads a device. Topology bursts are
/// collapsed into one refresh on the existing freshness timer. Suspension
/// suppresses both periodic and explicit refreshes until the resume event.
#[derive(Debug, Default)]
pub struct PeripheralRefreshGate {
    suspended: bool,
    requested: bool,
}
impl PeripheralRefreshGate {
    pub fn allows_polling(&self) -> bool {
        !self.suspended
    }
    pub fn topology_changed(&mut self, interested: bool) -> bool {
        if self.suspended || !interested {
            return false;
        }
        self.requested = true;
        true
    }
    pub fn suspend(&mut self) {
        self.suspended = true;
        self.requested = false;
    }
    pub fn resume(&mut self) {
        self.suspended = false;
    }
    pub fn request_waiting(&self) -> bool {
        self.requested && !self.suspended
    }
    pub fn clear_request(&mut self) {
        self.requested = false;
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ScanState {
    #[default]
    NotScanned,
    Ready,
    Unsupported,
    Error(String),
    Stale(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PeripheralSnapshot {
    pub devices: Vec<PeripheralDevice>,
    pub state: ScanState,
    /// Nonfatal provider issue, separate from the valid inventory state.
    pub provider_note: Option<String>,
    /// Optional upstream authority deadline. A companion export is older
    /// than the local scan; its remaining validity cannot be reset by reread.
    pub source_deadline: Option<Instant>,
}
impl PeripheralSnapshot {
    pub fn ready(devices: Vec<PeripheralDevice>) -> Self {
        Self {
            devices: normalize_devices(devices),
            state: ScanState::Ready,
            provider_note: None,
            source_deadline: None,
        }
    }
    pub fn unsupported() -> Self {
        Self {
            devices: Vec::new(),
            state: ScanState::Unsupported,
            provider_note: None,
            source_deadline: None,
        }
    }
    pub fn failed(previous: Option<&Self>, error: impl Into<String>) -> Self {
        let error = clean_text(&error.into());
        let error = if error.is_empty() {
            "Battery scan failed".into()
        } else {
            error
        };
        // Even repeated failures must not transform cached data into fresh readings.
        if let Some(previous) = previous.filter(|p| {
            matches!(p.state, ScanState::Ready | ScanState::Stale(_)) && !p.devices.is_empty()
        }) {
            Self {
                devices: previous.devices.clone(),
                state: ScanState::Stale(error),
                provider_note: None,
                source_deadline: None,
            }
        } else {
            Self {
                devices: Vec::new(),
                state: ScanState::Error(error),
                provider_note: None,
                source_deadline: None,
            }
        }
    }
    pub fn with_provider_note(mut self, note: impl Into<String>) -> Self {
        let clean = bounded_utf16(&clean_text(&note.into()), 512);
        self.provider_note = (!clean.is_empty()).then_some(clean);
        self
    }
    pub fn with_source_deadline(mut self, deadline: Instant) -> Self {
        self.source_deadline = Some(deadline);
        self
    }
    pub fn source_fresh_at(&self, now: Instant) -> bool {
        self.source_deadline.is_none_or(|deadline| now < deadline)
    }
    pub fn same_content(&self, other: &Self) -> bool {
        self.devices == other.devices
            && self.state == other.state
            && self.provider_note == other.provider_note
    }
    pub fn lowest_connected(&self) -> Option<&PeripheralDevice> {
        if self.state != ScanState::Ready || !self.source_fresh_at(Instant::now()) {
            return None;
        }
        self.devices
            .iter()
            .filter(|d| {
                d.is_connected() && !d.source.is_ghub_query() && d.battery.is_some_and(|n| n <= 100)
            })
            .min_by_key(|d| {
                (
                    d.battery.unwrap_or(101),
                    d.source.is_estimate(),
                    d.identity(),
                )
            })
    }
    pub fn summary(&self) -> String {
        match &self.state {
            ScanState::NotScanned => "Peripheral batteries not checked".into(),
            ScanState::Unsupported => "Peripheral battery reporting unavailable".into(),
            ScanState::Error(_) => "Peripheral battery scan failed".into(),
            ScanState::Stale(_) => "Peripheral batteries: last scan failed (outdated)".into(),
            ScanState::Ready if !self.source_fresh_at(Instant::now()) => {
                "Peripheral batteries: source reading out of date".into()
            }
            ScanState::Ready => {
                if let Some(d) = self.lowest_connected() {
                    let unknown = self
                        .devices
                        .iter()
                        .filter(|d| d.is_connected() && d.battery.is_none())
                        .count();
                    let suffix = if unknown > 0 {
                        format!("; {unknown} unknown")
                    } else {
                        String::new()
                    };
                    format!(
                        "{}: {}{}% · {}{suffix}",
                        if d.source.is_estimate() {
                            "Lowest estimated battery"
                        } else {
                            "Lowest reported battery"
                        },
                        if d.source.is_estimate() { "~" } else { "" },
                        d.battery.unwrap_or_default(),
                        d.name
                    )
                } else if self.devices.iter().any(|d| d.is_connected()) {
                    "Connected peripherals: battery unknown".into()
                } else if self.devices.is_empty() {
                    "No supported peripherals found".into()
                } else if self.devices.iter().any(|d| {
                    matches!(
                        d.connection,
                        ConnectionStatus::Paired | ConnectionStatus::Unknown
                    )
                }) {
                    "Peripheral connection status unknown".into()
                } else {
                    "No connected peripherals found".into()
                }
            }
        }
    }
    /// NOTIFYICONDATAW::szTip has 128 UTF-16 units including NUL. Sanitize and
    /// truncate on scalar boundaries, reserving room for a final ellipsis.
    pub fn tooltip(&self) -> String {
        bounded_utf16(&clean_text(&self.summary()), 127)
    }
}

// Keep decoded local metadata and accessibility captions bounded. All
// production providers use GUIDs, bounded companion keys, or short receiver
// identities; these limits allow the persisted provider prefix as well.
const IDENTITY_MAX_UNITS: usize = 1000;
const DISPLAY_NAME_MAX_UNITS: usize = 256;

fn valid_identity_text(id: &str) -> bool {
    !id.trim().is_empty()
        && id.encode_utf16().count() <= IDENTITY_MAX_UNITS
        && !id.chars().any(char::is_control)
}

fn canonical_id(id: &str) -> String {
    id.trim().to_ascii_lowercase()
}
fn valid_container(id: Option<&str>) -> Option<String> {
    let id = canonical_id(id?).trim_matches(['{', '}']).to_owned();
    // GUID_NULL is not a physical-device identity; grouping by it would merge
    // unrelated hardware. Instance IDs are the fallback, never device names.
    if !valid_identity_text(&id) || id == "00000000-0000-0000-0000-000000000000" {
        None
    } else {
        Some(id)
    }
}
fn clean_text(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}
fn bounded_utf16(text: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    if text.encode_utf16().count() <= max {
        return text.into();
    }
    let mut output = String::new();
    let mut units = 0;
    for c in text.chars() {
        if units + c.len_utf16() >= max {
            break;
        }
        units += c.len_utf16();
        output.push(c);
    }
    output.push('…');
    output
}

/// Verified vendor rows keep their receiver's GUID in the stable
/// provider-scoped identity, but never use it as a paired-device grouping
/// key: several devices can share one receiver. Use the exact internal
/// identity format only to identify a redundant, *unknown* Windows receiver
/// container row. Never merge receiver siblings or attribute its value.
fn verified_receiver_container(device: &PeripheralDevice) -> Option<&str> {
    if !device.source.is_logitech() || !device.is_connected() || device.container_id.is_some() {
        return None;
    }
    let mut fields = device.id.split(':');
    if !matches!(
        fields.next()?,
        "logitech-lightspeed" | "logitech-unifying" | "logitech-bolt" | "logitech-nano"
    ) {
        return None;
    }
    let container = fields.next()?;
    if container.len() != 36
        || container == "00000000-0000-0000-0000-000000000000"
        || container.bytes().enumerate().any(|(i, byte)| {
            if [8, 13, 18, 23].contains(&i) {
                byte != b'-'
            } else {
                !byte.is_ascii_hexdigit()
            }
        })
    {
        return None;
    }
    let slot = fields.next()?.parse::<u8>().ok()?;
    let wpid = fields.next()?;
    let unit = fields.next()?;
    if !(1..=6).contains(&slot)
        || wpid.len() != 4
        || unit.len() != 8
        || !matches!(u16::from_str_radix(wpid, 16).ok(), Some(1..=0xfffe))
        || !matches!(u32::from_str_radix(unit, 16).ok(), Some(1..=0xffff_fffe))
        || fields.next().is_some()
    {
        return None;
    }
    Some(container)
}

fn normalize_devices(devices: Vec<PeripheralDevice>) -> Vec<PeripheralDevice> {
    let mut devices: Vec<_> = devices
        .into_iter()
        .filter_map(|mut d| {
            if !valid_identity_text(&d.id) {
                return None;
            }
            if !d.source.is_batteryhub() {
                d.id = canonical_id(&d.id);
            }
            // An outdated companion reading cannot establish a live connection.
            if d.source.is_last_known() && d.connection == ConnectionStatus::Connected {
                d.connection = ConnectionStatus::Unknown;
            }
            d.container_id = valid_container(d.container_id.as_deref());
            d.name = bounded_utf16(&clean_text(&d.name), DISPLAY_NAME_MAX_UNITS);
            // Disconnected readings (including previously cached PnP values) are
            // not current, and sentinel values such as 255 are not percentages.
            d.battery = d
                .battery
                .filter(|n| d.is_connected() && *n <= 100 && d.source != BatterySource::Unknown);
            d.voltage_mv = d.voltage_mv.filter(|mv| {
                d.source.is_estimate() && d.battery.is_some() && (3300..=4300).contains(mv)
            });
            if !d.is_connected() {
                d.charging = None;
            }
            if d.battery.is_none() && !d.source.is_batteryhub() && !d.source.is_logitech() {
                d.source = BatterySource::Unknown;
            }
            Some(d)
        })
        .collect();
    // Windows exposes a receiver as its own input container, while HID++
    // reports verified paired devices. Once the latter exists, don't show an
    // extra unknown Windows container as if another wireless battery device
    // were detected. Retain any independent measured Windows row; never
    // guess which paired slot that reading belongs to or merge by name.
    let receiver_containers: BTreeSet<String> = devices
        .iter()
        .filter_map(|d| verified_receiver_container(d).map(str::to_owned))
        .collect();
    devices.retain(|d| {
        !(d.source == BatterySource::Unknown
            && d.battery.is_none()
            && d.charging.is_none()
            && d.container_id.as_deref().is_some_and(|id| {
                receiver_containers.contains(id) && d.id == format!("windows-container:{id}")
            }))
    });
    // Some enumeration rows lack ContainerId even when another interface for
    // that exact instance has it. Resolve only unambiguous aliases.
    let mut aliases: BTreeMap<String, Option<String>> = BTreeMap::new();
    for d in &devices {
        if d.source.is_batteryhub() || d.source.is_ghub_query() {
            continue;
        }
        if let Some(c) = &d.container_id {
            aliases
                .entry(d.id.clone())
                .and_modify(|old| {
                    if old.as_ref() != Some(c) {
                        *old = None;
                    }
                })
                .or_insert_with(|| Some(c.clone()));
        }
    }
    for d in &mut devices {
        if !d.source.is_batteryhub() && !d.source.is_ghub_query() && d.container_id.is_none() {
            d.container_id = aliases.get(&d.id).cloned().flatten();
        }
    }
    let mut groups: BTreeMap<String, Vec<PeripheralDevice>> = BTreeMap::new();
    for d in devices {
        groups.entry(d.identity()).or_default().push(d);
    }
    let mut merged: Vec<_> = groups
        .into_values()
        .filter_map(|mut group| {
            // Choose presentation metadata deterministically. Prefer a connected,
            // categorized, named interface over an anonymous/disconnected one.
            group.sort_by(|a, b| {
                a.source
                    .is_last_known()
                    .cmp(&b.source.is_last_known())
                    .then_with(|| a.connection.cmp(&b.connection))
                    .then_with(|| {
                        (a.category == DeviceCategory::Other)
                            .cmp(&(b.category == DeviceCategory::Other))
                    })
                    .then_with(|| a.name.is_empty().cmp(&b.name.is_empty()))
                    .then_with(|| {
                        (a.transport == Transport::Unknown)
                            .cmp(&(b.transport == Transport::Unknown))
                    })
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                    .then_with(|| a.id.cmp(&b.id))
                    .then_with(|| a.name.cmp(&b.name))
                    .then_with(|| a.category.cmp(&b.category))
                    .then_with(|| a.transport.cmp(&b.transport))
                    .then_with(|| a.source.cmp(&b.source))
            });
            let mut d = group.first()?.clone();
            // Separate interfaces may expose levels for separate parts of one
            // physical device. Prefer a fresh native Logitech query over the
            // Windows metadata byte only for the same verified identity; prefer
            // an exact percentage over a voltage estimate. Never average values.
            if let Some(reading) = group
                .iter()
                .filter(|r| r.battery.is_some())
                .min_by_key(|r| {
                    (
                        r.source.is_estimate(),
                        r.source != BatterySource::LogitechHidpp,
                        r.battery,
                        r.source,
                        &r.id,
                    )
                })
            {
                d.battery = reading.battery;
                d.voltage_mv = reading.voltage_mv;
                d.source = reading.source;
            } else {
                d.battery = None;
                d.voltage_mv = None;
            }
            // Conflicting charge signals across interfaces are ambiguous.
            let native_charge = group
                .iter()
                .any(|r| r.source.is_logitech() && r.charging.is_some());
            let mut charging = group
                .iter()
                .filter(|r| !native_charge || r.source.is_logitech())
                .filter_map(|r| r.charging);
            d.charging = charging
                .next()
                .filter(|first| charging.all(|other| *first == other));
            if d.name.is_empty() {
                d.name = d.category.label().into();
            }
            Some(d)
        })
        .collect();
    merged.sort_by(|a, b| {
        a.connection
            .cmp(&b.connection)
            .then_with(|| a.category.cmp(&b.category))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.identity().cmp(&b.identity()))
    });
    merged
}
