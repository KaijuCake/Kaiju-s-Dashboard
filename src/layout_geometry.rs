// Pure desktop geometry, kept separate from the DisplayConfig calls so a
// preview can be calculated immediately in the UI without touching hardware.
use crate::model::{DisplayPosition, DisplayTile};

fn primary_index(tiles: &[DisplayTile]) -> Result<usize, String> {
    let mut primary = None;
    for (index, tile) in tiles.iter().enumerate() {
        if tile.width == 0
            || tile.height == 0
            || tile.device_name.is_empty()
            || tile.route_key.is_empty()
        {
            return Err(
                "Windows returned an invalid display size or identity. Refresh displays.".into(),
            );
        }
        if tiles[..index].iter().any(|other| {
            other.device_name.eq_ignore_ascii_case(&tile.device_name)
                || other.route_key == tile.route_key
        }) {
            return Err("Duplicated displays cannot be arranged. Extend them in Windows Display settings first.".into());
        }
        if tile.primary && primary.replace(index).is_some() {
            return Err("Windows reported multiple primary displays. Refresh displays.".into());
        }
    }
    primary.ok_or_else(|| "Windows did not identify a primary display. Refresh displays.".into())
}

pub(super) fn check_expected(
    current: &[DisplayTile],
    expected: &[DisplayTile],
) -> Result<(), String> {
    primary_index(current)?;
    primary_index(expected)?;
    // QueryDisplayConfig may enumerate the same routes in a different order.
    // Route identities, positions, source sizes, and primary flag must agree.
    if current.len() != expected.len()
        || current.iter().any(|a| {
            !expected.iter().any(|b| {
                a.device_name.eq_ignore_ascii_case(&b.device_name)
                    && a.route_key == b.route_key
                    && (a.x, a.y, a.width, a.height, a.primary)
                        == (b.x, b.y, b.width, b.height, b.primary)
            })
        })
    {
        return Err("The display arrangement changed since it was loaded. Refresh displays and arrange them again.".into());
    }
    Ok(())
}

pub(super) fn current_positions(tiles: &[DisplayTile]) -> Vec<DisplayPosition> {
    tiles
        .iter()
        .map(|tile| DisplayPosition {
            device_name: tile.device_name.clone(),
            x: tile.x,
            y: tile.y,
        })
        .collect()
}

#[derive(Clone, Copy)]
struct Rect {
    left: i64,
    top: i64,
    right: i64,
    bottom: i64,
}

impl Rect {
    fn at(tile: &DisplayTile, x: i64, y: i64) -> Self {
        Self {
            left: x,
            top: y,
            right: x + i64::from(tile.width),
            bottom: y + i64::from(tile.height),
        }
    }

    fn intersection(self, other: Self) -> (i64, i64) {
        (
            self.right.min(other.right) - self.left.max(other.left),
            self.bottom.min(other.bottom) - self.top.max(other.top),
        )
    }
}

fn validate_rects(rects: &[Rect], primary: usize) -> Result<(), String> {
    let mut neighbours = vec![Vec::new(); rects.len()];
    for (i, rect) in rects.iter().enumerate() {
        for (j, other) in rects[..i].iter().enumerate() {
            let (shared_width, shared_height) = rect.intersection(*other);
            if shared_width > 0 && shared_height > 0 {
                return Err("Display tiles must not overlap.".into());
            }
            if (shared_width == 0 && shared_height > 0) || (shared_width > 0 && shared_height == 0)
            {
                neighbours[i].push(j);
                neighbours[j].push(i);
            }
        }
    }
    let mut seen = vec![false; rects.len()];
    seen[primary] = true;
    let mut pending = vec![primary];
    while let Some(i) = pending.pop() {
        for &j in &neighbours[i] {
            if !seen[j] {
                seen[j] = true;
                pending.push(j);
            }
        }
    }
    if seen.iter().all(|&connected| connected) {
        Ok(())
    } else {
        Err(
            "Displays must share an edge; gaps and corner-only connections are not supported."
                .into(),
        )
    }
}

