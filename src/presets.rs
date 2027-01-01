//! Pure linked-brightness planning and durable, per-user monitor presets.
//! Hardware I/O is deliberately supplied by the worker: a plan carries
//! stable monitor IDs, not reusable DISPLAYn names or physical handles.
use crate::model::{Monitor, Setting};
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write as _},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

const MAGIC: &[u8; 8] = b"KDJPRE01";
const MAX_PRESETS: usize = 100;
const MAX_MONITORS: usize = 128;
const MAX_NAME_BYTES: usize = 128;
const MAX_ID_BYTES: usize = 4096;
const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Write {
    pub id: String,
    pub setting: Setting,
    pub percent: u8,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Skipped {
    pub id: String,
    pub setting: Setting,
    pub reason: String,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Plan {
    pub writes: Vec<Write>,
    pub skipped: Vec<Skipped>,
    /// Signed percentage-point change shared by every linked display; None
    /// for literal presets. Targets are all clamped together, not separately.
    pub applied_delta: Option<i16>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WriteResult {
    pub write: Write,
    /// Hardware can round a requested value; return its accepted actual value.
    pub result: Result<u8, String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BatchResult {
    pub results: Vec<WriteResult>,
    pub skipped: Vec<Skipped>,
    pub applied_delta: Option<i16>,
}

impl BatchResult {
    pub fn is_partial(&self) -> bool {
        !self.skipped.is_empty() || self.results.iter().any(|r| r.result.is_err())
    }

    pub fn successful_count(&self) -> usize {
        self.results.iter().filter(|r| r.result.is_ok()).count()
    }
}

impl Plan {
    /// Execute on the hardware worker only. Continue after individual failures,
    /// reporting each requested write's real result and every skipped setting.
    pub fn execute(
        self,
        mut set: impl FnMut(&str, Setting, u8) -> Result<u8, String>,
    ) -> BatchResult {
        let results = self
            .writes
            .into_iter()
            .map(|write| {
                let result = set(&write.id, write.setting, write.percent).and_then(|actual| {
                    if actual <= 100 {
                        Ok(actual)
                    } else {
                        Err("The display returned an invalid percentage.".into())
                    }
                });
                WriteResult { write, result }
            })
            .collect();
        BatchResult {
            results,
            skipped: self.skipped,
            applied_delta: self.applied_delta,
        }
    }
}

fn settings() -> [Setting; 3] {
    [Setting::Brightness, Setting::Contrast, Setting::Volume]
}

fn value(monitor: &Monitor, setting: Setting) -> Option<u8> {
    match setting {
        Setting::Brightness => monitor.brightness,
        Setting::Contrast => monitor.contrast,
        Setting::Volume => monitor.volume,
    }
}

fn validate_monitor_ids(monitors: &[Monitor]) -> Result<(), String> {
    if monitors.len() > MAX_MONITORS {
        return Err("Too many active displays to plan monitor settings safely.".into());
    }
    let mut seen = HashSet::new();
    for monitor in monitors {
        if monitor.id.is_empty()
            || monitor.id.len() > MAX_ID_BYTES
            || monitor.id.chars().any(char::is_control)
            || !seen.insert(monitor.id.to_ascii_uppercase())
        {
            return Err("Windows reported a missing or duplicate display identity. Refresh displays before using linked controls or presets.".into());
        }
        if settings()
            .iter()
            .any(|&s| value(monitor, s).is_some_and(|v| v > 100))
        {
            return Err(
                "Windows reported an invalid monitor setting. Refresh displays and try again."
                    .into(),
            );
        }
    }
    Ok(())
}

/// Use an immutable snapshot captured at the beginning of a drag; compute
/// absolute target writes from that snapshot and coalesce them per monitor
/// with the existing worker queue. Never add a delta to an optimistically
/// updated snapshot during the same drag.
pub fn linked_brightness(
    monitors: &[Monitor],
    anchor_id: &str,
    target_percent: u8,
) -> Result<Plan, String> {
    validate_monitor_ids(monitors)?;
    if target_percent > 100 {
        return Err("Choose a brightness from 0 to 100.".into());
    }
    let anchor = monitors
        .iter()
        .find(|m| m.id.eq_ignore_ascii_case(anchor_id))
        .ok_or("The selected display is no longer connected.")?;
    let current = anchor
        .brightness
        .ok_or("The selected display does not support brightness control.")?;
    shift_validated(monitors, i16::from(target_percent) - i16::from(current))
}

/// One shared shift across all currently supported displays (e.g. a hotkey).
/// A display at either limit constrains the entire group so its relative
/// brightness difference is preserved. Unsupported displays are reported.
pub fn shift_brightness(monitors: &[Monitor], delta: i16) -> Result<Plan, String> {
    validate_monitor_ids(monitors)?;
    shift_validated(monitors, delta)
}

fn shift_validated(monitors: &[Monitor], delta: i16) -> Result<Plan, String> {
    let mut result = Plan::default();
    let mut lower = -100;
    let mut upper = 100;
    let mut supported = Vec::new();
    for monitor in monitors {
        if let Some(current) = monitor.brightness {
            lower = lower.max(-i16::from(current));
            upper = upper.min(100 - i16::from(current));
            supported.push((monitor, current));
        } else {
            result.skipped.push(Skipped {
                id: monitor.id.clone(),
                setting: Setting::Brightness,
                reason: "Brightness is unavailable on this display.".into(),
            });
        }
    }
    if supported.is_empty() {
        return Err("No active displays support brightness control.".into());
    }
    let actual = delta.clamp(lower, upper);
    result.applied_delta = Some(actual);
    // Include unchanged writes deliberately. On a drag reversing back to its
    // baseline, they supersede any queued targets from the previous tick.
    for (monitor, current) in supported {
        result.writes.push(Write {
            id: monitor.id.clone(),
            setting: Setting::Brightness,
            percent: (i16::from(current) + actual) as u8,
        });
    }
    Ok(result)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PresetMonitor {
    pub id: String,
    pub brightness: Option<u8>,
    pub contrast: Option<u8>,
    pub volume: Option<u8>,
}

impl PresetMonitor {
    fn value(&self, setting: Setting) -> Option<u8> {
        match setting {
            Setting::Brightness => self.brightness,
            Setting::Contrast => self.contrast,
            Setting::Volume => self.volume,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Preset {
    pub name: String,
    pub monitors: Vec<PresetMonitor>,
}

impl Preset {
    /// Capture supported percentages only. Unavailable controls never turn
    /// into a fabricated zero or a write to a different physical device.
    pub fn capture(name: &str, monitors: &[Monitor]) -> Result<Self, String> {
        validate_monitor_ids(monitors)?;
        let result = Self {
            name: normalize_name(name)?,
            monitors: monitors
                .iter()
                .filter(|m| settings().iter().any(|&s| value(m, s).is_some()))
                .map(|m| PresetMonitor {
                    id: m.id.clone(),
                    brightness: m.brightness,
                    contrast: m.contrast,
                    volume: m.volume,
                })
                .collect(),
        };
        validate_preset(&result)?;
        Ok(result)
    }

    /// Match on the full physical monitor-device path (case insensitive, as
    /// Windows uses it), never names/primary status/enumeration order.
    /// New/unlisted displays are untouched. Missing or newly unsupported
    /// saved settings are explicitly skipped so partial application is visible.
    pub fn plan(&self, monitors: &[Monitor]) -> Result<Plan, String> {
        validate_preset(self)?;
        validate_monitor_ids(monitors)?;
        let mut plan = Plan::default();
        for saved in &self.monitors {
            let current = monitors
                .iter()
                .find(|m| m.id.eq_ignore_ascii_case(&saved.id));
            for setting in settings() {
                let Some(percent) = saved.value(setting) else {
                    continue;
                };
                match current {
                    Some(m) if value(m, setting).is_some() => plan.writes.push(Write {
                        id: m.id.clone(),
                        setting,
                        percent,
                    }),
                    _ => plan.skipped.push(Skipped {
                        id: saved.id.clone(),
                        setting,
                        reason: if current.is_some() {
                            "That control is no longer available on this display."
                        } else {
                            "The saved display is not connected."
                        }
                        .into(),
                    }),
                }
            }
        }
        Ok(plan)
    }
}

pub(crate) fn normalize_name(name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_NAME_BYTES || trimmed.chars().any(char::is_control)
    {
        return Err(
            "Enter a preset name of up to 128 UTF-8 bytes, without control characters.".into(),
        );
    }
    Ok(trimmed.into())
}

fn validate_preset(preset: &Preset) -> Result<(), String> {
    if normalize_name(&preset.name)? != preset.name {
        return Err("Invalid preset name.".into());
    }
    if preset.monitors.is_empty() || preset.monitors.len() > MAX_MONITORS {
        return Err("A preset needs at least one supported monitor setting.".into());
    }
    let mut seen = HashSet::new();
    for m in &preset.monitors {
        if m.id.is_empty()
            || m.id.len() > MAX_ID_BYTES
            || m.id.chars().any(char::is_control)
            || !seen.insert(m.id.to_ascii_uppercase())
        {
            return Err("Invalid or duplicate saved display identity.".into());
        }
        let values: Vec<_> = settings().iter().filter_map(|&s| m.value(s)).collect();
        if values.is_empty() || values.iter().any(|&x| x > 100) {
            return Err("Invalid saved monitor percentage.".into());
        }
    }
    Ok(())
}

/// Byte- and revision-checked, bounded binary file, no dependencies or registry
/// mutation. A corrupt/unknown-version file is never silently replaced.
/// Users can keep independent layout and setting presets.
#[derive(Clone, Debug)]
pub struct PresetStore {
    path: PathBuf,
    revision: u64,
    loaded_bytes: Option<Vec<u8>>,
    pub presets: Vec<Preset>,
}

impl PresetStore {
    pub fn default_path() -> Result<PathBuf, String> {
        let appdata = std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .ok_or("Windows did not provide the local app data directory.")?;
        let appdata = PathBuf::from(appdata);
        if !appdata.is_absolute() {
            return Err("The local app data directory is not absolute.".into());
        }
        Ok(appdata.join("KaijusDashboard").join("settings-presets.v1"))
    }

    pub fn load_default() -> Result<Self, String> {
        Self::load_from(Self::default_path()?)
    }

    pub fn load_from(path: impl AsRef<Path>) -> Result<Self, String> {
        let path = path.as_ref().to_owned();
        let loaded_bytes = read_bytes(&path)?;
        let (revision, presets) = match loaded_bytes.as_deref() {
            Some(bytes) => decode(bytes)?,
            None => (0, vec![]),
        };
        Ok(Self {
            path,
            revision,
            loaded_bytes,
            presets,
        })
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn find(&self, name: &str) -> Option<&Preset> {
        self.presets
            .iter()
            .find(|p| same_name(&p.name, name.trim()))
    }

    /// Refuse a stale saved preset rather than silently applying settings
    /// from an old in-memory revision or an externally restored backup.
    pub fn find_current(&self, name: &str) -> Result<&Preset, String> {
        if read_bytes(&self.path)? != self.loaded_bytes {
            return Err(
                "Saved monitor settings have changed. Refresh before applying a preset.".into(),
            );
        }
        self.find(name)
            .ok_or_else(|| "That monitor preset no longer exists.".into())
    }

    /// Create or replace exactly one name after validating the capture.
    /// Mutate the in-memory store only after successful on-disk commit.
    pub fn capture(&mut self, name: &str, monitors: &[Monitor]) -> Result<(), String> {
        let preset = Preset::capture(name, monitors)?;
        let mut next = self.presets.clone();
        if let Some(existing) = next.iter_mut().find(|p| same_name(&p.name, &preset.name)) {
            *existing = preset;
        } else {
            next.push(preset);
        }
        self.commit(next)
    }

    pub fn remove(&mut self, name: &str) -> Result<(), String> {
        let mut next = self.presets.clone();
        let index = next
            .iter()
            .position(|p| same_name(&p.name, name.trim()))
            .ok_or("That settings preset no longer exists.")?;
        next.remove(index);
        self.commit(next)
    }

    fn commit(&mut self, next: Vec<Preset>) -> Result<(), String> {
        // Re-saving an identical snapshot should not burn a revision or
        // invalidate another reader. Still refuse any changed on-disk file.
        if next == self.presets {
            return if read_bytes(&self.path)? == self.loaded_bytes {
                Ok(())
            } else {
                Err("Saved monitor settings have changed. Refresh before editing. Nothing was overwritten.".into())
            };
        }
        let next_revision = self
            .revision
            .checked_add(1)
            .ok_or("The settings preset revision is exhausted.")?;
        let bytes = encode(next_revision, &next)?;
        persist(&self.path, self.loaded_bytes.as_deref(), &bytes)?;
        self.loaded_bytes = Some(bytes);
        self.revision = next_revision;
        self.presets = next;
        Ok(())
    }
}

fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

fn append_string(out: &mut Vec<u8>, text: &str) {
    out.extend((text.len() as u16).to_le_bytes());
    out.extend(text.as_bytes());
}

fn encode(revision: u64, presets: &[Preset]) -> Result<Vec<u8>, String> {
    if presets.len() > MAX_PRESETS {
        return Err("At most 100 named monitor presets can be saved.".into());
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    out.extend(MAGIC);
    out.extend(revision.to_le_bytes());
    out.extend((presets.len() as u16).to_le_bytes());
    for preset in presets {
        validate_preset(preset)?;
        if !seen.insert(preset.name.to_lowercase()) {
            return Err("Duplicate settings preset names.".into());
        }
        append_string(&mut out, &preset.name);
        out.extend((preset.monitors.len() as u16).to_le_bytes());
        for monitor in &preset.monitors {
            append_string(&mut out, &monitor.id);
            out.extend(settings().iter().map(|&s| monitor.value(s).unwrap_or(255)));
            if out.len() as u64 > MAX_FILE_BYTES {
                return Err("The settings preset collection is too large.".into());
            }
        }
    }
    Ok(out)
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8], String> {
        if self.0.len() < count {
            return Err("The settings preset file is truncated.".into());
        }
        let (data, tail) = self.0.split_at(count);
        self.0 = tail;
        Ok(data)
    }
    fn u16(&mut self) -> Result<u16, String> {
        Ok(u16::from_le_bytes(
            self.take(2)?.try_into().expect("reader size checked"),
        ))
    }
    fn string(&mut self, max: usize) -> Result<String, String> {
        let len = self.u16()? as usize;
        if len > max {
            return Err("Oversized settings preset field.".into());
        }
        String::from_utf8(self.take(len)?.to_vec())
            .map_err(|_| "Invalid UTF-8 in settings preset file.".into())
    }
    fn percent(&mut self) -> Result<Option<u8>, String> {
        match self.take(1)?[0] {
            x @ 0..=100 => Ok(Some(x)),
            255 => Ok(None),
            _ => Err("Invalid percentage in settings preset file.".into()),
        }
    }
}

fn decode(bytes: &[u8]) -> Result<(u64, Vec<Preset>), String> {
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err("The settings preset file is too large.".into());
    }
    let mut input = Reader(bytes);
    if input.take(MAGIC.len())? != MAGIC {
        return Err("Unknown settings preset file version.".into());
    }
    let revision = u64::from_le_bytes(input.take(8)?.try_into().expect("reader size checked"));
    let count = input.u16()? as usize;
    if count > MAX_PRESETS {
        return Err("Too many saved settings presets.".into());
    }
    let mut presets = Vec::with_capacity(count);
    let mut names = HashSet::new();
    for _ in 0..count {
        let name = input.string(MAX_NAME_BYTES)?;
        let monitor_count = input.u16()? as usize;
        if monitor_count > MAX_MONITORS {
            return Err("Too many saved displays in a preset.".into());
        }
        let mut monitors = Vec::with_capacity(monitor_count);
        for _ in 0..monitor_count {
            monitors.push(PresetMonitor {
                id: input.string(MAX_ID_BYTES)?,
                brightness: input.percent()?,
                contrast: input.percent()?,
                volume: input.percent()?,
            });
        }
        let preset = Preset { name, monitors };
        validate_preset(&preset)?;
        if !names.insert(preset.name.to_lowercase()) {
            return Err("Duplicate saved settings preset names.".into());
        }
        presets.push(preset);
    }
    if !input.0.is_empty() || revision == 0 {
        return Err("Invalid settings preset file content.".into());
    }
    Ok((revision, presets))
}

fn io_error(error: io::Error) -> String {
    format!("Could not access saved monitor settings: {error}")
}

fn read_bytes(path: &Path) -> Result<Option<Vec<u8>>, String> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io_error(e)),
    };
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(io_error)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err("The settings preset file is too large.".into());
    }
    Ok(Some(bytes))
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn persist(path: &Path, expected: Option<&[u8]>, bytes: &[u8]) -> Result<(), String> {
    let directory = path
        .parent()
        .ok_or("Settings preset directory is missing.")?;
    fs::create_dir_all(directory).map_err(io_error)?;
    // Advisory OS file lock lasts until handle drop, even after process crash.
    // Use try_lock to avoid waiting behind another session's save. Requires
    // Rust 1.89+ (the project's CI installs latest stable).
    let lock_path = path.with_extension("v1.lock");
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_path)
        .map_err(io_error)?;
    lock.try_lock().map_err(|e| {
        format!("Another dashboard session may be saving presets ({e}). Try again.")
    })?;
    // A revision counter alone misses independently created/restored valid
    // files at the same revision. Compare the precise loaded bytes instead.
    if read_bytes(path)?.as_deref() != expected {
        return Err(
            "Saved monitor settings have changed. Refresh before editing. Nothing was overwritten."
                .into(),
        );
    }
    let temp = path.with_extension(format!(
        "v1.tmp.{}.{}.{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temp)
        .map_err(io_error)?;
    let synced = file.write_all(bytes).and_then(|_| file.sync_all());
    drop(file);
    let result = synced
        .and_then(|()| fs::rename(&temp, path))
        .map_err(io_error);
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    drop(lock);
    result
}
