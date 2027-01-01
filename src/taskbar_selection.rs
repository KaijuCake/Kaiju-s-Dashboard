//! User-selected taskbar battery entries, independent of global visibility.
//! No hardware access; identity keys match only the same provider/container.
use crate::peripherals::{DeviceCategory, PeripheralDevice, PeripheralSnapshot, ScanState};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

pub const MAX_SELECTED_DEVICES: usize = 12;
const MAX_KEY_UNITS: usize = 1024;
const MAX_NAME_UNITS: usize = 128;
const MAX_FILE_BYTES: u64 = 64 * 1024;
static TEMP_ID: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectedDevice {
    pub key: String,
    pub name: String,
    pub category: DeviceCategory,
}
impl SelectedDevice {
    fn from_device(device: &PeripheralDevice) -> Self {
        Self {
            key: device.identity(),
            name: clean_name(&device.name, device.category),
            category: device.category,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WidgetEntry {
    pub name: String,
    pub category: DeviceCategory,
    pub percent: Option<u8>,
    pub estimated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Selection {
    #[default]
    Auto,
    /// Ordered exact IDs, including an intentionally empty list.
    Custom(Vec<SelectedDevice>),
}

fn auto_device(snapshot: &PeripheralSnapshot) -> Option<&PeripheralDevice> {
    // A companion snapshot can remain ScanState::Ready after its monotonic
    // source deadline. lowest_connected rejects that stale snapshot, but a
    // fallback to its old connected row used to silently seed stale picks
    // when the user first clicked Show device in Auto mode.
    if snapshot.state != ScanState::Ready || !snapshot.source_fresh_at(std::time::Instant::now()) {
        return None;
    }
    snapshot.lowest_connected().or_else(|| {
        // Expiration may occur between the initial guard and the
        // lowest-battery lookup; never fall back after the deadline.
        snapshot
            .source_fresh_at(std::time::Instant::now())
            .then(|| {
                snapshot
                    .devices
                    .iter()
                    .find(|d| d.is_connected() && !d.source.is_ghub_query())
            })
            .flatten()
    })
}

impl Selection {
    pub const fn is_auto(&self) -> bool {
        matches!(self, Self::Auto)
    }

    pub fn entries(&self, snapshot: &PeripheralSnapshot, fresh: bool) -> Vec<WidgetEntry> {
        let live = fresh
            && snapshot.state == ScanState::Ready
            && snapshot.source_fresh_at(std::time::Instant::now());
        let entry = |d: &PeripheralDevice| WidgetEntry {
            name: clean_name(&d.name, d.category),
            category: d.category,
            estimated: d.source.is_estimate() && live && d.is_connected() && d.battery.is_some(),
            percent: if live && d.is_connected() {
                d.battery.filter(|p| *p <= 100)
            } else {
                None
            },
        };
        match self {
            Self::Auto => vec![
                auto_device(snapshot)
                    .map(entry)
                    .unwrap_or_else(|| WidgetEntry {
                        name: "Peripheral battery".into(),
                        category: DeviceCategory::Other,
                        percent: None,
                        estimated: false,
                    }),
            ],
            Self::Custom(devices) => {
                let mut seen = BTreeSet::new();
                devices
                    .iter()
                    .take(MAX_SELECTED_DEVICES)
                    .filter(|selected| {
                        valid_key(&selected.key) && seen.insert(selected.key.as_str())
                    })
                    .map(|selected| {
                        snapshot
                            .devices
                            .iter()
                            .find(|d| d.identity() == selected.key)
                            .map(entry)
                            .unwrap_or_else(|| WidgetEntry {
                                name: clean_name(&selected.name, selected.category),
                                category: selected.category,
                                percent: None,
                                estimated: false,
                            })
                    })
                    .collect()
            }
        }
    }

    pub fn includes(&self, snapshot: &PeripheralSnapshot, device: &PeripheralDevice) -> bool {
        let key = device.identity();
        match self {
            Self::Auto => auto_device(snapshot).is_some_and(|d| d.identity() == key),
            Self::Custom(devices) => devices
                .iter()
                .take(MAX_SELECTED_DEVICES)
                .any(|d| d.key == key),
        }
    }

    pub fn toggled(
        &self,
        snapshot: &PeripheralSnapshot,
        device: &PeripheralDevice,
    ) -> Result<Self, String> {
        let selected = SelectedDevice::from_device(device);
        if !valid_key(&selected.key) {
            return Err("Cannot save this peripheral's identity.".into());
        }
        let mut selected_devices = match self {
            Self::Auto => auto_device(snapshot)
                .map(SelectedDevice::from_device)
                .into_iter()
                .collect(),
            Self::Custom(devices) => devices.clone(),
        };
        if let Some(index) = selected_devices.iter().position(|d| d.key == selected.key) {
            selected_devices.remove(index);
        } else {
            // Selecting the explicitly separate G HUB model query replaces
            // only the paired receiver row it was offered alongside. This
            // is a deliberate choice, not automatic cross-provider identity
            // migration; unrelated device picks are untouched.
            if device.source.is_ghub_query() {
                if let Some(native) = device.id.strip_prefix("g903-model:") {
                    selected_devices.retain(|d| d.key != format!("instance:{native}"));
                }
            } else if device.source.is_estimate() && device.id.starts_with("logitech-lightspeed:") {
                selected_devices
                    .retain(|d| d.key != format!("query:ghub:g903-model:{}", device.id));
            }
            if selected_devices.len() >= MAX_SELECTED_DEVICES {
                return Err(format!(
                    "Choose up to {MAX_SELECTED_DEVICES} taskbar devices."
                ));
            }
            selected_devices.push(selected);
        }
        validate(Self::Custom(selected_devices))
    }
}

fn valid_key(key: &str) -> bool {
    !key.trim().is_empty()
        && key.encode_utf16().count() <= MAX_KEY_UNITS
        && !key.chars().any(char::is_control)
}

fn clean_name(name: &str, category: DeviceCategory) -> String {
    let clean = name
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>();
    let clean = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.is_empty() {
        return category.label().into();
    }
    if clean.encode_utf16().count() <= MAX_NAME_UNITS {
        return clean;
    }
    let mut result = String::new();
    let mut units = 0;
    for c in clean.chars() {
        if units + c.len_utf16() >= MAX_NAME_UNITS {
            break;
        }
        units += c.len_utf16();
        result.push(c);
    }
    result.push('…');
    result
}

fn validate(selection: Selection) -> Result<Selection, String> {
    let Selection::Custom(mut devices) = selection else {
        return Ok(Selection::Auto);
    };
    if devices.len() > MAX_SELECTED_DEVICES {
        return Err(format!(
            "Choose up to {MAX_SELECTED_DEVICES} taskbar devices."
        ));
    }
    let mut seen = BTreeSet::new();
    for device in &mut devices {
        if !valid_key(&device.key) || !seen.insert(device.key.clone()) {
            return Err("Invalid or duplicate taskbar device identity.".into());
        }
        device.name = clean_name(&device.name, device.category);
    }
    Ok(Selection::Custom(devices))
}

fn category_key(category: DeviceCategory) -> &'static str {
    match category {
        DeviceCategory::Mouse => "mouse",
        DeviceCategory::Keyboard => "keyboard",
        DeviceCategory::Headset => "headset",
        DeviceCategory::Controller => "controller",
        DeviceCategory::Other => "other",
    }
}
fn parse_category(category: &str) -> Option<DeviceCategory> {
    match category {
        "mouse" => Some(DeviceCategory::Mouse),
        "keyboard" => Some(DeviceCategory::Keyboard),
        "headset" => Some(DeviceCategory::Headset),
        "controller" => Some(DeviceCategory::Controller),
        "other" => Some(DeviceCategory::Other),
        _ => None,
    }
}
fn encode(selection: &Selection) -> Result<Vec<u8>, String> {
    let value = match selection {
        Selection::Auto => json!({"version":1,"mode":"auto"}),
        Selection::Custom(devices) => {
            json!({"version":1,"mode":"custom","devices":devices.iter().map(|d|json!({"key":d.key,"name":d.name,"category":category_key(d.category)})).collect::<Vec<_>>()})
        }
    };
    let bytes = serde_json::to_vec(&value)
        .map_err(|_| "Could not encode taskbar device selection.".to_owned())?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err("Taskbar device selection is too large.".into());
    }
    Ok(bytes)
}
// Deserialize the exact v1 schema rather than a generic JSON map. A generic
// Value silently accepts duplicate fields by keeping the last value, allowing
// e.g. an unknown version followed by "version":1 to masquerade as valid v1.
#[derive(Deserialize)]
#[serde(tag = "mode", rename_all = "lowercase", deny_unknown_fields)]
enum StoredSelection {
    Auto {
        version: u64,
    },
    Custom {
        version: u64,
        devices: Vec<MapObject<StoredDevice>>,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredDevice {
    key: String,
    name: String,
    category: String,
}

// Derived structs and internally tagged enums may also deserialize from
// tuple-like arrays. Force both root and device records to remain objects,
// exactly as v1 always required.
struct MapObject<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for MapObject<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ObjectVisitor<T>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for ObjectVisitor<T> {
            type Value = MapObject<T>;
            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a JSON object")
            }
            fn visit_map<M: serde::de::MapAccess<'de>>(
                self,
                map: M,
            ) -> Result<Self::Value, M::Error> {
                T::deserialize(serde::de::value::MapAccessDeserializer::new(map)).map(MapObject)
            }
        }
        deserializer.deserialize_map(ObjectVisitor(std::marker::PhantomData))
    }
}