fn normalized(
    tiles: &[DisplayTile],
    coordinates: &[(i64, i64)],
    primary: usize,
) -> Result<Vec<DisplayPosition>, String> {
    let (origin_x, origin_y) = coordinates[primary];
    let mut result = Vec::with_capacity(tiles.len());
    let mut rects = Vec::with_capacity(tiles.len());
    for (tile, &(x, y)) in tiles.iter().zip(coordinates) {
        let x = x - origin_x;
        let y = y - origin_y;
        let rect = Rect::at(tile, x, y);
        if i32::try_from(rect.left).is_err()
            || i32::try_from(rect.top).is_err()
            || i32::try_from(rect.right).is_err()
            || i32::try_from(rect.bottom).is_err()
        {
            return Err(
                "The proposed desktop positions are outside the range Windows supports.".into(),
            );
        }
        rects.push(rect);
        result.push(DisplayPosition {
            device_name: tile.device_name.clone(),
            x: x as i32,
            y: y as i32,
        });
    }
    validate_rects(&rects, primary)?;
    Ok(result)
}

/// Validate all positions and translate the proposed desktop so the existing
/// physical primary stays at Windows' (0, 0). Never normalize relative to
/// whichever tile happens to be dragged.
pub(super) fn validate_arrangement(
    tiles: &[DisplayTile],
    positions: &[DisplayPosition],
) -> Result<Vec<DisplayPosition>, String> {
    let primary = primary_index(tiles)?;
    validate_for_primary(tiles, positions, primary)
}

/// A primary switch is a translation of the same validated desktop.
pub(super) fn arrangement_with_primary(
    tiles: &[DisplayTile],
    positions: &[DisplayPosition],
    device_name: &str,
) -> Result<Vec<DisplayPosition>, String> {
    primary_index(tiles)?;
    let primary = tiles
        .iter()
        .position(|tile| tile.device_name.eq_ignore_ascii_case(device_name))
        .ok_or("The proposed primary display is no longer active.")?;
    validate_for_primary(tiles, positions, primary)
}

fn validate_for_primary(
    tiles: &[DisplayTile],
    positions: &[DisplayPosition],
    primary: usize,
) -> Result<Vec<DisplayPosition>, String> {
    if tiles.len() != positions.len() {
        return Err("The arrangement must contain every active display exactly once.".into());
    }
    let mut coordinates = Vec::with_capacity(tiles.len());
    for tile in tiles {
        let mut matching = positions
            .iter()
            .filter(|position| tile.device_name.eq_ignore_ascii_case(&position.device_name));
        let Some(position) = matching.next() else {
            return Err("A proposed display is no longer active. Refresh displays.".into());
        };
        if matching.next().is_some() {
            return Err("The arrangement specifies the same display twice.".into());
        }
        coordinates.push((i64::from(position.x), i64::from(position.y)));
    }
    normalized(tiles, &coordinates, primary)
}

/// Keep the arrangement if the new size fits. Otherwise shift the displays
/// completely beyond its changed right/bottom edge, retaining their relative
/// positions. Complex arrangements that would overlap or disconnect are refused
/// rather than silently replacing a user's setup with a horizontal row.
pub(super) fn resize_display(
    tiles: &[DisplayTile],
    selected: usize,
    width: u32,
    height: u32,
) -> Result<Vec<DisplayPosition>, String> {
    let primary = primary_index(tiles)?;
    let old = tiles
        .get(selected)
        .ok_or("The selected display is no longer active.")?;
    if width == 0 || height == 0 {
        return Err("The display mode has no usable desktop area.".into());
    }
    let mut resized = tiles.to_vec();
    resized[selected].width = width;
    resized[selected].height = height;
    let original = tiles
        .iter()
        .map(|tile| (i64::from(tile.x), i64::from(tile.y)))
        .collect::<Vec<_>>();
    if let Ok(positions) = normalized(&resized, &original, primary) {
        return Ok(positions);
    }
    let right = i64::from(old.x) + i64::from(old.width);
    let bottom = i64::from(old.y) + i64::from(old.height);
    let dx = i64::from(width) - i64::from(old.width);
    let dy = i64::from(height) - i64::from(old.height);
    // Try both coordinate changes, and each separately. This avoids shifting
    // monitors on an unaffected axis if doing so would separate another edge.
    for (move_x, move_y) in [(true, true), (true, false), (false, true)] {
        let changed = original
            .iter()
            .enumerate()
            .map(|(index, &(x, y))| {
                if index == selected {
                    return (x, y);
                }
                (
                    x + if move_x && x >= right { dx } else { 0 },
                    y + if move_y && y >= bottom { dy } else { 0 },
                )
            })
            .collect::<Vec<_>>();
        if let Ok(positions) = normalized(&resized, &changed, primary) {
            return Ok(positions);
        }
    }
    Err("This display mode would overlap or disconnect your current arrangement. Adjust the displays in Windows Display settings, then try again.".into())
}

