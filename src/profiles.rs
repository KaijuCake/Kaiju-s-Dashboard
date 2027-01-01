//! Named desktop arrangements and global keyboard shortcuts.
//!
//! Layouts deliberately store physical target identity, not the temporary
//! DISPLAYn/source number. A restore never enables/disables a display or
//! chooses an arbitrary substitute when the user's setup has changed.
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

use crate::model::{DisplayPosition, DisplayTile};

#[allow(dead_code)]
#[path = "layout_geometry.rs"]
mod geometry;

const HEADER: &str = "KAIJUS-LAYOUT-PROFILES\t1";
const SLOTS: usize = 9;
const ACTIONS: usize = SLOTS + 3;
const HOTKEY_BASE: i32 = 0x5a00;
const MAX_FILE: usize = 256 * 1024;
const MAX_DISPLAYS: usize = 32;
const MAX_IDENTITY: usize = 2048;
static TEMP_ID: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Debug, Eq, PartialEq)]
struct StoredDisplay {
    target: String,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    primary: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LayoutProfile {
    pub name: String,
    /// The permanent shortcut slot. Removing another profile never renumbers it.
    pub slot: usize,
    displays: Vec<StoredDisplay>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProfilePlan {
    pub expected: Vec<DisplayTile>,
    pub positions: Vec<DisplayPosition>,
    pub primary: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HotkeyAction {
    Restore(usize),
    MakePrimary,
    DimLinked,
    BrightenLinked,
}

impl HotkeyAction {
    fn index(self) -> Result<usize, String> {
        match self {
            Self::Restore(slot @ 1..=SLOTS) => Ok(slot - 1),
            Self::MakePrimary => Ok(SLOTS),
            Self::DimLinked => Ok(SLOTS + 1),
            Self::BrightenLinked => Ok(SLOTS + 2),
            Self::Restore(_) => Err("Profile shortcut slot must be 1–9.".into()),
        }
    }

    fn at(index: usize) -> Self {
        match index {
            0..SLOTS => Self::Restore(index + 1),
            SLOTS => Self::MakePrimary,
            n if n == SLOTS + 1 => Self::DimLinked,
            n if n == SLOTS + 2 => Self::BrightenLinked,
            _ => unreachable!("registered shortcut index out of range"),
        }
    }
}

/// Letters, digits, or F1–F11. Windows-reserved F12 and bare/AltGr
/// shortcuts are excluded. At least two modifiers are required.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HotkeyChord {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub key: u16,
}

impl HotkeyChord {
    fn validate(self) -> Result<(), String> {
        let modifiers = self.ctrl as u8 + self.alt as u8 + self.shift as u8;
        if modifiers < 2 || (self.ctrl && self.alt && !self.shift) {
            return Err(
                "Use Ctrl+Shift, Alt+Shift, or Ctrl+Alt+Shift to avoid ordinary typing and AltGr."
                    .into(),
            );
        }
        if !matches!(self.key, 0x30..=0x39 | 0x41..=0x5a | 0x70..=0x7a) {
            return Err("Use a letter, digit or F1–F11 for the shortcut.".into());
        }
        Ok(())
    }

    /// Parse a user-entered shortcut such as "Ctrl+Shift+F2".
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut chord = Self {
            ctrl: false,
            alt: false,
            shift: false,
            key: 0,
        };
        for part in text.split('+') {
            let part = part.trim().to_ascii_uppercase();
            match part.as_str() {
                "CTRL" | "CONTROL" if !chord.ctrl => chord.ctrl = true,
                "ALT" if !chord.alt => chord.alt = true,
                "SHIFT" if !chord.shift => chord.shift = true,
                key if chord.key == 0 => {
                    if key.len() == 1 && key.as_bytes()[0].is_ascii_alphanumeric() {
                        chord.key = u16::from(key.as_bytes()[0]);
                    } else if let Some(number) = key.strip_prefix('F') {
                        let number: u16 = number.parse().map_err(|_| "Invalid function key.")?;
                        if !(1..=11).contains(&number) {
                            return Err("Use F1–F11 for a function-key shortcut.".into());
                        }
                        chord.key = 0x6f + number;
                    } else {
                        return Err("Enter a shortcut such as Ctrl+Shift+F2.".into());
                    }
                }
                _ => {
                    return Err(
                        "A shortcut must contain exactly one key and no duplicate modifiers."
                            .into(),
                    );
                }
            }
        }
        chord.validate()?;
        Ok(chord)
    }

    /// Match the actual WM_HOTKEY virtual key and modifier word. An action
    /// ID may be reused after rebinding, but a queued old chord must not fire.
    /// https://learn.microsoft.com/windows/win32/inputdev/wm-hotkey
    fn matches_notification(self, lparam: isize) -> bool {
        let expected = u16::from(self.alt) | u16::from(self.ctrl) << 1 | u16::from(self.shift) << 2;
        let packet = lparam as u32;
        let modifiers = packet as u16;
        let key = (packet >> 16) as u16;
        modifiers == expected && key == self.key
    }

    pub fn label(self) -> String {
        let mut text = String::new();
        for (enabled, name) in [
            (self.ctrl, "Ctrl+"),
            (self.alt, "Alt+"),
            (self.shift, "Shift+"),
        ] {
            if enabled {
                text.push_str(name);
            }
        }
        if (0x70..=0x7a).contains(&self.key) {
            text.push_str(&format!("F{}", self.key - 0x6f));
        } else if let Some(key) = char::from_u32(u32::from(self.key)) {
            text.push(key);
        }
        text
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HotkeyBindings {
    chords: [Option<HotkeyChord>; ACTIONS],
}

impl Default for HotkeyBindings {
    fn default() -> Self {
        Self {
            chords: std::array::from_fn(|i| {
                Some(HotkeyChord {
                    ctrl: true,
                    alt: true,
                    shift: true,
                    key: match i {
                        0..SLOTS => 0x31 + i as u16,
                        SLOTS => 0x50,
                        n if n == SLOTS + 1 => 0x76, // F7
                        _ => 0x77,                   // F8
                    },
                })
            }),
        }
    }
}

impl HotkeyBindings {
    pub fn get(&self, action: HotkeyAction) -> Option<HotkeyChord> {
        self.chords.get(action.index().ok()?).copied().flatten()
    }

    fn set(&mut self, action: HotkeyAction, chord: Option<HotkeyChord>) -> Result<(), String> {
        let index = action.index()?;
        if let Some(chord) = chord {
            chord.validate()?;
            if self
                .chords
                .iter()
                .enumerate()
                .any(|(i, v)| i != index && *v == Some(chord))
            {
                return Err("That shortcut is already assigned in the dashboard.".into());
            }
        }
        self.chords[index] = chord;
        Ok(())
    }

    /// Saved slot bindings remain editable and durable, but only a slot
    /// with an actual saved layout should reserve a global shortcut.
    pub fn active_for_profiles(&self, profiles: &[LayoutProfile]) -> Self {
        let mut active = self.clone();
        for index in 0..SLOTS {
            if !profiles.iter().any(|p| p.slot == index + 1) {
                active.chords[index] = None;
            }
        }
        active
    }

    fn matches_registration(&self, id: i32, chord: HotkeyChord) -> bool {
        let index = id
            .checked_sub(HOTKEY_BASE)
            .and_then(|index| usize::try_from(index).ok());
        index.and_then(|index| self.chords.get(index)) == Some(&Some(chord))
    }

    /// Plan registrations for enabled bindings not yet registered. Retry
    /// never duplicates an already registered ID or quietly rebinds one.
    fn missing_registrations(
        &self,
        registered: &[(i32, HotkeyChord)],
    ) -> Result<Vec<(i32, HotkeyChord)>, String> {
        self.validate()?;
        for &(id, chord) in registered {
            if !self.matches_registration(id, chord) {
                return Err("Shortcut retry requires the same saved bindings.".into());
            }
        }
        Ok(self
            .chords
            .iter()
            .enumerate()
            .filter_map(|(index, chord)| {
                let id = HOTKEY_BASE + index as i32;
                let chord = (*chord)?;
                (!registered.iter().any(|&(existing, _)| existing == id)).then_some((id, chord))
            })
            .collect())
    }

    fn validate(&self) -> Result<(), String> {
        let mut seen = Vec::new();
        for chord in self.chords.iter().flatten() {
            chord.validate()?;
            if seen.contains(chord) {
                return Err("Duplicate keyboard shortcuts in the profile store.".into());
            }
            seen.push(*chord);
        }
        Ok(())
    }
}

pub struct ProfileStore {
    path: PathBuf,
    loaded_bytes: Option<Vec<u8>>,
    profiles: Vec<LayoutProfile>,
    bindings: HotkeyBindings,
}

impl ProfileStore {
    pub fn load_default() -> Result<Self, String> {
        let local = std::env::var_os("LOCALAPPDATA")
            .filter(|value| !value.is_empty())
            .ok_or("Windows did not provide a local app-data folder. Layouts cannot be saved.")?;
        let local = PathBuf::from(local);
        if !local.is_absolute() {
            return Err("The Windows local app-data directory is not absolute.".into());
        }
        Self::load(local.join("KaijusDashboard").join("layout-profiles.v1"))
    }

    pub fn load(path: PathBuf) -> Result<Self, String> {
        let loaded_bytes = read_bytes(&path)?;
        let (profiles, bindings) = match loaded_bytes.as_deref() {
            None => (Vec::new(), HotkeyBindings::default()),
            Some(bytes) => {
                let data = std::str::from_utf8(bytes).map_err(
                    |_| "Layout profile file is not valid UTF-8. Nothing was overwritten.",
                )?;
                decode(data).map_err(|e| {
                    format!("Invalid layout profile file: {e}. Nothing was overwritten.")
                })?
            }
        };
        Ok(Self {
            path,
            loaded_bytes,
            profiles,
            bindings,
        })
    }

    pub fn profiles(&self) -> &[LayoutProfile] {
        &self.profiles
    }

    pub fn bindings(&self) -> &HotkeyBindings {
        &self.bindings
    }

    pub fn save(&mut self, name: &str, tiles: &[DisplayTile]) -> Result<(), String> {
        let name = checked_name(name)?;
        let slot = if let Some(profile) = self.profiles.iter().find(|p| same_name(&p.name, name)) {
            profile.slot
        } else {
            (1..=SLOTS)
                .find(|slot| !self.profiles.iter().any(|p| p.slot == *slot))
                .ok_or(
                    "All nine layout slots are used. Choose a slot to replace or remove a profile.",
                )?
        };
        self.save_to_slot(slot, name, tiles)
    }

    /// Replace this explicit slot, retaining that slot's shortcut even when
    /// the profile name changes. Caller must make replacement clear in the UI.
    pub fn save_to_slot(
        &mut self,
        slot: usize,
        name: &str,
        tiles: &[DisplayTile],
    ) -> Result<(), String> {
        HotkeyAction::Restore(slot).index()?;
        let name = checked_name(name)?;
        if self
            .profiles
            .iter()
            .any(|p| p.slot != slot && same_name(&p.name, name))
        {
            return Err("That layout name is already assigned to another slot.".into());
        }
        let displays = capture(tiles)?;
        let mut profiles = self.profiles.clone();
        profiles.retain(|p| p.slot != slot);
        profiles.push(LayoutProfile {
            name: name.into(),
            slot,
            displays,
        });
        profiles.sort_by_key(|p| p.slot);
        self.commit(profiles, self.bindings.clone())
    }

    pub fn remove(&mut self, name: &str) -> Result<(), String> {
        let mut profiles = self.profiles.clone();
        let before = profiles.len();
        profiles.retain(|p| !same_name(&p.name, name));
        if profiles.len() == before {
            return Err("That layout profile no longer exists.".into());
        }
        self.commit(profiles, self.bindings.clone())
    }

    pub fn set_binding(
        &mut self,
        action: HotkeyAction,
        chord: Option<HotkeyChord>,
    ) -> Result<(), String> {
        let mut bindings = self.bindings.clone();
        bindings.set(action, chord)?;
        self.commit(self.profiles.clone(), bindings)
    }

    fn ensure_current(&self) -> Result<(), String> {
        if read_bytes(&self.path)? != self.loaded_bytes {
            return Err("Saved layouts have changed on disk. Refresh before restoring. Nothing was applied.".into());
        }
        Ok(())
    }

    pub fn plan(&self, name: &str, current: &[DisplayTile]) -> Result<ProfilePlan, String> {
        self.ensure_current()?;
        let profile = self
            .profiles
            .iter()
            .find(|p| same_name(&p.name, name))
            .ok_or("That layout profile no longer exists.")?;
        restore_plan(profile, current)
    }

    pub fn plan_slot(&self, slot: usize, current: &[DisplayTile]) -> Result<ProfilePlan, String> {
        HotkeyAction::Restore(slot).index()?;
        self.ensure_current()?;
        let profile = self
            .profiles
            .iter()
            .find(|p| p.slot == slot)
            .ok_or("No layout is saved to that shortcut slot.")?;
        restore_plan(profile, current)
    }

    fn commit(
        &mut self,
        profiles: Vec<LayoutProfile>,
        bindings: HotkeyBindings,
    ) -> Result<(), String> {
        if profiles == self.profiles && bindings == self.bindings {
            return if read_bytes(&self.path)? == self.loaded_bytes {
                Ok(())
            } else {
                Err("Saved layouts have changed on disk. Refresh before editing. Nothing was overwritten.".into())
            };
        }
        let data = encode(&profiles, &bindings);
        // Validate the exact data before replacing anything on disk.
        if data.len() > MAX_FILE || decode(&data)? != (profiles.clone(), bindings.clone()) {
            return Err("Layout profile validation failed. Nothing was saved.".into());
        }
        atomic_write(&self.path, self.loaded_bytes.as_deref(), data.as_bytes())?;
        self.loaded_bytes = Some(data.into_bytes());
        self.profiles = profiles;
        self.bindings = bindings;
        Ok(())
    }
}

fn read_bytes(path: &Path) -> Result<Option<Vec<u8>>, String> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("Could not open layout profiles: {e}")),
    };
    let mut bytes = Vec::new();
    file.take((MAX_FILE + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("Could not read layout profiles: {e}"))?;
    if bytes.len() > MAX_FILE {
        return Err("Layout profile file is larger than expected. Nothing was overwritten.".into());
    }
    Ok(Some(bytes))
}

fn atomic_write(path: &Path, expected: Option<&[u8]>, data: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or("Cannot resolve layout profile storage folder.")?;
    fs::create_dir_all(parent).map_err(|e| format!("Could not create profile storage: {e}"))?;
    // Local app instances in different Windows sessions share app-data. An OS
    // lock serializes compare-and-replace; the handle drops even on crash.
    // Compare exact bytes so an edited, corrupt or unknown-version file is
    // never overwritten by a stale app instance.
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path.with_extension("v1.lock"))
        .map_err(|e| format!("Could not open the layout profile lock: {e}"))?;
    lock.try_lock().map_err(|e| {
        format!("Another dashboard session may be saving layouts ({e}). Try again.")
    })?;
    if read_bytes(path)?.as_deref() != expected {
        return Err("Saved layouts have changed on disk. Reload layouts before saving. Nothing was overwritten.".into());
    }
    // File is in the same directory, guaranteeing rename never crosses a volume.
    let (mut file, temporary) = loop {
        let number = TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let temporary = parent.join(format!(
            ".layout-profile-{}-{number}.tmp",
            std::process::id()
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
        {
            Ok(file) => break (file, temporary),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(format!(
                    "Could not create a new temporary profile file: {e}"
                ));
            }
        }
    };
    let result = (|| {
        file.write_all(data)?;
        file.sync_all()?;
        drop(file);
        // std::fs::rename replaces an existing destination on the same
        // filesystem atomically; do not remove the previous file first.
        fs::rename(&temporary, path)
    })();
    if let Err(e) = result {
        let _ = fs::remove_file(&temporary);
        return Err(format!(
            "Could not save layout profiles. Previous settings were preserved: {e}"
        ));
    }
    Ok(())
}

fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

pub(crate) fn checked_name(name: &str) -> Result<&str, String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 48 || name.chars().any(char::is_control) {
        return Err(
            "Enter a layout name containing 1–48 characters and no control characters.".into(),
        );
    }
    Ok(name)
}

