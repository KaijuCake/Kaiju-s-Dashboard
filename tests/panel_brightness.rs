#[path = "../src/panel_brightness.rs"]
mod panel_brightness;
use panel_brightness::*;

const PATH: &str = r"\\?\DISPLAY#AUO1234#4&1&0&UID7#{address}";
const PANEL: &str = r"Display\AUO1234\4&1&0&UID7_0";
const OTHER: &str = r"Display\AUO1234\4&1&0&UID70_0";
const AMBIGUOUS: &str = r"Display\AUO1234\4&1&0&UID7_1";

fn rows(entries: &[(&str, u32)]) -> Vec<(String, u32)> {
    entries
        .iter()
        .map(|(id, value)| ((*id).into(), *value))
        .collect()
}

#[test]
fn only_an_unambiguous_full_pnp_identity_can_be_used() {
    assert!(matches(PATH, PANEL));
    assert!(!matches(PATH, OTHER));
    assert_eq!(
        unique_match(PATH, rows(&[(OTHER, 12), (PANEL, 51)])),
        Ok(Some((PANEL.into(), 51)))
    );
    assert_eq!(unique_match(PATH, rows(&[(OTHER, 12)])), Ok(None));
    // Even an invalid reading from a second instance is ambiguous.
    assert!(unique_match(PATH, rows(&[(PANEL, 51), (AMBIGUOUS, 255)])).is_err());
    assert!(unique_match(PATH, rows(&[(PANEL, 51), (PANEL, 51)])).is_err());
}

#[test]
fn closest_advertised_level_rejects_invalid_or_inconsistent_tables() {
    assert_eq!(choose_level(&[100, 0, 25, 75, 50], 50, 63), Ok(75));
    assert_eq!(choose_level(&[100, 80, 40, 0], 80, 60), Ok(40));
    for (levels, current, request) in [
        (&[][..], 20, 10),
        (&[0, 100][..], 50, 60),
        (&[50, 255][..], 50, 60),
        (&[0, 100][..], 255, 25),
        (&[0, 100][..], 0, 101),
    ] {
        assert!(choose_level(levels, current, request).is_err());
    }
    assert!(choose_level(&[0; 102], 0, 20).is_err());
}

#[test]
fn inventory_brightness_uses_only_a_valid_current_level_from_the_table() {
    assert_eq!(validated_current(&[0, 25, 50, 75, 100], 75), Ok(75));
    assert!(validated_current(&[0, 25, 50, 75, 100], 74).is_err());
    assert!(validated_current(&[0, 25, 50, 75, 255], 75).is_err());
    assert!(validated_current(&[0, 25, 50, 75, 100], 256).is_err());
}

#[test]
fn success_acknowledgment_requires_a_bounded_actual_readback() {
    let mut reads = 0;
    let mut sleeps = 0;
    assert_eq!(
        confirm_brightness(
            PATH,
            PANEL,
            75,
            || {
                reads += 1;
                Ok(rows(&[(PANEL, if reads == 3 { 75 } else { 50 })]))
            },
            || sleeps += 1
        ),
        Ok(75)
    );
    assert_eq!((reads, sleeps), (3, 2));

    reads = 0;
    sleeps = 0;
    assert!(
        confirm_brightness(
            PATH,
            PANEL,
            75,
            || {
                reads += 1;
                Ok(rows(&[(PANEL, 50), (OTHER, 75)]))
            },
            || sleeps += 1
        )
        .is_err()
    );
    assert_eq!((reads, sleeps), (8, 7));
}

#[test]
fn readback_rejects_swapped_missing_ambiguous_or_invalid_instances() {
    for entries in [
        &[(AMBIGUOUS, 75)][..],
        &[(PANEL, 75), (AMBIGUOUS, 75)][..],
        &[(OTHER, 75)][..],
        &[(PANEL, 255)][..],
    ] {
        assert!(
            confirm_brightness(
                PATH,
                PANEL,
                75,
                || Ok(rows(entries)),
                || panic!("must fail closed")
            )
            .is_err()
        );
    }
    assert!(
        confirm_brightness(
            PATH,
            PANEL,
            75,
            || Err("driver error".into()),
            || panic!("must fail closed")
        )
        .is_err()
    );
}