fn distance(a: (i64, i64), b: (i64, i64)) -> i128 {
    let x = i128::from(a.0 - b.0);
    let y = i128::from(a.1 - b.1);
    x * x + y * y
}

/// Snap a requested position to the nearest legal layout. Prefer the cursor's
/// exact position when valid, then edge-contact candidates. An explicit drag
/// over another display's position can swap both tiles if that swap is legal.
/// This allows left/right, vertical and mixed-resolution arrangements without
/// guessing a rectangular physical grid or overlapping phantom monitors.
pub fn snap_move(
    tiles: &[DisplayTile],
    device_name: &str,
    x: i32,
    y: i32,
) -> Result<Vec<DisplayPosition>, String> {
    let primary = primary_index(tiles)?;
    if tiles.len() < 2 {
        return Err("Connect and extend at least two displays to arrange them.".into());
    }
    let moved = tiles
        .iter()
        .position(|tile| tile.device_name.eq_ignore_ascii_case(device_name))
        .ok_or("A selected display is no longer active. Refresh displays.")?;
    let initial: Vec<_> = tiles
        .iter()
        .map(|tile| (i64::from(tile.x), i64::from(tile.y)))
        .collect();
    let target = (i64::from(x), i64::from(y));
    let width = i64::from(tiles[moved].width);
    let height = i64::from(tiles[moved].height);
    let rects: Vec<_> = tiles
        .iter()
        .zip(&initial)
        .map(|(tile, &(x, y))| Rect::at(tile, x, y))
        .collect();
    let mut best: Option<(i128, bool, Vec<DisplayPosition>)> = None;
    let mut consider = |pos: (i64, i64), exchange: Option<usize>| {
        let score = distance(pos, target);
        let swaps = exchange.is_some();
        if best
            .as_ref()
            .is_some_and(|(d, swap, _)| (score, swaps) >= (*d, *swap))
        {
            return;
        }
        let mut draft = initial.clone();
        draft[moved] = pos;
        if let Some(index) = exchange {
            draft[index] = initial[moved];
        }
        if let Ok(positions) = normalized(tiles, &draft, primary) {
            best = Some((score, swaps, positions));
        }
    };
    consider(target, None);
    // Coordinates at the edges of all other rectangles are useful when a
    // third display would otherwise overlap a snapped tile.
    let mut xs = vec![target.0];
    let mut ys = vec![target.1];
    for (i, other) in rects.iter().enumerate() {
        if i == moved {
            continue;
        }
        xs.extend([
            other.left - width,
            other.left,
            other.right - width,
            other.right,
        ]);
        ys.extend([
            other.top - height,
            other.top,
            other.bottom - height,
            other.bottom,
        ]);
    }
    for (i, other) in rects.iter().enumerate() {
        if i == moved {
            continue;
        }
        consider(initial[i], Some(i));
        let min_y = other.top - height + 1;
        let max_y = other.bottom - 1;
        for yy in ys.iter().copied().chain([min_y, max_y]) {
            let yy = yy.clamp(min_y, max_y);
            consider((other.left - width, yy), None);
            consider((other.right, yy), None);
        }
        let min_x = other.left - width + 1;
        let max_x = other.right - 1;
        for xx in xs.iter().copied().chain([min_x, max_x]) {
            let xx = xx.clamp(min_x, max_x);
            consider((xx, other.top - height), None);
            consider((xx, other.bottom), None);
        }
    }
    // The existing position is a last resort if all candidate moves are
    // invalid. UI can treat an unchanged result as a no-op.
    consider(initial[moved], None);
    best.map(|(_, _, positions)| positions)
        .ok_or_else(|| "No connected arrangement was found. Try an adjacent edge.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn display(name: &str, x: i32, y: i32, width: u32, height: u32, primary: bool) -> DisplayTile {
        DisplayTile {
            device_name: name.into(),
            route_key: format!("route:{name}"),
            x,
            y,
            width,
            height,
            primary,
        }
    }

    fn position(name: &str, x: i32, y: i32) -> DisplayPosition {
        DisplayPosition {
            device_name: name.into(),
            x,
            y,
        }
    }

    #[test]
    fn preserves_primary_on_negative_and_vertical_mixed_resolution_layout() {
        let tiles = [
            display("A", 0, 0, 1920, 1080, true),
            display("B", 1920, 0, 1080, 1920, false),
        ];
        let placed =
            validate_arrangement(&tiles, &[position("B", 100, 2020), position("A", 100, 940)])
                .unwrap();
        assert_eq!(placed, [position("A", 0, 0), position("B", 0, 1080)]);
        let placed = snap_move(&tiles, "B", -1200, 200).unwrap();
        assert_eq!(placed, [position("A", 0, 0), position("B", -1080, 200)]);
        let placed = snap_move(&tiles, "B", 150, -1980).unwrap();
        assert_eq!(placed, [position("A", 0, 0), position("B", 150, -1920)]);
    }

    #[test]
    fn dragging_primary_rebases_every_display() {
        let tiles = [
            display("A", 0, 0, 1920, 1080, true),
            display("B", 1920, 0, 1920, 1080, false),
        ];
        let placed = snap_move(&tiles, "A", 3840, 0).unwrap();
        assert_eq!(placed, [position("A", 0, 0), position("B", -1920, 0)]);
    }

    #[test]
    fn drag_onto_other_display_swaps_equal_sized_tiles() {
        let tiles = [
            display("A", 0, 0, 1920, 1080, true),
            display("B", 1920, 0, 1920, 1080, false),
        ];
        let placed = snap_move(&tiles, "B", 0, 0).unwrap();
        assert_eq!(placed, [position("A", 0, 0), position("B", -1920, 0)]);
    }

    #[test]
    fn moving_bridge_display_never_leaves_other_displays_disconnected() {
        let tiles = [
            display("A", 0, 0, 100, 100, true),
            display("B", 100, 0, 100, 100, false),
            display("C", 200, 0, 100, 100, false),
        ];
        let result = snap_move(&tiles, "B", 100, 500).unwrap();
        assert_eq!(validate_arrangement(&tiles, &result).unwrap(), result);
    }

    #[test]
    fn rejects_overlap_gap_and_corner_only_connection() {
        let tiles = [
            display("A", 0, 0, 100, 100, true),
            display("B", 100, 0, 100, 100, false),
        ];
        for (x, y, reason) in [(50, 50, "overlap"), (101, 0, "gaps"), (100, 100, "corner")] {
            assert!(
                validate_arrangement(&tiles, &[position("A", 0, 0), position("B", x, y)])
                    .unwrap_err()
                    .contains(reason)
            );
        }
    }

    #[test]
    fn validates_all_display_ids_and_detects_stale_snapshot_and_hotplug() {
        let a = display("A", 0, 0, 100, 100, true);
        let b = display("B", 100, 0, 100, 100, false);
        let tiles = [a.clone(), b.clone()];
        // Query ordering is not stable, and device names compare case-insensitively.
        let mut b_lower = b.clone();
        b_lower.device_name = "b".into();
        check_expected(&tiles, &[b_lower, a.clone()]).unwrap();
        let mut changed = b.clone();
        changed.route_key = "new target at same source".into();
        assert!(check_expected(&tiles, &[a.clone(), changed]).is_err());
        let mut changed = b.clone();
        changed.x = 200;
        assert!(check_expected(&tiles, &[a.clone(), changed]).is_err());
        assert!(check_expected(&tiles, &[a.clone()]).is_err());
        assert!(
            validate_arrangement(&tiles, &[position("A", 0, 0), position("A", 100, 0)]).is_err()
        );
        assert!(validate_arrangement(&tiles, &[position("A", 0, 0)]).is_err());
        assert!(
            validate_arrangement(&tiles, &[position("A", 0, 0), position("new", 100, 0)]).is_err()
        );
        assert!(
            validate_arrangement(
                &[a.clone(), a],
                &[position("A", 0, 0), position("A", 100, 0)]
            )
            .unwrap_err()
            .contains("Duplicated")
        );
    }

    #[test]
    fn rejects_invalid_sizes_multiple_primaries_and_overflow() {
        let tiles = [
            display("A", 0, 0, 100, 100, true),
            display("B", 100, 0, u32::MAX, 100, false),
        ];
        assert!(
            validate_arrangement(&tiles, &current_positions(&tiles))
                .unwrap_err()
                .contains("range")
        );
        let tiles = [
            display("A", 0, 0, 100, 100, true),
            display("B", 100, 0, 100, 100, true),
        ];
        assert!(validate_arrangement(&tiles, &current_positions(&tiles)).is_err());
        let tiles = [display("A", 0, 0, 0, 100, true)];
        assert!(validate_arrangement(&tiles, &current_positions(&tiles)).is_err());
    }

    #[test]
    fn one_display_remains_at_the_origin_and_cannot_be_dragged() {
        let tiles = [display("A", 0, 0, 1920, 1080, true)];
        assert_eq!(
            validate_arrangement(&tiles, &[position("A", 30, 50)]).unwrap(),
            [position("A", 0, 0)]
        );
        assert!(snap_move(&tiles, "A", 10, 20).is_err());
    }

    #[test]
    fn primary_switch_rebases_all_tiles_and_rejects_unknown_device() {
        let tiles = [
            display("A", 0, 0, 1920, 1080, true),
            display("B", 1920, 100, 1280, 720, false),
            display("C", -1080, -300, 1080, 1920, false),
        ];
        let positions = arrangement_with_primary(&tiles, &current_positions(&tiles), "b").unwrap();
        assert_eq!(
            positions,
            [
                position("A", -1920, -100),
                position("B", 0, 0),
                position("C", -3000, -400),
            ]
        );
        assert!(arrangement_with_primary(&tiles, &current_positions(&tiles), "missing").is_err());
    }

    #[test]
    fn mode_resize_moves_neighbour_chain_and_keeps_physical_primary() {
        let tiles = [
            display("A", 0, 0, 1920, 1080, true),
            display("B", 1920, 0, 1280, 720, false),
            display("C", 3200, 0, 1920, 1080, false),
        ];
        let placement = resize_display(&tiles, 1, 720, 1280).unwrap();
        assert_eq!(
            placement,
            [
                position("A", 0, 0),
                position("B", 1920, 0),
                position("C", 2640, 0),
            ]
        );
        let placement = resize_display(&tiles, 0, 1080, 1920).unwrap();
        assert_eq!(
            placement,
            [
                position("A", 0, 0),
                position("B", 1080, 0),
                position("C", 2360, 0),
            ]
        );
    }

    #[test]
    fn mode_resize_never_creates_overlap_gap_or_out_of_range_desktop() {
        let tiles = [
            display("A", 0, 0, 1920, 1080, true),
            display("B", 1920, 1000, 1280, 720, false),
        ];
        assert!(resize_display(&tiles, 0, 800, 600).is_err());
        assert!(resize_display(&tiles, 0, u32::MAX, 1080).is_err());
        assert_eq!(
            resize_display(&tiles[..1], 0, 1080, 1920).unwrap(),
            [position("A", 0, 0)]
        );
    }
}