fn decode(bytes: &[u8]) -> Result<Selection, String> {
    fn invalid() -> String {
        "Invalid or newer taskbar device selection. Nothing was overwritten.".into()
    }
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(invalid());
    }
    let MapObject(stored): MapObject<StoredSelection> =
        serde_json::from_slice(bytes).map_err(|_| invalid())?;
    let selection = match stored {
        StoredSelection::Auto { version: 1 } => Selection::Auto,
        StoredSelection::Custom {
            version: 1,
            devices,
        } => {
            if devices.len() > MAX_SELECTED_DEVICES {
                return Err(invalid());
            }
            Selection::Custom(
                devices
                    .into_iter()
                    .map(|MapObject(device)| {
                        Ok(SelectedDevice {
                            key: device.key,
                            name: device.name,
                            category: parse_category(&device.category).ok_or_else(invalid)?,
                        })
                    })
                    .collect::<Result<Vec<_>, String>>()?,
            )
        }
        _ => return Err(invalid()),
    };
    validate(selection).map_err(|_| invalid())
}

fn read_bytes(path: &Path) -> Result<Option<Vec<u8>>, String> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("Could not read taskbar device selection: {e}")),
    };
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("Could not read taskbar device selection: {e}"))?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err("Taskbar device selection is too large. Nothing was overwritten.".into());
    }
    Ok(Some(bytes))
}

