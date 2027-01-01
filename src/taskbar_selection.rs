//! User-selected taskbar battery entries, independent of global visibility.
//! No hardware access; identity keys match only the same provider/container.
use crate::peripherals::{DeviceCategory, PeripheralDevice, PeripheralSnapshot, ScanState};
use serde_json::{Value, json};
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
    if snapshot.state != ScanState::Ready {
        return None;
    }
    snapshot
        .lowest_connected()
        .or_else(|| snapshot.devices.iter().find(|d| d.is_connected()))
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
fn decode(bytes: &[u8]) -> Result<Selection, String> {
    fn invalid() -> String {
        "Invalid or newer taskbar device selection. Nothing was overwritten.".into()
    }
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(invalid());
    }
    let value: Value = serde_json::from_slice(bytes).map_err(|_| invalid())?;
    let obj = value.as_object().ok_or_else(invalid)?;
    if obj.get("version").and_then(Value::as_u64) != Some(1) {
        return Err(invalid());
    }
    let selection = match obj.get("mode").and_then(Value::as_str) {
        Some("auto") if obj.len() == 2 => Selection::Auto,
        Some("custom") if obj.len() == 3 => {
            let values = obj
                .get("devices")
                .and_then(Value::as_array)
                .ok_or_else(invalid)?;
            if values.len() > MAX_SELECTED_DEVICES {
                return Err(invalid());
            }
            let mut devices = Vec::with_capacity(values.len());
            for value in values {
                let device = value
                    .as_object()
                    .filter(|v| v.len() == 3)
                    .ok_or_else(invalid)?;
                let key = device
                    .get("key")
                    .and_then(Value::as_str)
                    .ok_or_else(invalid)?
                    .to_owned();
                let name = device
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or_else(invalid)?
                    .to_owned();
                let category = device
                    .get("category")
                    .and_then(Value::as_str)
                    .and_then(parse_category)
                    .ok_or_else(invalid)?;
                devices.push(SelectedDevice {
                    key,
                    name,
                    category,
                });
            }
            Selection::Custom(devices)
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
        if self.current == next {
            return Ok(());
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