fn target_key(tile: &DisplayTile) -> Result<String, String> {
    // layout::Snapshot constructs "(source endpoints):(target endpoints):physical-interface".
    // Only the last portion survives a route rename or adapter LUID change.
    let target = tile.route_key.splitn(3, ':').nth(2)
        .filter(|key| !key.is_empty() && key.len() <= MAX_IDENTITY && !key.chars().any(char::is_control))
        .ok_or("Windows did not report a stable physical display identity. Refresh displays before saving layouts.")?;
    Ok(target.to_ascii_uppercase())
}

/// In-memory, hardware-free fixtures for the native UI smoke. Every shortcut
/// is disabled so constructing the mock dashboard cannot reserve OS hotkeys.
#[cfg(all(test, windows))]
pub(crate) fn mock_profiles_for_ui(tiles: &[DisplayTile]) -> (Vec<LayoutProfile>, HotkeyBindings) {
    let displays = capture(tiles).expect("valid synthetic display layout");
    let profiles = vec![
        LayoutProfile {
            name: "Desk setup".into(),
            slot: 1,
            displays: displays.clone(),
        },
        LayoutProfile {
            name: "Focus setup".into(),
            slot: 2,
            displays,
        },
    ];
    (
        profiles,
        HotkeyBindings {
            chords: [None; ACTIONS],
        },
    )
}

