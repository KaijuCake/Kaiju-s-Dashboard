#[path = "../src/monitor_route.rs"]
mod monitor_route;
use monitor_route::*;

fn route(id: &str, target: u32) -> RouteIdentity {
    RouteIdentity {
        id: id.into(),
        device_name: "\\\\.\\DISPLAY1".into(),
        route: RouteSignature {
            source: (0, 1, 1),
            target: (0, 1, target),
            technology: 5,
            available: true,
        },
        logical_handle: Some(42),
        internal: false,
        primary: true,
    }
}

#[test]
fn a_reused_handle_and_device_name_cannot_hide_a_rebound_ccd_route() {
    let before = route("same PNP path", 2);
    let mut after = before.clone();
    after.route.target.2 = 3;
    assert!(!same_inventory(&[before.clone()], &[after.clone()]));
    after = before.clone();
    after.route.source.1 = 7;
    assert!(!same_inventory(&[before.clone()], &[after.clone()]));
    after = before.clone();
    after.route.available = false;
    assert!(!same_inventory(&[before.clone()], &[after.clone()]));
    after = before.clone();
    after.logical_handle = None;
    assert!(!same_inventory(&[before], &[after]));
}

#[test]
fn reordering_is_harmless_but_incomplete_or_ambiguous_snapshots_are_not_equal() {
    let a = route("physical A", 1);
    let b = route("physical B", 2);
    assert!(same_inventory(
        &[a.clone(), b.clone()],
        &[b.clone(), a.clone()]
    ));
    assert!(!same_inventory(&[a.clone(), b.clone()], &[a.clone()]));
    assert!(!same_inventory(&[a.clone(), b], &[a.clone(), a]));
}

#[test]
fn hardware_identity_requires_terminated_well_formed_utf16() {
    let valid: Vec<u16> = r"\\?\DISPLAY#ACME#UID1".encode_utf16().chain([0]).collect();
    assert_eq!(
        wide_identity(&valid).as_deref(),
        Some(r"\\?\DISPLAY#ACME#UID1")
    );
    assert!(wide_identity(&[0]).is_none());
    assert!(wide_identity(&[65]).is_none());
    assert!(wide_identity(&[0xd800, 0]).is_none());
    assert!(wide_identity(&[65, 10, 0]).is_none());
}
