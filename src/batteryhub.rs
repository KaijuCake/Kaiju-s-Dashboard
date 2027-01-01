//! Optional read-only interoperability with independently installed BatteryHub.
//! Public snapshot contract: https://github.com/krisgfx9/Wireless-Device-Battery-Monitor/blob/main/docs/yasb.md
//! No program invocation, library linking, HID access, installation or network queries.
use crate::peripherals::{
    BatterySource, ConnectionStatus, DeviceCategory, PeripheralDevice, Transport,
};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::Read,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const MAX_BYTES: usize = 1024 * 1024;
const MAX_DEVICES: usize = 256;
const MAX_AGE: Duration = Duration::from_secs(180);

// Parse UTC ISO-8601 timestamps without a local-time assumption. Accept the
// documented Z form (with optional fractional seconds) and equivalent +00:00.
fn utc_timestamp(s: &str) -> Option<SystemTime> {
    let base = s.strip_suffix('Z').or_else(|| s.strip_suffix("+00:00"))?;
    let (whole, fraction) = base
        .split_once('.')
        .map_or((base, None), |(a, b)| (a, Some(b)));
    let b = whole.as_bytes();
    if b.len() != 19
        || [4, 7].iter().any(|&i| b[i] != b'-')
        || b[10] != b'T'
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let number = |start: usize, end: usize| -> Option<u64> {
        let bytes = b.get(start..end)?;
        if !bytes.iter().all(u8::is_ascii_digit) {
            return None;
        }
        std::str::from_utf8(bytes).ok()?.parse().ok()
    };
    let year = number(0, 4)?;
    let month = number(5, 7)?;
    let day = number(8, 10)?;
    let hour = number(11, 13)?;
    let minute = number(14, 16)?;
    let second = number(17, 19)?;
    if year < 1970 || !(1..=12).contains(&month) || hour >= 24 || minute >= 60 || second >= 60 {
        return None;
    }
    let leap = |y: u64| y.is_multiple_of(4) && (!y.is_multiple_of(100) || y.is_multiple_of(400));
    let months = [
        31u64,
        if leap(year) { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    if day == 0 || day > months[(month - 1) as usize] {
        return None;
    }
    let leaps_through = |y: u64| y / 4 - y / 100 + y / 400;
    let days = (year - 1970) * 365 + leaps_through(year - 1) - leaps_through(1969)
        + months[..month as usize - 1].iter().sum::<u64>()
        + day
        - 1;
    let nanos = match fraction {
        None => 0,
        Some(f) if !f.is_empty() && f.len() <= 9 && f.bytes().all(|c| c.is_ascii_digit()) => {
            f.parse::<u32>().ok()? * 10u32.pow(9 - f.len() as u32)
        }
        _ => return None,
    };
    UNIX_EPOCH.checked_add(Duration::new(
        days * 86_400 + hour * 3600 + minute * 60 + second,
        nanos,
    ))
}

fn fresh(now: SystemTime, time: SystemTime) -> bool {
    now.duration_since(time).is_ok_and(|age| age < MAX_AGE)
}

fn bounded_text(v: &Value, max: usize) -> Option<&str> {
    let text = v.as_str()?;
    if text.is_empty()
        || text.len() > max
        || text.trim() != text
        || text.chars().any(|c| c.is_control())
    {
        return None;
    }
    Some(text)
}

fn transport(v: &str) -> Transport {
    match v.to_ascii_lowercase().as_str() {
        "bluetooth" | "bluetooth le" | "ble" | "bluetooth classic" => Transport::Bluetooth,
        "usb" | "usb wired" | "wired usb" => Transport::Usb,
        "2.4 ghz receiver" | "2.4ghz receiver" | "wireless receiver" => Transport::Wireless,
        _ => Transport::Unknown,
    }
}

/// Parse a bounded v1 snapshot, validating both independent freshness signals.
/// Empty, malformed, unsupported, or stale input is not a usable provider.
fn parse_snapshot_with_deadline(
    bytes: &[u8],
    modified: SystemTime,
    now: SystemTime,
) -> Option<(Vec<PeripheralDevice>, SystemTime)> {
    if bytes.is_empty() || bytes.len() > MAX_BYTES || !fresh(now, modified) {
        return None;
    }
    let doc: Value = serde_json::from_slice(bytes).ok()?;
    if doc["version"].as_u64()? != 1 || doc["source"].as_str()? != "snapshot" {
        return None;
    }
    let updated = utc_timestamp(doc["updated"].as_str()?)?;
    if !fresh(now, updated) {
        return None;
    }
    let age = now.duration_since(updated).ok()?;
    // The local read does not reset the upstream clock. Retain the oldest
    // current evidence deadline; expiry also invalidates companion inventory.
    let mut deadline = modified
        .checked_add(MAX_AGE)?
        .min(updated.checked_add(MAX_AGE)?);
    let entries = doc["devices"].as_array()?;
    if entries.len() > MAX_DEVICES {
        return None;
    }
    let mut keys = BTreeSet::new();
    let mut devices = Vec::new();
    for entry in entries {
        let category = match entry["kind"].as_str().unwrap_or("") {
            "mouse" => DeviceCategory::Mouse,
            "keyboard" => DeviceCategory::Keyboard,
            "headset" => DeviceCategory::Headset,
            "gamepad" => DeviceCategory::Controller,
            "other" => DeviceCategory::Other,
            "phone" => continue,
            _ => continue, // only recognize documented device categories
        };
        let Some(key) = bounded_text(&entry["key"], 512) else {
            continue;
        };
        // BatteryHub keys are opaque, case-sensitive provider identities.
        // Reject duplicate keys instead of silently selecting a reading.
        if !keys.insert(key) {
            return None;
        }
        // A malformed row is not grounds to discard independent valid siblings.
        // Optional transport or charging metadata never authorizes a value.
        let Some(device) = (|| -> Option<PeripheralDevice> {
            let name = bounded_text(&entry["name"], 512)?;
            let via = bounded_text(&entry["via"], 128).unwrap_or("");
            let percent = entry["percent"].as_i64()?;
            let live = entry["live"].as_bool()?;
            let asleep = entry["asleep"].as_bool()?;
            let connected = entry["connected"].as_bool()?;
            let charging = entry["charging"].as_bool();
            let state = entry["state"].as_str()?;
            if !matches!(state, "current" | "last_known" | "unknown" | "disconnected") {
                return None;
            }
            // Age is relative to generation time, not to the dashboard read.
            let reading_age = entry
                .get("reading_age_seconds")
                .and_then(Value::as_u64)
                .map(Duration::from_secs);
            let recent = reading_age
                .and_then(|reading| age.checked_add(reading))
                .is_some_and(|age| age < MAX_AGE);
            // If provided, the receipt timestamp must corroborate the age and
            // must not postdate generation. Allow one second for integer rounding.
            let receipt_valid = match entry.get("last_reading_at") {
                None | Some(Value::Null) => true,
                Some(value) => value
                    .as_str()
                    .and_then(utc_timestamp)
                    .is_some_and(|receipt| {
                        let Ok(receipt_age) = updated.duration_since(receipt) else {
                            return false;
                        };
                        fresh(now, receipt)
                            && reading_age.is_some_and(|reported| {
                                receipt_age.abs_diff(reported) <= Duration::from_secs(1)
                            })
                    }),
            };
            let current =
                state == "current" && live && connected && !asleep && recent && receipt_valid;
            if current {
                let reported_receipt = updated.checked_sub(reading_age?)?;
                let reported_deadline = reported_receipt.checked_add(MAX_AGE)?;
                // The timestamp, if supplied, might imply up to one fewer
                // second remaining due to age rounding. Use the earlier.
                let receipt_deadline = entry
                    .get("last_reading_at")
                    .and_then(Value::as_str)
                    .and_then(utc_timestamp)
                    .and_then(|receipt| receipt.checked_add(MAX_AGE));
                deadline = deadline.min(reported_deadline);
                if let Some(receipt_deadline) = receipt_deadline {
                    deadline = deadline.min(receipt_deadline);
                }
            }
            let battery = if current && (0..=100).contains(&percent) {
                Some(percent as u8)
            } else {
                None
            };
            let connection = if !connected || state == "disconnected" {
                ConnectionStatus::Disconnected
            } else if asleep || state == "last_known" || (state == "current" && !current) {
                ConnectionStatus::Unknown
            } else {
                ConnectionStatus::Connected
            };
            let source = if state == "last_known" || (state == "current" && !current) {
                BatterySource::BatteryHubLastKnown
            } else {
                BatterySource::BatteryHubSnapshot
            };
            Some(PeripheralDevice {
                id: format!("batteryhub:{key}"),
                container_id: None,
                name: name.to_owned(),
                category,
                transport: transport(via),
                connection,
                battery,
                voltage_mv: None,
                source,
                charging: if current { charging } else { None },
            })
        })() else {
            continue;
        };
        devices.push(device);
    }
    (!devices.is_empty()).then_some((devices, deadline))
}

#[cfg(test)]
fn parse_snapshot(
    bytes: &[u8],
    modified: SystemTime,
    now: SystemTime,
) -> Option<Vec<PeripheralDevice>> {
    parse_snapshot_with_deadline(bytes, modified, now).map(|(rows, _)| rows)
}

/// Read only a regular local file; cap bytes before parsing and recheck freshness
/// after reading. No executable fallback or alternate search paths.
fn read_path_with_deadline(
    path: &Path,
    now: SystemTime,
) -> Option<(Vec<PeripheralDevice>, SystemTime)> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if !metadata.file_type().is_file()
        || metadata.len() > MAX_BYTES as u64
        || !fresh(now, metadata.modified().ok()?)
    {
        return None;
    }
    let file = File::open(path).ok()?;
    let before = file.metadata().ok()?;
    if !before.is_file() || before.len() > MAX_BYTES as u64 {
        return None;
    }
    let modified = before.modified().ok()?;
    let mut bytes = Vec::with_capacity(before.len() as usize);
    (&file)
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    let after = file.metadata().ok()?;
    if before.len() != after.len()
        || modified != after.modified().ok()?
        || after.len() != bytes.len() as u64
    {
        return None;
    }
    parse_snapshot_with_deadline(&bytes, modified, now)
}

#[cfg(test)]
fn read_path(path: &Path, now: SystemTime) -> Option<Vec<PeripheralDevice>> {
    read_path_with_deadline(path, now).map(|(rows, _)| rows)
}

#[cfg(windows)]
pub fn read_default() -> Option<crate::peripherals::PeripheralSnapshot> {
    use crate::peripherals::PeripheralSnapshot;
    use std::{
        path::{Component, PathBuf, Prefix},
        time::Instant,
    };
    let path = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
    // No remote UNC path or relative path; only an ordinary absolute local drive.
    if !path.is_absolute()
        || !matches!(path.components().next(), Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_)))
    {
        return None;
    }
    // Convert the upstream absolute timestamp into a monotonic deadline at
    // the start of this read; device/queue latency and clock changes cannot
    // manufacture a new validity window before UI receives the snapshot.
    let started = Instant::now();
    let now = SystemTime::now();
    let (rows, expires) =
        read_path_with_deadline(&path.join("WirelessBattery").join("status.json"), now)?;
    let deadline = started.checked_add(expires.duration_since(now).ok()?)?;
    Some(PeripheralSnapshot::ready(rows).with_source_deadline(deadline))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn now() -> SystemTime {
        utc_timestamp("2026-12-31T12:00:00Z").unwrap()
    }
    fn row() -> Value {
        json!({"key":"receiver:mouse-1","name":"Mouse","kind":"mouse","via":"2.4 GHz receiver","percent":0,"live":true,"charging":false,"asleep":false,"connected":true,"state":"current","last_reading_at":"2026-12-31T11:59:00Z","reading_age_seconds":0})
    }
    fn document(entries: Vec<Value>) -> Value {
        json!({"version":1,"updated":"2026-12-31T11:59:00Z","source":"snapshot","devices":entries})
    }
    fn parse(v: Value) -> Option<Vec<PeripheralDevice>> {
        parse_snapshot(
            &serde_json::to_vec(&v).unwrap(),
            now() - Duration::from_secs(60),
            now(),
        )
    }
    #[test]
    fn valid_zero_and_namespaced_identity() {
        let devices = parse(document(vec![row()])).unwrap();
        let device = &devices[0];
        assert_eq!(device.id, "batteryhub:receiver:mouse-1");
        assert_eq!(device.battery, Some(0));
        assert_eq!(device.transport, Transport::Wireless);
        assert_eq!(device.source, BatterySource::BatteryHubSnapshot);
        assert_eq!(device.charging, Some(false));
        assert!(device.container_id.is_none());
    }
    #[test]
    fn accepted_export_retains_remaining_lifetime_not_another_poll_window() {
        let mut aged = row();
        // File generated 1 min ago; measurement was a further 119s old.
        aged["reading_age_seconds"] = json!(119);
        aged["last_reading_at"] = json!("2026-12-31T11:57:01Z");
        let data = serde_json::to_vec(&document(vec![row(), {
            aged["key"] = json!("receiver:mouse-2");
            aged
        }]))
        .unwrap();
        let (rows, expiry) =
            parse_snapshot_with_deadline(&data, now() - Duration::from_secs(60), now()).unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|device| device.battery == Some(0)));
        assert_eq!(
            expiry.duration_since(now()).unwrap(),
            Duration::from_secs(1)
        );

        // Re-checking the same untouched export half a second later cannot
        // extend the source to a new 180-second window.
        let (_, repeated) = parse_snapshot_with_deadline(
            &data,
            now() - Duration::from_secs(60),
            now() + Duration::from_millis(500),
        )
        .unwrap();
        assert_eq!(repeated, expiry);
    }

    #[test]
    fn stale_future_or_invalid_document_falls_back() {
        let v = document(vec![row()]);
        let bytes = serde_json::to_vec(&v).unwrap();
        assert!(parse_snapshot(&bytes, now() - MAX_AGE, now()).is_none());
        assert!(parse_snapshot(&bytes, now() + Duration::from_secs(1), now()).is_none());
        for updated in [
            "2026-12-31T11:57:00Z",
            "2026-12-31T12:01:00Z",
            "2026-02-29T00:00:00Z",
            "2026-12-31T11:59:00",
        ] {
            let mut v = v.clone();
            v["updated"] = json!(updated);
            assert!(parse(v).is_none());
        }
        let mut v = v.clone();
        v["version"] = json!(2);
        assert!(parse(v).is_none());
        assert!(parse_snapshot(b"{partial", now(), now()).is_none());
        assert!(parse_snapshot(&vec![b' '; MAX_BYTES + 1], now(), now()).is_none());
        assert!(parse(document(vec![row(); MAX_DEVICES + 1])).is_none());
    }
    #[test]
    fn no_stale_or_unconfirmed_number() {
        for (field, value) in [
            ("live", json!(false)),
            ("connected", json!(false)),
            ("asleep", json!(true)),
            ("state", json!("last_known")),
            ("state", json!("unknown")),
            ("state", json!("disconnected")),
            ("reading_age_seconds", json!(120)),
            ("reading_age_seconds", Value::Null),
            ("last_reading_at", json!("2026-12-31T12:01:00Z")),
            ("percent", json!(101)),
            ("percent", json!(-1)),
        ] {
            let mut r = row();
            r[field] = value;
            let devices = parse(document(vec![r])).unwrap();
            assert_eq!(devices[0].battery, None, "{field}");
            if field != "percent" {
                assert_eq!(devices[0].charging, None, "{field}");
            }
        }
    }
    #[test]
    fn duplicate_keys_or_empty_reject_and_names_do_not_merge() {
        let mut other = row();
        other["key"] = json!("receiver:mouse-2");
        assert_eq!(parse(document(vec![row(), other])).unwrap().len(), 2);
        assert!(parse(document(vec![row(), row()])).is_none());
        assert!(parse(document(vec![])).is_none());
        let mut phone = row();
        phone["kind"] = json!("phone");
        assert!(parse(document(vec![phone])).is_none());
    }
    #[test]
    fn malformed_sibling_and_missing_optional_transport_do_not_hide_valid_rows() {
        let mut malformed = row();
        malformed["key"] = json!("bad");
        malformed["name"] = json!(123);
        let mut valid = row();
        valid["via"] = json!("");
        valid["charging"] = Value::Null;
        let devices = parse(document(vec![malformed, valid])).unwrap();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].battery, Some(0));
        assert_eq!(devices[0].transport, Transport::Unknown);
        assert_eq!(devices[0].charging, None);
        let mut upper = row();
        upper["key"] = json!("RECEIVER:mouse-1");
        assert_eq!(parse(document(vec![row(), upper])).unwrap().len(), 2);
    }
    #[test]
    fn actual_regular_file_read_is_bounded_and_fresh() {
        use std::io::Write;
        let path = std::env::temp_dir().join(format!(
            "kaiju-batteryhub-{}-{}.json",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .unwrap();
        let data = serde_json::to_vec(&document(vec![row()])).unwrap();
        file.write_all(&data).unwrap();
        file.set_times(fs::FileTimes::new().set_modified(now() - Duration::from_secs(60)))
            .unwrap();
        assert_eq!(read_path(&path, now()).unwrap()[0].battery, Some(0));
        file.set_times(fs::FileTimes::new().set_modified(now() - MAX_AGE))
            .unwrap();
        assert!(read_path(&path, now()).is_none());
        file.set_len(MAX_BYTES as u64 + 1).unwrap();
        file.set_times(fs::FileTimes::new().set_modified(now()))
            .unwrap();
        assert!(read_path(&path, now()).is_none());
        drop(file);
        fs::remove_file(&path).unwrap();
        assert!(read_path(&path, now()).is_none());
    }
    #[test]
    fn utc_calendar_and_offsets() {
        assert_eq!(utc_timestamp("1970-01-01T00:00:00Z"), Some(UNIX_EPOCH));
        assert_eq!(
            utc_timestamp("2000-02-29T12:30:00.5+00:00"),
            utc_timestamp("2000-02-29T12:30:00.500000000Z")
        );
        assert!(utc_timestamp("2100-02-29T12:30:00Z").is_none());
        assert!(utc_timestamp("2026-01-01T24:00:00Z").is_none());
        assert!(utc_timestamp("2026-01-01T00:00:00+01:00").is_none());
        assert!(utc_timestamp("2026-01-01T00:00:00.Z").is_none());
    }
}