fn capture(tiles: &[DisplayTile]) -> Result<Vec<StoredDisplay>, String> {
    if tiles.is_empty() || tiles.len() > MAX_DISPLAYS {
        return Err(
            "A layout must contain at least one and no more than 32 active displays.".into(),
        );
    }
    let mut displays = Vec::with_capacity(tiles.len());
    for tile in tiles {
        let target = target_key(tile)?;
        if displays.iter().any(|d: &StoredDisplay| d.target == target) {
            return Err(
                "Two active displays share a physical identity. Saving would be ambiguous.".into(),
            );
        }
        displays.push(StoredDisplay {
            target,
            x: tile.x,
            y: tile.y,
            width: tile.width,
            height: tile.height,
            primary: tile.primary,
        });
    }
    let positions = geometry::current_positions(tiles);
    if geometry::validate_arrangement(tiles, &positions)? != positions {
        return Err(
            "The primary display is not at the Windows desktop origin. Refresh displays.".into(),
        );
    }
    validate_stored(&displays)?;
    Ok(displays)
}

fn validate_stored(displays: &[StoredDisplay]) -> Result<(), String> {
    if displays.is_empty() || displays.len() > MAX_DISPLAYS {
        return Err("Invalid number of stored displays".into());
    }
    let tiles: Vec<_> = displays
        .iter()
        .enumerate()
        .map(|(i, d)| DisplayTile {
            device_name: i.to_string(),
            route_key: d.target.clone(),
            x: d.x,
            y: d.y,
            width: d.width,
            height: d.height,
            primary: d.primary,
        })
        .collect();
    if displays.iter().any(|d| {
        d.target.is_empty()
            || d.target.len() > MAX_IDENTITY
            || d.target.chars().any(char::is_control)
            || d.target != d.target.to_ascii_uppercase()
    }) {
        return Err("Invalid physical identity in stored layout".into());
    }
    let positions = geometry::current_positions(&tiles);
    if geometry::validate_arrangement(&tiles, &positions)? != positions {
        return Err("Stored layout has an invalid primary origin".into());
    }
    Ok(())
}

