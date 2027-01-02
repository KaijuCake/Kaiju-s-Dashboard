#[path = "../src/peripherals.rs"]
mod peripherals;
#[path = "../src/taskbar_selection.rs"]
mod taskbar_selection;
use peripherals::*;
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};
use taskbar_selection::*;
fn d(
    id: &str,
    name: &str,
    cat: DeviceCategory,
    connected: bool,
    p: Option<u8>,
) -> PeripheralDevice {
    PeripheralDevice {
        id: id.into(),
        container_id: None,
        name: name.into(),
        category: cat,
        transport: Transport::Bluetooth,
        connection: if connected {
            ConnectionStatus::Connected
        } else {
            ConnectionStatus::Disconnected
        },
        battery: p,
        voltage_mv: None,
        source: BatterySource::WindowsDeviceProperty,
        charging: None,
    }
}
#[test]
fn auto_prioritizes_known_current_then_connected_unknown() {
    let a = d("a", "Mouse", DeviceCategory::Mouse, true, Some(44));
    let b = d("b", "Keyboard", DeviceCategory::Keyboard, true, Some(0));
    let c = d("c", "Old", DeviceCategory::Headset, false, Some(1));
    let s = PeripheralSnapshot::ready(vec![a.clone(), b.clone(), c]);
    let sel = Selection::default();
    assert!(sel.is_auto());
    assert_eq!(
        sel.entries(&s, true),
        vec![WidgetEntry {
            name: "Keyboard".into(),
            category: DeviceCategory::Keyboard,
            percent: Some(0),
            estimated: false,
        }]
    );
    assert!(sel.includes(&s, &b));
    assert!(!sel.includes(&s, &a));
    assert_eq!(sel.entries(&s, false)[0].percent, None);
    let unknown =
        PeripheralSnapshot::ready(vec![d("a", "Mouse", DeviceCategory::Mouse, true, None)]);
    assert_eq!(sel.entries(&unknown, true)[0].name, "Mouse");
    assert_eq!(sel.entries(&unknown, true)[0].percent, None);
    let empty = PeripheralSnapshot::ready(vec![]);
    assert_eq!(sel.entries(&empty, true)[0].category, DeviceCategory::Other);
    let stale = PeripheralSnapshot::failed(Some(&s), "failed");
    assert_eq!(sel.entries(&stale, true)[0].percent, None);
    assert!(!sel.includes(&stale, &b));
}
#[test]
fn expired_ready_provider_never_implicitly_seeds_stale_auto_pick() {
    use std::time::{Duration, Instant};
    let a = d("a", "Mouse", DeviceCategory::Mouse, true, Some(10));
    let b = d("b", "Keyboard", DeviceCategory::Keyboard, true, Some(90));
    let expired = PeripheralSnapshot::ready(vec![a.clone(), b.clone()])
        .with_source_deadline(Instant::now() - Duration::from_secs(1));
    assert_eq!(expired.state, ScanState::Ready);
    assert!(!Selection::Auto.includes(&expired, &a));
    assert_eq!(Selection::Auto.entries(&expired, true)[0].percent, None);
    // The user's explicit choice is honored. No additional disconnected or
    // expired Auto row may silently become a durable custom selection.
    let chosen = Selection::Auto.toggled(&expired, &b).unwrap();
    assert!(chosen.includes(&expired, &b));
    assert!(!chosen.includes(&expired, &a));
    assert_eq!(chosen.entries(&expired, true).len(), 1);
    assert_eq!(chosen.entries(&expired, true)[0].percent, None);
    let fresh = PeripheralSnapshot::ready(vec![a, b]);
    assert_eq!(chosen.entries(&fresh, true)[0].percent, Some(90));
}

