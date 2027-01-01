#[path = "../src/peripherals.rs"]
mod peripherals;
use peripherals::*;

fn device(
    id: &str,
    container: Option<&str>,
    name: &str,
    connected: bool,
    battery: Option<u8>,
) -> PeripheralDevice {
    PeripheralDevice {
        id: id.into(),
        container_id: container.map(str::to_owned),
        name: name.into(),
        category: DeviceCategory::Mouse,
        transport: Transport::Bluetooth,
        connection: if connected {
            ConnectionStatus::Connected
        } else {
            ConnectionStatus::Disconnected
        },
        charging: None,
        battery,
        voltage_mv: None,
        source: BatterySource::WindowsDeviceProperty,
    }
}

#[test]
fn valid_bounds_and_unknown_reporting() {
    let snapshot = PeripheralSnapshot::ready(vec![
        device("zero", None, "Zero", true, Some(0)),
        device("full", None, "Full", true, Some(100)),
        device("invalid", None, "Invalid", true, Some(101)),
        device("sentinel", None, "Sentinel", true, Some(255)),
        device("disconnected", None, "Disconnected", false, Some(1)),
        device("unknown", None, "Unknown", true, None),
    ]);
    assert_eq!(snapshot.lowest_connected().unwrap().battery, Some(0));
    for d in &snapshot.devices {
        match d.id.as_str() {
            "zero" => assert_eq!(d.battery, Some(0)),
            "full" => assert_eq!(d.battery, Some(100)),
            _ => assert_eq!(d.battery, None),
        }
    }
    assert!(snapshot.summary().contains("3 unknown"));
}

#[test]
fn same_container_merges_interfaces_not_matching_names() {
    let mut a = device(
        "A",
        Some("{DEADBEEF-ABCD-0000-0000-123456789ABC}"),
        "Same",
        true,
        None,
    );
    a.category = DeviceCategory::Keyboard;
    let b = device(
        "B",
        Some("deadbeef-abcd-0000-0000-123456789abc"),
        "Same",
        true,
        Some(31),
    );
    let c = device("C", Some("other"), "Same", true, Some(16));
    let d = device("A", None, "Same", true, Some(25));
    let e = device(
        "E",
        Some("deadbeef-abcd-0000-0000-123456789abc"),
        "Same",
        false,
        Some(1),
    );
    let input = vec![a, b, c, d, e];
    let snapshot = PeripheralSnapshot::ready(input.clone());
    assert_eq!(snapshot.devices.len(), 2);
    let merged = snapshot
        .devices
        .iter()
        .find(|d| d.container_id.as_deref() == Some("deadbeef-abcd-0000-0000-123456789abc"))
        .unwrap();
    assert_eq!(merged.battery, Some(25));
    assert_eq!(snapshot.lowest_connected().unwrap().battery, Some(16));
    assert_eq!(
        snapshot,
        PeripheralSnapshot::ready(input.into_iter().rev().collect())
    );
}

#[test]
fn invalid_and_missing_container_fall_back_to_instance_not_name() {
    let all_zero = "{00000000-0000-0000-0000-000000000000}";
    let snapshot = PeripheralSnapshot::ready(vec![
        device("A", Some(all_zero), "Same", true, Some(45)),
        device("B", Some(all_zero), "Same", true, Some(42)),
        device("a", None, "Same", true, Some(40)),
        device("", None, "Same", true, Some(1)),
        device("bad\0id", None, "Same", true, Some(1)),
    ]);
    assert_eq!(snapshot.devices.len(), 2);
    assert_eq!(snapshot.lowest_connected().unwrap().id, "a");
    assert_eq!(snapshot.lowest_connected().unwrap().battery, Some(40));
}

#[test]
fn stale_failures_do_not_look_current_and_recovery_replaces_cache() {
    let ready = PeripheralSnapshot::ready(vec![device("a", None, "Mouse", true, Some(3))]);
    let stale = PeripheralSnapshot::failed(Some(&ready), "Access denied");
    assert_eq!(stale.devices, ready.devices);
    assert!(matches!(stale.state, ScanState::Stale(_)));
    assert!(stale.lowest_connected().is_none());
    assert!(!stale.tooltip().contains("3%"));
    assert!(stale.summary().contains("outdated"));
    let again = PeripheralSnapshot::failed(Some(&stale), "Another failure");
    assert_eq!(again.devices, ready.devices);
    assert!(again.lowest_connected().is_none());
    let fresh = PeripheralSnapshot::ready(vec![device("b", None, "Keyboard", true, Some(90))]);
    assert_eq!(fresh.devices.len(), 1);
    assert_eq!(fresh.lowest_connected().unwrap().battery, Some(90));
}