fn restore_plan(profile: &LayoutProfile, current: &[DisplayTile]) -> Result<ProfilePlan, String> {
    let observed = capture(current)?;
    if observed.len() != profile.displays.len() {
        return Err("This layout was saved with a different set of active screens. Connect or configure the matching displays in Windows Display settings before restoring it.".into());
    }
    let mut primary = None;
    let mut positions = Vec::with_capacity(current.len());
    for (tile, observed) in current.iter().zip(observed) {
        let saved = profile.displays.iter().find(|d| d.target == observed.target)
            .ok_or("A saved physical display is missing. Connect the matching setup before restoring this layout.")?;
        if (saved.width, saved.height) != (observed.width, observed.height) {
            return Err("The current display sizes differ from this saved layout. Restore the matching resolution and rotation first.".into());
        }
        if saved.primary {
            primary = Some(tile.device_name.clone());
        }
        positions.push(DisplayPosition {
            device_name: tile.device_name.clone(),
            x: saved.x,
            y: saved.y,
        });
    }
    let primary = primary.ok_or("The saved primary display is not active.")?;
    validate_plan(current, positions, primary)
}

/// Make a selected display primary without changing relative screen positions.
pub fn primary_plan(tiles: &[DisplayTile], device_name: &str) -> Result<ProfilePlan, String> {
    capture(tiles)?;
    let primary = tiles
        .iter()
        .find(|tile| tile.device_name.eq_ignore_ascii_case(device_name))
        .ok_or("Select an active display before making it primary.")?
        .device_name
        .clone();
    validate_plan(tiles, geometry::current_positions(tiles), primary)
}

fn validate_plan(
    current: &[DisplayTile],
    positions: Vec<DisplayPosition>,
    primary: String,
) -> Result<ProfilePlan, String> {
    let mut geometry_tiles = current.to_vec();
    for tile in &mut geometry_tiles {
        tile.primary = tile.device_name.eq_ignore_ascii_case(&primary);
    }
    // Rebase all positions on the new primary, preserving distances between
    // monitors. Worker must revalidate live hardware before applying.
    let positions = geometry::validate_arrangement(&geometry_tiles, &positions)?;
    Ok(ProfilePlan {
        expected: current.to_vec(),
        positions,
        primary,
    })
}

fn hex(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len() * 2);
    for b in text.as_bytes() {
        use std::fmt::Write;
        let _ = write!(encoded, "{b:02x}");
    }
    encoded
}

fn unhex(text: &str) -> Result<String, String> {
    if !text.is_ascii() || text.len() % 2 != 0 {
        return Err("Invalid text encoding".into());
    }
    let bytes: Result<Vec<_>, _> = (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16))
        .collect();
    String::from_utf8(bytes.map_err(|_| "Invalid hex text encoding")?)
        .map_err(|_| "Invalid UTF-8 text encoding".into())
}

