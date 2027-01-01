//! Display map selection/refresh decisions, independent of Win32.
use crate::model::DisplayTile;

fn unique_tiles(tiles: &[DisplayTile]) -> bool {
    tiles.iter().enumerate().all(|(i, tile)| {
        !tile.route_key.is_empty()
            && !tile.device_name.is_empty()
            && !tiles[..i].iter().any(|previous| {
                previous.route_key == tile.route_key
                    || previous.device_name.eq_ignore_ascii_case(&tile.device_name)
            })
    })
}

pub fn same_observation(old: &[DisplayTile], new: &[DisplayTile]) -> bool {
    old.len() == new.len()
        && unique_tiles(old)
        && unique_tiles(new)
        && old.iter().all(|tile| new.contains(tile))
}

pub fn carry_selection(
    selected: Option<&str>,
    old: &[DisplayTile],
    new: &[DisplayTile],
) -> Option<String> {
    let selected = selected?;
    // Ambiguous old or new identities are not a basis for retained selection.
    if !unique_tiles(old) || !unique_tiles(new) {
        return None;
    }
    let old_tile = old
        .iter()
        .find(|tile| tile.device_name.eq_ignore_ascii_case(selected))?;
    if old_tile.route_key.is_empty() {
        return None;
    }
    let mut matches = new
        .iter()
        .filter(|tile| tile.route_key == old_tile.route_key);
    let same = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    Some(same.device_name.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tile(device_name: &str, route_key: &str, x: i32) -> DisplayTile {
        DisplayTile {
            device_name: device_name.into(),
            route_key: route_key.into(),
            x,
            y: 0,
            width: 1920,
            height: 1080,
            primary: x == 0,
        }
    }

    #[test]
    fn reorder_is_not_a_topology_change() {
        let a = tile("DISPLAY1", "physical-A", 0);
        let b = tile("DISPLAY2", "physical-B", 1920);
        assert!(same_observation(&[a.clone(), b.clone()], &[b, a]));
    }

    #[test]
    fn reused_display_name_does_not_keep_selection() {
        let a = tile("DISPLAY2", "physical-A", 0);
        let b = tile("DISPLAY2", "physical-B", 0);
        assert_ne!(a, b);
        assert!(!same_observation(&[a.clone()], &[b.clone()]));
        assert_eq!(carry_selection(Some("DISPLAY2"), &[a], &[b]), None);
    }

    #[test]
    fn same_physical_route_retains_selection_on_name_change() {
        let a = tile("DISPLAY2", "physical-A", 0);
        let b = tile("DISPLAY1", "physical-A", 0);
        assert_eq!(
            carry_selection(Some("DISPLAY2"), &[a], &[b]),
            Some("DISPLAY1".into())
        );
    }

    #[test]
    fn duplicate_old_or_new_tiles_never_masquerade_as_unchanged_observation() {
        let a = tile("DISPLAY1", "physical-A", 0);
        let b = tile("DISPLAY2", "physical-B", 1920);
        assert!(!same_observation(
            &[a.clone(), a.clone()],
            &[a.clone(), b.clone()]
        ));
        assert!(!same_observation(
            &[a.clone(), b.clone()],
            &[a.clone(), a.clone()]
        ));
        assert_eq!(
            carry_selection(Some("DISPLAY1"), &[a.clone(), a.clone()], &[a, b]),
            None
        );
    }

    #[test]
    fn missing_or_ambiguous_route_clears_selection() {
        let a = tile("DISPLAY1", "physical-A", 0);
        let b = tile("DISPLAY2", "physical-A", 1920);
        assert_eq!(
            carry_selection(Some("DISPLAY1"), std::slice::from_ref(&a), &[]),
            None
        );
        assert_eq!(
            carry_selection(Some("DISPLAY1"), &[a.clone()], &[a, b]),
            None
        );
    }
}