pub struct SelectionStore {
    path: PathBuf,
    loaded: Option<Vec<u8>>,
    current: Selection,
}
impl SelectionStore {
    /// Separate from the existing global tray visibility preference. Missing
    /// file means Auto; an unknown/corrupt file is preserved, never reset.
    pub fn load_default() -> Result<Self, String> {
        let local = std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .ok_or("Windows did not provide an app-data directory for taskbar device selection.")?;
        let local = PathBuf::from(local);
        if !local.is_absolute() {
            return Err("Windows local app-data directory is not absolute.".into());
        }
        Self::load(
            local
                .join("KaijusDashboard")
                .join("peripheral-taskbar-devices.v1"),
        )
    }
    pub fn load(path: PathBuf) -> Result<Self, String> {
        let loaded = read_bytes(&path)?;
        let current = match loaded.as_deref() {
            Some(bytes) => decode(bytes)?,
            None => Selection::Auto,
        };
        Ok(Self {
            path,
            loaded,
            current,
        })
    }
    pub fn current(&self) -> &Selection {
        &self.current
    }
    pub fn set(&mut self, next: Selection) -> Result<(), String> {
        let next = validate(next)?;
        // A no-op must not acknowledge a stale or malformed on-disk file.
        // Avoid creating/replacing files when the loaded snapshot is unchanged.
        if self.current == next {
            return if read_bytes(&self.path)? == self.loaded {
                Ok(())
            } else {
                Err("Taskbar device selection changed on disk. Restart the dashboard before saving. Nothing was overwritten.".into())
            };
        }
        let parent = self
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or("Could not resolve taskbar device selection folder.")?;
        fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create taskbar device selection folder: {e}"))?;
        // Cooperative lock and exact-byte compare protect stale concurrent
        // app sessions, including externally changed or corrupt settings.
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.path.with_extension("v1.lock"))
            .map_err(|e| format!("Could not open taskbar device selection lock: {e}"))?;
        lock.try_lock()
            .map_err(|e| format!("Taskbar device selection is busy: {e}"))?;
        if read_bytes(&self.path)? != self.loaded {
            return Err("Taskbar device selection changed on disk. Restart the dashboard before saving. Nothing was overwritten.".into());
        }
        let data = encode(&next)?;
        let (mut file, temporary) = loop {
            let n = TEMP_ID.fetch_add(1, Ordering::Relaxed);
            let temporary =
                parent.join(format!(".battery-selection-{}-{n}.tmp", std::process::id()));
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)
            {
                Ok(file) => break (file, temporary),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => {
                    return Err(format!(
                        "Could not create temporary taskbar device selection: {e}"
                    ));
                }
            }
        };
        let result = (|| {
            file.write_all(&data)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&temporary, &self.path)
        })();
        if let Err(e) = result {
            let _ = fs::remove_file(&temporary);
            return Err(format!(
                "Could not save taskbar device selection. Previous settings were preserved: {e}"
            ));
        }
        self.loaded = Some(data);
        self.current = next;
        Ok(())
    }
}