#[test]
fn empty_unsupported_failure_unknown_and_unchecked_are_distinct() {
    let states = [
        PeripheralSnapshot::default(),
        PeripheralSnapshot::unsupported(),
        PeripheralSnapshot::failed(None, "Unavailable"),
        PeripheralSnapshot::ready(vec![]),
        PeripheralSnapshot::ready(vec![device("a", None, "A", false, Some(45))]),
        PeripheralSnapshot::ready(vec![device("a", None, "A", true, None)]),
    ];
    let summaries: std::collections::BTreeSet<_> =
        states.iter().map(PeripheralSnapshot::summary).collect();
    assert_eq!(summaries.len(), states.len());
    assert!(states.iter().all(|s| s.lowest_connected().is_none()));
    assert!(matches!(
        PeripheralSnapshot::failed(Some(&states[3]), "No result").state,
        ScanState::Error(_)
    ));
}

#[test]
fn tooltip_respects_native_utf16_capacity_without_control_characters() {
    let name = format!("Mouse\0\n\t {}", "🦎".repeat(150));
    let snapshot = PeripheralSnapshot::ready(vec![device("a", None, &name, true, Some(17))]);
    let tip = snapshot.tooltip();
    assert!(tip.encode_utf16().count() <= 127);
    assert!(tip.ends_with('…'));
    assert!(tip.contains("17%"));
    assert!(!tip.chars().any(char::is_control));
    assert!(snapshot.devices[0].name.starts_with("Mouse 🦎"));
    assert_ne!(DeviceCategory::Headset.label(), Transport::Usb.label());
    assert_ne!(
        BatterySource::WindowsDeviceProperty.label(),
        BatterySource::Unknown.label()
    );
}

#[test]
fn grouping_and_order_are_stable_when_scan_enumeration_order_varies() {
    let a = device("x", None, "same", true, Some(50));
    let b = device("y", None, "Same", true, Some(50));
    let c = device("z", None, "Before", false, None);
    let sorted = PeripheralSnapshot::ready(vec![a.clone(), b.clone(), c.clone()]);
    assert_eq!(
        sorted
            .devices
            .iter()
            .map(|d| d.id.as_str())
            .collect::<Vec<_>>(),
        ["x", "y", "z"]
    );
    assert_eq!(sorted.lowest_connected().unwrap().id, "x");
    assert_eq!(sorted, PeripheralSnapshot::ready(vec![c, b, a]));
}

#[test]
fn paired_unknown_and_conflicting_charging_are_not_invented() {
    let mut paired = device("p", None, "Paired", true, Some(4));
    paired.connection = ConnectionStatus::Paired;
    paired.charging = Some(true);
    let mut unknown = device("u", None, "Unknown", true, Some(5));
    unknown.connection = ConnectionStatus::Unknown;
    let s = PeripheralSnapshot::ready(vec![paired, unknown]);
    assert!(
        s.devices
            .iter()
            .all(|d| !d.is_connected() && d.battery.is_none() && d.charging.is_none())
    );
    assert_eq!(
        s.devices[0].connection.label(),
        "Paired · connection unknown"
    );
    assert!(s.lowest_connected().is_none());
    assert!(s.summary().contains("connection status unknown"));
    let mut a = device("a", Some("same"), "Headset", true, Some(10));
    let mut b = device("b", Some("same"), "Headset", true, Some(12));
    a.charging = Some(false);
    b.charging = Some(true);
    let s = PeripheralSnapshot::ready(vec![a.clone(), b.clone()]);
    assert_eq!(s.devices[0].charging, None);
    b.charging = None;
    let s = PeripheralSnapshot::ready(vec![a, b]);
    assert_eq!(s.devices[0].charging, Some(false));
}