#[test]
fn toggling_auto_seeds_exact_current_row_and_preserves_custom_order() {
    let a = d("a", "Same", DeviceCategory::Mouse, true, Some(70));
    let b = d("b", "Same", DeviceCategory::Keyboard, true, Some(30));
    let c = d("c", "Same", DeviceCategory::Headset, true, Some(90));
    let s = PeripheralSnapshot::ready(vec![a.clone(), b.clone(), c.clone()]);
    let sel = Selection::Auto.toggled(&s, &a).unwrap();
    assert!(!sel.is_auto());
    assert_eq!(
        sel.entries(&s, true)
            .iter()
            .map(|x| x.category)
            .collect::<Vec<_>>(),
        [DeviceCategory::Keyboard, DeviceCategory::Mouse]
    );
    assert!(sel.includes(&s, &a) && sel.includes(&s, &b) && !sel.includes(&s, &c));
    let sel = sel.toggled(&s, &b).unwrap().toggled(&s, &c).unwrap();
    assert_eq!(
        sel.entries(&s, true)
            .iter()
            .map(|x| x.category)
            .collect::<Vec<_>>(),
        [DeviceCategory::Mouse, DeviceCategory::Headset]
    );
    let off = Selection::Auto.toggled(&s, &b).unwrap();
    assert_eq!(off, Selection::Custom(vec![]));
    assert!(off.entries(&s, true).is_empty());
}
#[test]
fn custom_absent_stale_disconnected_and_same_name_do_not_claim_current() {
    let a = d("a", "Mouse", DeviceCategory::Mouse, true, Some(80));
    let s = PeripheralSnapshot::ready(vec![a.clone()]);
    let sel = Selection::Custom(vec![]).toggled(&s, &a).unwrap();
    let other =
        PeripheralSnapshot::ready(vec![d("b", "Mouse", DeviceCategory::Mouse, true, Some(2))]);
    assert_eq!(sel.entries(&other, true)[0].percent, None);
    assert!(!sel.includes(&other, &other.devices[0]));
    let offline = PeripheralSnapshot::ready(vec![d(
        "a",
        "Renamed",
        DeviceCategory::Mouse,
        false,
        Some(90),
    )]);
    assert_eq!(sel.entries(&offline, true)[0].name, "Renamed");
    assert_eq!(sel.entries(&offline, true)[0].percent, None);
    let stale = PeripheralSnapshot::failed(Some(&s), "failed");
    assert_eq!(sel.entries(&stale, true)[0].percent, None);
    assert_eq!(sel.entries(&s, false)[0].percent, None);
    assert_eq!(sel.entries(&s, true)[0].percent, Some(80));
}
#[test]
fn exact_provider_identity_preserves_selection_without_aliasing() {
    let mut native = d("win", "Mouse", DeviceCategory::Mouse, true, Some(45));
    native.container_id = Some("same-container".into());
    let s = PeripheralSnapshot::ready(vec![native.clone()]);
    let sel = Selection::Custom(vec![]).toggled(&s, &native).unwrap();
    let mut direct = native.clone();
    direct.id = "changed".into();
    direct.source = BatterySource::LogitechHidpp;
    direct.battery = Some(44);
    let direct_s = PeripheralSnapshot::ready(vec![direct]);
    assert_eq!(sel.entries(&direct_s, true)[0].percent, Some(44));
    let mut companion = native;
    companion.source = BatterySource::BatteryHubSnapshot;
    companion.battery = Some(20);
    let companion_s = PeripheralSnapshot::ready(vec![companion.clone()]);
    assert_eq!(sel.entries(&companion_s, true)[0].percent, None);
    let sel2 = Selection::Custom(vec![])
        .toggled(&companion_s, &companion)
        .unwrap();
    companion.source = BatterySource::BatteryHubLastKnown;
    let stale = PeripheralSnapshot::ready(vec![companion]);
    assert_eq!(sel2.entries(&stale, true)[0].percent, None);
    assert!(sel2.includes(&stale, &stale.devices[0]));
}
#[test]
fn selected_count_and_hardware_text_are_bounded() {
    let s = PeripheralSnapshot::ready(vec![]);
    let mut sel = Selection::Custom(vec![]);
    for i in 0..MAX_SELECTED_DEVICES {
        let item = d(
            &format!("id{i}"),
            &format!(" Mouse\n\t{}", "🦎".repeat(150)),
            DeviceCategory::Mouse,
            true,
            Some(44),
        );
        sel = sel.toggled(&s, &item).unwrap();
    }
    assert!(
        sel.toggled(&s, &d("more", "Mouse", DeviceCategory::Mouse, true, None))
            .is_err()
    );
    let entries = sel.entries(&s, true);
    assert_eq!(entries.len(), MAX_SELECTED_DEVICES);
    assert!(entries.iter().all(|e| e.name.encode_utf16().count() <= 128
        && !e.name.chars().any(char::is_control)
        && e.percent.is_none()));
    assert!(
        sel.toggled(
            &s,
            &d("bad\0id", "Mouse", DeviceCategory::Mouse, true, None)
        )
        .is_err()
    );
}
static NEXT: AtomicU64 = AtomicU64::new(0);
struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let mut p = std::env::temp_dir();
        loop {
            p.push(format!(
                "kaiju-taskbar-selection-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&p) {
                Ok(()) => return Self(p),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    p.pop();
                }
                Err(e) => panic!("{e}"),
            }
        }
    }
    fn file(&self) -> PathBuf {
        self.0.join("peripheral-taskbar-devices.v1")
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
#[test]
fn store_roundtrip_auto_custom_empty_and_global_preference_unchanged() {
    let tmp = Temp::new();
    let path = tmp.file();
    let global = tmp.0.join("peripheral-tray.v1");
    fs::write(&global, b"original").unwrap();
    let mut store = SelectionStore::load(path.clone()).unwrap();
    assert!(store.current().is_auto());
    assert!(!path.exists());
    let a = d("a", "Mouse", DeviceCategory::Mouse, true, Some(11));
    let s = PeripheralSnapshot::ready(vec![a.clone()]);
    let sel = Selection::Custom(vec![]).toggled(&s, &a).unwrap();
    store.set(sel.clone()).unwrap();
    assert_eq!(SelectionStore::load(path.clone()).unwrap().current(), &sel);
    store.set(Selection::Custom(vec![])).unwrap();
    assert_eq!(
        SelectionStore::load(path.clone()).unwrap().current(),
        &Selection::Custom(vec![])
    );
    store.set(Selection::Auto).unwrap();
    assert_eq!(
        SelectionStore::load(path).unwrap().current(),
        &Selection::Auto
    );
    assert_eq!(fs::read(global).unwrap(), b"original");
}
#[test]
fn store_preserves_corrupt_future_stale_and_locked_selection() {
    use std::fs::OpenOptions;
    let tmp = Temp::new();
    let path = tmp.file();
    for invalid in [b"not JSON".as_slice(),br#"{"version":2,"mode":"auto"}"#,br#"{"version":1,"mode":"custom","devices":[{"key":"same","name":"a","category":"mouse"},{"key":"same","name":"b","category":"keyboard"}]}"#,br#"{"version":1,"mode":"auto","new":true}"#] {fs::write(&path,invalid).unwrap();assert!(SelectionStore::load(path.clone()).is_err());assert_eq!(fs::read(&path).unwrap(),invalid);}
    fs::remove_file(&path).unwrap();
    let mut a = SelectionStore::load(path.clone()).unwrap();
    let mut b = SelectionStore::load(path.clone()).unwrap();
    a.set(Selection::Custom(vec![])).unwrap();
    let saved = fs::read(&path).unwrap();
    let snapshot = PeripheralSnapshot::ready(vec![]);
    let selected = Selection::Custom(vec![])
        .toggled(
            &snapshot,
            &d("a", "Mouse", DeviceCategory::Mouse, true, None),
        )
        .unwrap();
    assert!(b.set(selected.clone()).is_err());
    assert_eq!(fs::read(&path).unwrap(), saved);
    assert!(b.current().is_auto());
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path.with_extension("v1.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    assert!(a.set(selected.clone()).is_err());
    assert_eq!(fs::read(&path).unwrap(), saved);
    drop(lock);
    a.set(selected).unwrap();
    assert_ne!(fs::read(&path).unwrap(), saved);
}

#[test]
fn voltage_estimates_stay_marked_in_fresh_widget_only() {
    let mut mouse = d(
        "g903",
        "G903 LIGHTSPEED",
        DeviceCategory::Mouse,
        true,
        Some(50),
    );
    mouse.source = BatterySource::LogitechVoltageEstimate;
    let s = PeripheralSnapshot::ready(vec![mouse]);
    let entries = Selection::Auto.entries(&s, true);
    assert_eq!(entries[0].percent, Some(50));
    assert!(entries[0].estimated);
    assert!(s.summary().contains("~50%"));
    let stale = Selection::Auto.entries(&s, false);
    assert_eq!(stale[0].percent, None);
    assert!(!stale[0].estimated);
}

#[test]
fn selection_json_rejects_duplicate_fields_without_replacing_v1_file() {
    let tmp = Temp::new();
    let path = tmp.file();
    let mut existing = SelectionStore::load(path.clone()).unwrap();
    for invalid in [
        br#"{"version":2,"version":1,"mode":"auto"}"#.as_slice(),
        br#"{"version":1,"mode":"auto","mode":"auto"}"#,
        br#"{"version":2,"\u0076ersion":1,"mode":"auto"}"#,
        br#"{"version":1,"mode":"custom","devices":[{"key":"one","key":"two","name":"Mouse","category":"mouse"}]}"#,
        br#"{"version":1,"mode":"custom","devices":[{"key":"one","name":"Mouse","name":"Duplicate","category":"mouse"}]}"#,
        br#"{"version":1,"mode":"custom","devices":[{"key":"one","name":"Mouse","category":"unknown","category":"mouse"}]}"#,
        br#"{"version":1,"mode":"custom","devices":[],"devices":[]}"#,
        br#"{"version":1,"mode":"custom","devices":[["opaque","Mouse","mouse"]]}"#,
        br#"["auto",1]"#,
        br#"{"version":1.0,"mode":"auto"}"#,
    ] {
        fs::write(&path, invalid).unwrap();
        assert!(SelectionStore::load(path.clone()).is_err(), "accepted ambiguous JSON: {}", String::from_utf8_lossy(invalid));
        assert!(existing.set(Selection::Auto).is_err(), "stale no-op reported success");
        assert!(existing.set(Selection::Custom(vec![])).is_err());
        assert_eq!(fs::read(&path).unwrap(), invalid);
    }
    // A valid old v1 object remains readable regardless of layout/order.
    let legacy = br#"{ "mode": "custom", "devices": [ { "category": "mouse", "name": "Mouse", "key": "opaque" } ], "version": 1 }"#;
    fs::write(&path, legacy).unwrap();
    let mut loaded = SelectionStore::load(path.clone()).unwrap();
    let selected = Selection::Custom(vec![SelectedDevice {
        key: "opaque".into(),
        name: "Mouse".into(),
        category: DeviceCategory::Mouse,
    }]);
    assert_eq!(loaded.current(), &selected);
    loaded.set(selected).unwrap();
    assert_eq!(fs::read(&path).unwrap(), legacy);
}

#[test]
fn unchanged_auto_setting_is_nonwriting_and_checks_disk() {
    let tmp = Temp::new();
    let path = tmp.file();
    let mut a = SelectionStore::load(path.clone()).unwrap();
    let mut b = SelectionStore::load(path.clone()).unwrap();
    a.set(Selection::Auto).unwrap();
    assert!(!path.exists());
    b.set(Selection::Custom(vec![])).unwrap();
    assert!(a.set(Selection::Auto).is_err());
    assert_eq!(a.current(), &Selection::Auto);
    assert_eq!(
        SelectionStore::load(path).unwrap().current(),
        &Selection::Custom(vec![])
    );
}

#[test]
fn explicit_ghub_model_query_replaces_only_linked_native_pick_and_never_auto_migrates() {
    let mut native = d(
        "logitech-lightspeed:deadbeef-abcd-0000-0000-123456789abc:1:4087:000123ab",
        "G903",
        DeviceCategory::Mouse,
        true,
        Some(45),
    );
    native.source = BatterySource::LogitechVoltageEstimate;
    native.voltage_mv = Some(3790);
    native.transport = Transport::Wireless;
    let mut ghub = d(
        &format!("g903-model:{}", native.id),
        "G903 G HUB",
        DeviceCategory::Mouse,
        true,
        Some(61),
    );
    ghub.source = BatterySource::LogitechGHubQuery;
    let keyboard = d(
        "keyboard",
        "Keyboard",
        DeviceCategory::Keyboard,
        true,
        Some(90),
    );
    let snapshot = PeripheralSnapshot::ready(vec![native.clone(), ghub.clone(), keyboard.clone()]);
    let auto = Selection::Auto;
    assert_eq!(auto.entries(&snapshot, true)[0].percent, Some(45));
    let chosen = auto.toggled(&snapshot, &ghub).unwrap();
    assert_eq!(chosen.entries(&snapshot, true)[0].percent, Some(61));
    assert_eq!(chosen.entries(&snapshot, true).len(), 1);
    let chosen = chosen.toggled(&snapshot, &keyboard).unwrap();
    assert_eq!(chosen.entries(&snapshot, true).len(), 2);
    let gone = PeripheralSnapshot::ready(vec![native.clone(), keyboard]);
    assert_eq!(chosen.entries(&gone, true)[0].percent, None);
    let native_again = chosen.toggled(&snapshot, &native).unwrap();
    assert_eq!(native_again.entries(&snapshot, true).len(), 2);
    assert!(native_again.includes(&snapshot, &native));
    assert!(!native_again.includes(&snapshot, &ghub));
}