fn encode(profiles: &[LayoutProfile], bindings: &HotkeyBindings) -> String {
    let mut data = format!("{HEADER}\n");
    for (i, chord) in bindings.chords.iter().enumerate() {
        use std::fmt::Write;
        if let Some(chord) = chord {
            let modifiers = chord.ctrl as u8 | (chord.alt as u8) << 1 | (chord.shift as u8) << 2;
            let _ = writeln!(data, "H\t{i}\t{modifiers}\t{}", chord.key);
        } else {
            let _ = writeln!(data, "H\t{i}\t0\t0");
        }
    }
    for profile in profiles {
        use std::fmt::Write;
        let _ = writeln!(
            data,
            "P\t{}\t{}\t{}",
            profile.slot,
            hex(&profile.name),
            profile.displays.len()
        );
        for d in &profile.displays {
            let _ = writeln!(
                data,
                "D\t{}\t{}\t{}\t{}\t{}\t{}",
                hex(&d.target),
                d.x,
                d.y,
                d.width,
                d.height,
                d.primary as u8
            );
        }
    }
    data
}

fn parse<T: std::str::FromStr>(value: &str) -> Result<T, String> {
    value.parse().map_err(|_| "Invalid profile number".into())
}

fn decode(data: &str) -> Result<(Vec<LayoutProfile>, HotkeyBindings), String> {
    let mut lines = data.lines();
    if lines.next() != Some(HEADER) {
        return Err("Unsupported layout profile version".into());
    }
    let mut bindings = HotkeyBindings {
        chords: [None; ACTIONS],
    };
    let mut assigned = [false; ACTIONS];
    for _ in 0..ACTIONS {
        let line = lines.next().ok_or("Truncated shortcut data")?;
        let fields: Vec<_> = line.split('\t').collect();
        let ["H", index, modifiers, key] = fields.as_slice() else {
            return Err("Invalid shortcut entry".into());
        };
        let index: usize = parse(index)?;
        let modifiers: u8 = parse(modifiers)?;
        let key: u16 = parse(key)?;
        if index >= ACTIONS || assigned[index] || modifiers & !7 != 0 {
            return Err("Invalid or duplicate shortcut entry".into());
        }
        assigned[index] = true;
        bindings.chords[index] = match (modifiers, key) {
            (0, 0) => None,
            _ => Some(HotkeyChord {
                ctrl: modifiers & 1 != 0,
                alt: modifiers & 2 != 0,
                shift: modifiers & 4 != 0,
                key,
            }),
        };
    }
    bindings.validate()?;
    let mut profiles: Vec<LayoutProfile> = Vec::new();
    while let Some(line) = lines.next() {
        let fields: Vec<_> = line.split('\t').collect();
        let ["P", slot, name, count] = fields.as_slice() else {
            return Err("Invalid layout profile record".into());
        };
        let slot: usize = parse(slot)?;
        HotkeyAction::Restore(slot).index()?;
        let name = unhex(name)?;
        if checked_name(&name)? != name
            || profiles
                .iter()
                .any(|p| p.slot == slot || same_name(&p.name, &name))
        {
            return Err("Invalid or duplicate layout profile name or slot".into());
        }
        let count: usize = parse(count)?;
        if count == 0 || count > MAX_DISPLAYS {
            return Err("Invalid stored display count".into());
        }
        let mut displays = Vec::with_capacity(count);
        for _ in 0..count {
            let line = lines.next().ok_or("Truncated stored display list")?;
            let fields: Vec<_> = line.split('\t').collect();
            let ["D", target, x, y, width, height, primary] = fields.as_slice() else {
                return Err("Invalid stored display record".into());
            };
            let primary = match *primary {
                "0" => false,
                "1" => true,
                _ => return Err("Invalid stored primary flag".into()),
            };
            displays.push(StoredDisplay {
                target: unhex(target)?,
                x: parse(x)?,
                y: parse(y)?,
                width: parse(width)?,
                height: parse(height)?,
                primary,
            });
        }
        validate_stored(&displays)?;
        profiles.push(LayoutProfile {
            name,
            slot,
            displays,
        });
    }
    profiles.sort_by_key(|p| p.slot);
    Ok((profiles, bindings))
}

#[cfg(windows)]
pub struct Hotkeys {
    window: windows_sys::Win32::Foundation::HWND,
    registered: Vec<(i32, HotkeyChord)>,
    // Failed unregistrations are not usable actions. Retry release before
    // reusing their IDs so the OS can never have two competing registrations.
    retiring: Vec<(i32, HotkeyChord)>,
    failures: Vec<String>,
}

#[cfg(windows)]
impl Hotkeys {
    pub fn register_configured(
        window: windows_sys::Win32::Foundation::HWND,
        bindings: &HotkeyBindings,
    ) -> Self {
        let mut result = Self {
            window,
            registered: Vec::new(),
            retiring: Vec::new(),
            failures: Vec::new(),
        };
        result.reconcile(bindings);
        result
    }