#[test]
fn batteryhub_source_preserved_without_fabricating_present_battery() {
    let mut fresh = device("batteryhub:Mouse1", None, "Mouse", true, Some(85));
    fresh.source = BatterySource::BatteryHubSnapshot;
    let mut missing = fresh.clone();
    missing.id = "batteryhub:Mouse2".into();
    missing.battery = None;
    let mut stale = fresh.clone();
    stale.id = "batteryhub:Mouse3".into();
    stale.source = BatterySource::BatteryHubLastKnown;
    stale.battery = Some(1);
    stale.charging = Some(true);
    let snapshot = PeripheralSnapshot::ready(vec![fresh, missing, stale]);
    assert_eq!(snapshot.lowest_connected().unwrap().battery, Some(85));
    assert!(snapshot.tooltip().contains("85%"));
    assert!(!snapshot.tooltip().contains("1%"));
    let stale = snapshot
        .devices
        .iter()
        .find(|d| d.source == BatterySource::BatteryHubLastKnown)
        .unwrap();
    assert_eq!(stale.connection, ConnectionStatus::Unknown);
    assert!(stale.battery.is_none() && stale.charging.is_none() && !stale.is_connected());
    let missing = snapshot
        .devices
        .iter()
        .find(|d| d.id == "batteryhub:Mouse2")
        .unwrap();
    assert_eq!(missing.source, BatterySource::BatteryHubSnapshot);
    assert!(missing.battery.is_none());
    assert_eq!(missing.source.label(), "BatteryHub snapshot");
    assert_eq!(stale.source.label(), "BatteryHub last known");
}

#[test]
fn batteryhub_namespace_is_separate_exact_and_stable_across_freshness() {
    let windows = device("batteryhub:Mouse", Some("same"), "Mouse", true, Some(80));
    let mut upper = windows.clone();
    upper.source = BatterySource::BatteryHubSnapshot;
    upper.battery = Some(70);
    let mut lower = upper.clone();
    lower.id = "batteryhub:mouse".into();
    lower.battery = Some(60);
    let mut stale = upper.clone();
    stale.source = BatterySource::BatteryHubLastKnown;
    stale.battery = Some(2);
    assert_eq!(stale.identity(), upper.identity());
    assert_ne!(windows.identity(), upper.identity());
    assert_ne!(lower.identity(), upper.identity());
    let inputs = vec![windows, upper, lower, stale];
    let snapshot = PeripheralSnapshot::ready(inputs.clone());
    assert_eq!(snapshot.devices.len(), 3);
    assert_eq!(snapshot.lowest_connected().unwrap().battery, Some(60));
    assert_eq!(
        snapshot,
        PeripheralSnapshot::ready(inputs.into_iter().rev().collect())
    );
}

#[test]
fn direct_or_disconnected_companion_readings_cannot_enter_numeric_summary() {
    let mut stale = device("batteryhub:Mouse", None, "Mouse", true, Some(1));
    stale.source = BatterySource::BatteryHubLastKnown;
    let raw = PeripheralSnapshot {
        devices: vec![stale.clone()],
        state: ScanState::Ready,
        provider_note: None,
        source_deadline: None,
    };
    assert!(raw.lowest_connected().is_none());
    assert!(!raw.summary().contains("1%"));
    let mut current = stale.clone();
    current.source = BatterySource::BatteryHubSnapshot;
    current.connection = ConnectionStatus::Disconnected;
    current.battery = Some(10);
    stale.battery = Some(2);
    let snapshot = PeripheralSnapshot::ready(vec![stale, current]);
    assert_eq!(snapshot.devices.len(), 1);
    assert_eq!(
        snapshot.devices[0].source,
        BatterySource::BatteryHubSnapshot
    );
    assert_eq!(
        snapshot.devices[0].connection,
        ConnectionStatus::Disconnected
    );
    assert!(snapshot.devices[0].battery.is_none());
    assert!(snapshot.lowest_connected().is_none());
}

#[test]
fn logitech_exact_container_prefers_live_query_not_friendly_name() {
    let mut windows = device("win", Some("same"), "Mouse", true, Some(3));
    windows.charging = Some(false);
    let mut native = device("native", Some("same"), "Mouse", true, Some(76));
    native.source = BatterySource::LogitechHidpp;
    native.charging = Some(true);
    let same_name = device("win2", Some("different"), "Mouse", true, Some(80));
    let snapshot = PeripheralSnapshot::ready(vec![windows, native.clone(), same_name]);
    assert_eq!(snapshot.devices.len(), 2);
    assert_eq!(snapshot.lowest_connected().unwrap().battery, Some(76));
    assert_eq!(snapshot.lowest_connected().unwrap().charging, Some(true));
    assert_eq!(
        snapshot.lowest_connected().unwrap().source,
        BatterySource::LogitechHidpp
    );
    native.battery = None;
    let snapshot = PeripheralSnapshot::ready(vec![native])
        .with_provider_note("Could not read\u{0000}vendor service");
    assert!(snapshot.lowest_connected().is_none());
    assert_eq!(snapshot.devices[0].source, BatterySource::LogitechHidpp);
    assert_eq!(
        snapshot.provider_note.as_deref(),
        Some("Could not read vendor service")
    );
}

#[test]
fn voltage_estimates_never_override_verified_exact_values() {
    let mut measured = device("native", Some("same"), "Mouse", true, Some(50));
    measured.source = BatterySource::LogitechVoltageEstimate;
    let exact = device("win", Some("same"), "Mouse", true, Some(76));
    let preferred = PeripheralSnapshot::ready(vec![measured.clone(), exact]);
    assert_eq!(
        preferred.devices[0].source,
        BatterySource::WindowsDeviceProperty
    );
    assert_eq!(preferred.devices[0].battery, Some(76));
    let estimate = PeripheralSnapshot::ready(vec![measured]);
    assert!(estimate.lowest_connected().unwrap().source.is_estimate());
    assert!(estimate.summary().contains("~50%"));
}

#[test]
fn upstream_expired_snapshot_never_exposes_current_battery() {
    use std::time::{Duration, Instant};
    let now = Instant::now();
    let mut mouse = device("batteryhub:mouse", None, "Mouse", true, Some(44));
    mouse.source = BatterySource::BatteryHubSnapshot;
    let data = PeripheralSnapshot::ready(vec![mouse]);
    let expired = data.clone().with_source_deadline(now);
    let renewed = data
        .clone()
        .with_source_deadline(now + Duration::from_secs(60));
    assert!(expired.same_content(&renewed));
    assert!(!expired.source_fresh_at(now));
    assert!(renewed.source_fresh_at(now));
    assert!(expired.lowest_connected().is_none());
    assert!(expired.summary().contains("out of date"));
    assert!(!expired.summary().contains("44%"));
}

#[test]
fn topology_refresh_intent_coalesces_only_during_active_interest() {
    let mut gate = PeripheralRefreshGate::default();
    assert!(!gate.topology_changed(false));
    assert!(!gate.request_waiting());
    for _ in 0..8 {
        assert!(gate.topology_changed(true));
    }
    assert!(gate.request_waiting());
    gate.clear_request(); // one dispatched refresh acknowledges the burst
    assert!(!gate.request_waiting());
    gate.topology_changed(true);
    gate.suspend();
    assert!(!gate.allows_polling());
    assert!(!gate.request_waiting());
    assert!(!gate.topology_changed(true));
    gate.resume();
    assert!(gate.allows_polling());
    assert!(
        !gate.request_waiting(),
        "resume must not redispatch suspended request"
    );
    assert!(gate.topology_changed(true));
    assert!(gate.request_waiting());
}