    /// Enable newly populated slots, release removed/changed slots, and
    /// retry prior conflicts without dropping any unchanged registration.
    pub fn reconcile(&mut self, bindings: &HotkeyBindings) {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey, UnregisterHotKey,
        };
        self.failures.clear();
        if self.window.is_null() {
            self.failures
                .push("Global shortcuts require the dashboard window.".into());
            return;
        }
        if let Err(error) = bindings.validate() {
            self.failures.push(error);
            return;
        }
        let mut retiring = std::mem::take(&mut self.retiring);
        self.registered.retain(|&(id, chord)| {
            if bindings.matches_registration(id, chord) {
                true
            } else {
                retiring.push((id, chord));
                false
            }
        });
        for (id, chord) in retiring {
            if unsafe { UnregisterHotKey(self.window, id) } == 0 {
                self.failures.push(format!(
                    "Could not release {} ({}). Refresh or restart to retry.",
                    chord.label(),
                    io::Error::last_os_error()
                ));
                self.retiring.push((id, chord));
            }
        }
        let missing = match bindings.missing_registrations(&self.registered) {
            Ok(missing) => missing,
            Err(error) => {
                self.failures.push(error);
                return;
            }
        };
        for (id, chord) in missing {
            if self
                .retiring
                .iter()
                .any(|&(retiring_id, _)| retiring_id == id)
            {
                continue;
            }
            let modifiers = MOD_NOREPEAT
                | if chord.ctrl { MOD_CONTROL } else { 0 }
                | if chord.alt { MOD_ALT } else { 0 }
                | if chord.shift { MOD_SHIFT } else { 0 };
            if unsafe { RegisterHotKey(self.window, id, modifiers, u32::from(chord.key)) } != 0 {
                self.registered.push((id, chord));
            } else {
                self.failures.push(format!(
                    "{} is unavailable ({}). Retry with Refresh or use dashboard controls.",
                    chord.label(),
                    io::Error::last_os_error()
                ));
            }
        }
    }

    pub fn action(&self, id: usize, lparam: isize) -> Option<HotkeyAction> {
        let id = i32::try_from(id).ok()?;
        let (_, chord) = self
            .registered
            .iter()
            .find(|(registered, _)| *registered == id)?;
        if !chord.matches_notification(lparam) {
            return None;
        }
        Some(HotkeyAction::at((id - HOTKEY_BASE) as usize))
    }

    pub fn failures(&self) -> &[String] {
        &self.failures
    }
}