#[test]
fn verified_receiver_suppresses_only_redundant_unknown_parent_container() {
    let container = "12345678-1234-1234-1234-123456789abc";
    let parent = device(
        &format!("windows-container:{container}"),
        Some(container),
        "Receiver",
        true,
        None,
    );
    let mut mouse = device(
        &format!("logitech-lightspeed:{container}:1:4087:000123ab"),
        None,
        "G903",
        true,
        Some(50),
    );
    mouse.source = BatterySource::LogitechVoltageEstimate;
    let mut keyboard = device(
        &format!("logitech-lightspeed:{container}:2:4003:000123ac"),
        None,
        "Keyboard",
        true,
        Some(75),
    );
    keyboard.category = DeviceCategory::Keyboard;
    keyboard.source = BatterySource::LogitechHidpp;
    let independent = device("other", Some("other"), "Receiver", true, None);
    let snapshot = PeripheralSnapshot::ready(vec![
        parent.clone(),
        mouse.clone(),
        keyboard.clone(),
        independent.clone(),
    ]);
    assert_eq!(snapshot.devices.len(), 3);
    assert!(snapshot.devices.iter().any(|d| d.id == mouse.id));
    assert!(snapshot.devices.iter().any(|d| d.id == keyboard.id));
    assert!(snapshot.devices.iter().any(|d| d.id == independent.id));
    assert!(!snapshot.devices.iter().any(|d| d.id == parent.id));
    assert_eq!(
        PeripheralSnapshot::ready(vec![parent.clone()])
            .devices
            .len(),
        1
    );
    let measured_parent = PeripheralDevice {
        battery: Some(60),
        ..parent.clone()
    };
    assert_eq!(
        PeripheralSnapshot::ready(vec![measured_parent, mouse.clone()])
            .devices
            .len(),
        2
    );
    // A similar string or unverified source cannot suppress another record.
    let unverified = PeripheralDevice {
        source: BatterySource::WindowsDeviceProperty,
        ..mouse.clone()
    };
    assert_eq!(
        PeripheralSnapshot::ready(vec![parent.clone(), unverified])
            .devices
            .len(),
        2
    );
    let invalid = PeripheralDevice {
        id: format!("logitech-lightspeed:{container}:0:4087:000123ab"),
        ..mouse
    };
    assert_eq!(
        PeripheralSnapshot::ready(vec![parent, invalid])
            .devices
            .len(),
        2
    );
}

#[test]
fn oversized_or_control_identity_and_unattributed_percentage_do_not_enter_ui() {
    let long_name = "🐁".repeat(2000);
    let mut unknown = device("unknown", None, &long_name, true, Some(1));
    unknown.source = BatterySource::Unknown;
    let snapshot = PeripheralSnapshot::ready(vec![
        unknown,
        device(&"x".repeat(1001), None, "Too long", true, Some(2)),
        device(
            "bad
id",
            None,
            "Control",
            true,
            Some(3),
        ),
        device("ok", Some("bad	container"), "Valid", true, Some(80)),
    ]);
    assert_eq!(snapshot.devices.len(), 2);
    let unknown = snapshot.devices.iter().find(|d| d.id == "unknown").unwrap();
    assert!(unknown.battery.is_none());
    assert!(unknown.name.encode_utf16().count() <= 256);
    assert!(unknown.name.ends_with('…'));
    let valid = snapshot.devices.iter().find(|d| d.id == "ok").unwrap();
    assert_eq!(valid.identity(), "instance:ok");
    assert_eq!(snapshot.lowest_connected().unwrap().battery, Some(80));
}

#[test]
fn exact_reading_wins_equal_level_tie_against_estimated() {
    let mut estimated = device("a", None, "Estimated", true, Some(50));
    estimated.source = BatterySource::LogitechVoltageEstimate;
    let exact = device("z", None, "Exact", true, Some(50));
    let snapshot = PeripheralSnapshot::ready(vec![estimated, exact]);
    assert_eq!(snapshot.lowest_connected().unwrap().id, "z");
}

#[test]
fn raw_voltage_is_bound_to_the_current_selected_estimate_not_an_exact_or_stale_row() {
    let container = Some("deadbeef-abcd-0000-0000-123456789abc");
    let mut estimate = device("hidpp", container, "G903", true, Some(50));
    estimate.source = BatterySource::LogitechVoltageEstimate;
    estimate.voltage_mv = Some(3805);
    assert_eq!(
        PeripheralSnapshot::ready(vec![estimate.clone()]).devices[0].voltage_mv,
        Some(3805)
    );
    let exact = device("windows", container, "G903", true, Some(46));
    let snapshot = PeripheralSnapshot::ready(vec![estimate.clone(), exact]);
    assert_eq!(snapshot.devices[0].battery, Some(46));
    assert_eq!(snapshot.devices[0].voltage_mv, None);
    estimate.connection = ConnectionStatus::Disconnected;
    assert_eq!(
        PeripheralSnapshot::ready(vec![estimate.clone()]).devices[0].voltage_mv,
        None
    );
    estimate.connection = ConnectionStatus::Connected;
    estimate.voltage_mv = Some(9000);
    assert_eq!(
        PeripheralSnapshot::ready(vec![estimate]).devices[0].voltage_mv,
        None
    );
}