#[cfg(windows)]
impl Drop for Hotkeys {
    fn drop(&mut self) {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::UnregisterHotKey;
        for (id, _) in self.registered.drain(..).chain(self.retiring.drain(..)) {
            unsafe { UnregisterHotKey(self.window, id) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tile(name: &str, identity: &str, x: i32, y: i32, primary: bool) -> DisplayTile {
        DisplayTile {
            device_name: name.into(),
            route_key: format!("(0,1,1):(0,1,2):{identity}"),
            x,
            y,
            width: 1920,
            height: 1080,
            primary,
        }
    }

    fn desktop() -> Vec<DisplayTile> {
        vec![
            tile("DISPLAY1", "\\\\?\\DISPLAY#ABC", 0, 0, true),
            tile("DISPLAY2", "\\\\?\\DISPLAY#DEF", 1920, 0, false),
        ]
    }

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "kaiju-profile-test-{}-{}",
                std::process::id(),
                TEMP_ID.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
        fn file(&self) -> PathBuf {
            self.0.join("layout-profiles.v1")
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn saved_layout_reopens_and_matches_physical_target_not_source_number() {
        let tmp = TempDir::new();
        let mut store = ProfileStore::load(tmp.file()).unwrap();
        store.save("Desk 生活", &desktop()).unwrap();
        let store = ProfileStore::load(tmp.file()).unwrap();
        let mut current = vec![
            tile("DISPLAY9", "\\\\?\\DISPLAY#DEF", 0, 0, true),
            tile("DISPLAY8", "\\\\?\\DISPLAY#ABC", -1920, 0, false),
        ];
        current[0].route_key = "(9,4,7):(8,2,3):\\\\?\\DISPLAY#DEF".into();
        let plan = store.plan_slot(1, &current).unwrap();
        assert_eq!(plan.expected, current);
        assert_eq!(plan.primary, "DISPLAY8");
        assert_eq!(plan.positions[0].x, 1920);
        assert_eq!(plan.positions[1].x, 0);
        assert_eq!(store.profiles()[0].name, "Desk 生活");
    }

    #[test]
    fn make_primary_preserves_all_relative_geometry_and_current_expected() {
        let tiles = desktop();
        let plan = primary_plan(&tiles, "display2").unwrap();
        assert_eq!(plan.expected, tiles);
        assert_eq!(plan.primary, "DISPLAY2");
        assert_eq!(plan.positions[0].x, -1920);
        assert_eq!(plan.positions[1].x, 0);
        assert!(primary_plan(&tiles, "unconnected").is_err());
    }

    #[test]
    fn rejects_partial_missing_changed_size_and_duplicate_identity() {
        let tmp = TempDir::new();
        let mut store = ProfileStore::load(tmp.file()).unwrap();
        let mut tiles = desktop();
        store.save("Desk", &tiles).unwrap();
        assert!(
            store
                .plan("Desk", &tiles[..1])
                .unwrap_err()
                .contains("different set")
        );
        tiles[1].route_key = tiles[1].route_key.replace("DEF", "XYZ");
        assert!(store.plan("Desk", &tiles).unwrap_err().contains("missing"));
        let mut tiles = desktop();
        tiles[1].width = 1280;
        assert!(
            store
                .plan("Desk", &tiles)
                .unwrap_err()
                .contains("sizes differ")
        );
        tiles[1].route_key = tiles[0].route_key.clone();
        assert!(
            store
                .save("Bad", &tiles)
                .unwrap_err()
                .contains("share a physical identity")
        );
        assert_eq!(store.profiles().len(), 1);
    }

    #[test]
    fn validates_topology_and_stable_slots_including_single_screen() {
        let tmp = TempDir::new();
        let mut store = ProfileStore::load(tmp.file()).unwrap();
        let tiles = desktop();
        store.save("Laptop only", &tiles[..1]).unwrap();
        store.save("Desk", &tiles).unwrap();
        assert!(store.plan("Laptop only", &tiles).is_err());
        store.remove("Laptop only").unwrap();
        assert_eq!(store.profiles()[0].slot, 2);
        store.save_to_slot(6, "Travel", &tiles[..1]).unwrap();
        store.save("desk", &tiles).unwrap();
        assert_eq!(store.profiles()[0].slot, 2);
        assert_eq!(store.profiles()[1].slot, 6);
        assert!(store.save_to_slot(1, "Travel", &tiles).is_err());
        assert!(store.save_to_slot(11, "Desk", &tiles).is_err());
        let mut bad = tiles;
        bad[1].x += 1;
        assert!(store.save("Gap", &bad).is_err());
        assert_eq!(
            ProfileStore::load(tmp.file()).unwrap().profiles(),
            store.profiles()
        );
    }

    #[test]
    fn corrupt_or_future_profile_files_are_never_replaced_by_load() {
        let tmp = TempDir::new();
        let mut store = ProfileStore::load(tmp.file()).unwrap();
        store.save("Desk", &desktop()).unwrap();
        let original = fs::read_to_string(tmp.file()).unwrap();
        for invalid in [
            original.replace(HEADER, "KAIJUS-LAYOUT-PROFILES\t2"),
            original
                .lines()
                .take(original.lines().count() - 1)
                .collect::<Vec<_>>()
                .join("\n"),
            original.replace("1920\t0\t1920", "1921\t0\t1920"),
        ] {
            fs::write(tmp.file(), &invalid).unwrap();
            assert!(ProfileStore::load(tmp.file()).is_err());
            assert_eq!(fs::read_to_string(tmp.file()).unwrap(), invalid);
        }
    }

    #[test]
    fn shortcut_validation_persistence_and_disable() {
        let tmp = TempDir::new();
        let mut store = ProfileStore::load(tmp.file()).unwrap();
        let action = HotkeyAction::Restore(1);
        assert_eq!(
            store.bindings().get(action).unwrap().label(),
            "Ctrl+Alt+Shift+1"
        );
        let chord = HotkeyChord::parse("Ctrl+Shift+F2").unwrap();
        assert!(HotkeyChord::parse("Ctrl+Alt+A").is_err());
        assert!(HotkeyChord::parse("Ctrl+Ctrl+Shift+F2").is_err());
        assert!(HotkeyChord::parse("Ctrl+Shift+F12").is_err());
        assert_eq!(
            store
                .bindings()
                .get(HotkeyAction::DimLinked)
                .unwrap()
                .label(),
            "Ctrl+Alt+Shift+F7"
        );
        assert_eq!(
            store
                .bindings()
                .get(HotkeyAction::BrightenLinked)
                .unwrap()
                .label(),
            "Ctrl+Alt+Shift+F8"
        );
        store.set_binding(action, Some(chord)).unwrap();
        assert_eq!(
            store.bindings().get(action).unwrap().label(),
            "Ctrl+Shift+F2"
        );
        assert!(
            store
                .set_binding(HotkeyAction::Restore(2), Some(chord))
                .is_err()
        );
        assert!(
            store
                .set_binding(action, Some(HotkeyChord { key: 0x7b, ..chord }))
                .is_err()
        );
        assert!(
            store
                .set_binding(
                    action,
                    Some(HotkeyChord {
                        ctrl: true,
                        alt: true,
                        shift: false,
                        key: 0x41
                    })
                )
                .is_err()
        );
        store.set_binding(HotkeyAction::MakePrimary, None).unwrap();
        let loaded = ProfileStore::load(tmp.file()).unwrap();
        assert_eq!(loaded.bindings().get(action), Some(chord));
        assert_eq!(loaded.bindings().get(HotkeyAction::MakePrimary), None);
    }

    #[test]
    fn stale_or_corrupt_after_load_is_not_overwritten() {
        let tmp = TempDir::new();
        let mut writer = ProfileStore::load(tmp.file()).unwrap();
        let mut stale = ProfileStore::load(tmp.file()).unwrap();
        writer.save("Desk", &desktop()).unwrap();
        let original = fs::read(tmp.file()).unwrap();
        assert!(
            stale
                .save("Travel", &desktop())
                .unwrap_err()
                .contains("changed on disk")
        );
        assert_eq!(fs::read(tmp.file()).unwrap(), original);
        assert!(stale.profiles().is_empty());
        fs::write(tmp.file(), b"UNSUPPORTED PROFILE DATA").unwrap();
        assert!(
            writer
                .remove("Desk")
                .unwrap_err()
                .contains("changed on disk")
        );
        assert_eq!(fs::read(tmp.file()).unwrap(), b"UNSUPPORTED PROFILE DATA");
        assert_eq!(writer.profiles().len(), 1);
    }

    #[test]
    fn stale_saved_layout_cannot_be_restored_by_name_or_shortcut() {
        let tmp = TempDir::new();
        let mut stale = ProfileStore::load(tmp.file()).unwrap();
        stale.save("Desk", &desktop()).unwrap();
        assert!(stale.plan_slot(1, &desktop()).is_ok());
        let mut other = ProfileStore::load(tmp.file()).unwrap();
        other.remove("Desk").unwrap();
        other.save("Different setup", &desktop()).unwrap();
        let replacement = fs::read(tmp.file()).unwrap();
        assert!(
            stale
                .plan("Desk", &desktop())
                .unwrap_err()
                .contains("Refresh")
        );
        assert!(
            stale
                .plan_slot(1, &desktop())
                .unwrap_err()
                .contains("Refresh")
        );
        assert_eq!(fs::read(tmp.file()).unwrap(), replacement);
        assert!(other.plan_slot(1, &desktop()).is_ok());
    }

    #[test]
    fn rebound_hotkey_rejects_old_or_mismatched_message_chord() {
        let previous = HotkeyChord::parse("Ctrl+Shift+F2").unwrap();
        let changed = HotkeyChord::parse("Alt+Shift+F4").unwrap();
        let packet = |mods: u16, key: u16| ((u32::from(key) << 16) | u32::from(mods)) as isize;
        let old_event = packet(0x0006, 0x71);
        let new_event = packet(0x0005, 0x73);
        assert!(previous.matches_notification(old_event));
        assert!(changed.matches_notification(new_event));
        assert!(!changed.matches_notification(old_event));
        assert!(!previous.matches_notification(new_event));
        assert!(!changed.matches_notification(packet(0x000d, 0x73))); // WIN added
        assert!(!changed.matches_notification(packet(0x0005, 0x71))); // old key
        assert!(!changed.matches_notification(packet(0x0006, 0x73))); // old modifiers
        assert!(!changed.matches_notification(0));
    }

    #[test]
    fn idempotent_profile_save_preserves_exact_legacy_bytes() {
        let tmp = TempDir::new();
        let path = tmp.file();
        let mut writer = ProfileStore::load(path.clone()).unwrap();
        let binding = writer.bindings().get(HotkeyAction::Restore(1));
        writer
            .set_binding(HotkeyAction::Restore(1), binding)
            .unwrap();
        assert!(!path.exists());
        writer.save("Desk", &desktop()).unwrap();
        let legacy = fs::read_to_string(&path).unwrap().replace('\n', "\r\n");
        fs::write(&path, &legacy).unwrap();
        let mut cached = ProfileStore::load(path.clone()).unwrap();
        cached.save("Desk", &desktop()).unwrap();
        cached
            .set_binding(HotkeyAction::Restore(1), binding)
            .unwrap();
        assert_eq!(fs::read(&path).unwrap(), legacy.as_bytes());
        let mut other = ProfileStore::load(path.clone()).unwrap();
        other.save("Travel", &desktop()).unwrap();
        let changed = fs::read(&path).unwrap();
        assert!(cached.save("Desk", &desktop()).is_err());
        assert!(
            cached
                .set_binding(HotkeyAction::Restore(1), binding)
                .is_err()
        );
        assert_eq!(fs::read(&path).unwrap(), changed);
    }

    #[test]
    fn registration_retry_only_attempts_missing_enabled_unchanged_chords() {
        let mut bindings = HotkeyBindings::default();
        bindings.set(HotkeyAction::Restore(2), None).unwrap();
        let initial = bindings.missing_registrations(&[]).unwrap();
        assert_eq!(initial.len(), ACTIONS - 1);
        let conflicted = initial[2];
        let registered: Vec<_> = initial
            .iter()
            .copied()
            .filter(|v| *v != conflicted)
            .collect();
        assert_eq!(
            bindings.missing_registrations(&registered).unwrap(),
            vec![conflicted]
        );
        assert!(bindings.missing_registrations(&initial).unwrap().is_empty());
        let mut changed = bindings.clone();
        changed
            .set(
                HotkeyAction::Restore(1),
                Some(HotkeyChord::parse("Ctrl+Shift+F1").unwrap()),
            )
            .unwrap();
        assert!(changed.missing_registrations(&registered).is_err());
    }

    #[test]
    fn empty_layout_slots_never_reserve_global_shortcuts() {
        let tmp = TempDir::new();
        let mut store = ProfileStore::load(tmp.file()).unwrap();
        let original = store.bindings().clone();
        let empty = original.active_for_profiles(store.profiles());
        let always = empty.missing_registrations(&[]).unwrap();
        assert_eq!(always.len(), 3);
        assert!(
            always
                .iter()
                .all(|&(id, _)| id >= HOTKEY_BASE + SLOTS as i32)
        );
        assert_eq!(store.bindings(), &original);

        store.save_to_slot(6, "Desk", &desktop()).unwrap();
        let populated = store.bindings().active_for_profiles(store.profiles());
        let added = populated.missing_registrations(&always).unwrap();
        assert_eq!(
            added,
            vec![(
                HOTKEY_BASE + 5,
                original.get(HotkeyAction::Restore(6)).unwrap()
            )]
        );
        let mut registered = always.clone();
        registered.extend(added);
        assert!(
            populated
                .missing_registrations(&registered)
                .unwrap()
                .is_empty()
        );

        store.remove("Desk").unwrap();
        let cleared = store.bindings().active_for_profiles(store.profiles());
        let retiring: Vec<_> = registered
            .iter()
            .copied()
            .filter(|&(id, chord)| !cleared.matches_registration(id, chord))
            .collect();
        assert_eq!(retiring[0].0, HOTKEY_BASE + 5);
        assert_eq!(retiring.len(), 1);
        assert!(cleared.missing_registrations(&always).unwrap().is_empty());
        assert_eq!(
            store.bindings(),
            &original,
            "saved shortcut definitions survive empty slots"
        );
    }

    #[test]
    fn another_save_holding_lock_does_not_overwrite() {
        let tmp = TempDir::new();
        let mut store = ProfileStore::load(tmp.file()).unwrap();
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(tmp.file().with_extension("v1.lock"))
            .unwrap();
        lock.try_lock().unwrap();
        assert!(
            store
                .save("Desk", &desktop())
                .unwrap_err()
                .contains("Another dashboard session")
        );
        assert!(!tmp.file().exists());
        drop(lock);
        store.save("Desk", &desktop()).unwrap();
        assert_eq!(store.profiles().len(), 1);
    }

    #[test]
    fn failed_save_does_not_mutate_in_memory_state() {
        let tmp = TempDir::new();
        let mut store = ProfileStore::load(tmp.file()).unwrap();
        // An existing directory cannot be replaced by the temporary file.
        fs::create_dir(tmp.file()).unwrap();
        assert!(store.save("Desk", &desktop()).is_err());
        assert!(store.profiles().is_empty());
        assert!(tmp.file().is_dir());
    }
}
