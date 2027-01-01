use std::{io, mem::size_of, ptr::null_mut};

use crate::model::{DisplayPosition, DisplayTile};

#[path = "layout_geometry.rs"]
mod geometry;
pub use geometry::snap_move;

#[path = "layout_modes.rs"]
mod modes;
pub use modes::{DisplayMode, DisplayModes, display_modes, preview_mode};

use windows_sys::Win32::{
    Devices::Display::{
        DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
        DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_MODE_INFO,
        DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE, DISPLAYCONFIG_PATH_INFO,
        DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_SOURCE_MODE,
        DISPLAYCONFIG_TARGET_DEVICE_NAME, DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes,
        QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig, SDC_APPLY, SDC_SAVE_TO_DATABASE,
        SDC_USE_SUPPLIED_DISPLAY_CONFIG, SDC_VALIDATE, SetDisplayConfig,
    },
    Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, LUID, POINTL},
};

pub struct Layout {
    original: Snapshot,
    trial: Snapshot,
    mode: Option<modes::ModeChange>,
    // If Windows reported failure and recapture was inconclusive, a guarded
    // trial survives only to permit rollback. It may never be persisted.
    apply_error: Option<String>,
}

impl Layout {
    fn validate_and_apply(
        original: Snapshot,
        trial: Snapshot,
        validate_action: &str,
        preview_action: &str,
    ) -> Result<Self, String> {
        trial.set(SDC_VALIDATE, validate_action)?;
        let current = Snapshot::capture()?;
        if !current.matches(&original)? {
            return Err("The display arrangement changed during validation. Refresh displays and try again.".into());
        }
        // A refresh-rate-only change during validation is allowed. Use the
        // freshest path and target mode tables so position changes do not
        // overwrite that unrelated configuration change.
        let mut trial_current = current.clone();
        for path in &current.paths {
            let proposed_path = trial
                .paths
                .iter()
                .find(|candidate| route(candidate) == route(path))
                .ok_or("A proposed display is no longer active.")?;
            let (_, proposed) = trial.source(proposed_path)?;
            let (index, mut mode) = current.source(path)?;
            mode.position = proposed.position;
            trial_current.modes[index].Anonymous.sourceMode = mode;
        }
        trial_current.set(SDC_VALIDATE, "validate the current display modes")?;
        if !Snapshot::capture()?.matches_full(&current)? {
            return Err(
                "The display modes changed during validation. Refresh displays and try again."
                    .into(),
            );
        }
        Self::apply(current, trial_current, preview_action)
    }

    fn apply(original: Snapshot, trial: Snapshot, action: &str) -> Result<Self, String> {
        // A failed native status does not prove that no screen was moved.
        // Recapture even on error: a partial driver apply must still have an
        // original snapshot and a guarded rollback path.
        let applied = trial.set(SDC_APPLY, action);
        if let Ok(observed) = Snapshot::capture() {
            match classify_arrangement_apply(applied.is_ok(), &original, &trial, &observed) {
                ArrangementAfterApply::Adopt => {
                    return Ok(Self {
                        original,
                        trial: observed,
                        mode: None,
                        apply_error: None,
                    });
                }
                ArrangementAfterApply::Unchanged => {
                    return Err(applied.err().unwrap_or_else(|| {
                        "Windows did not change the display arrangement. Nothing was saved.".into()
                    }));
                }
                ArrangementAfterApply::Restore => {
                    let message = applied.err().unwrap_or_else(|| {
                        "Windows applied only part of the display arrangement.".into()
                    });
                    return match Self::restore_positions(observed, &original) {
                        Ok(()) => Err(format!("{message} The previous arrangement was restored.")),
                        Err(error) => {
                            // This partial arrangement was attributable to our
                            // attempt. Keep a guarded rollback-only transaction
                            // if the immediate repair failed. A fresh capture
                            // will still reject unrelated/hotplug changes.
                            Ok(Self {
                                original,
                                trial,
                                mode: None,
                                apply_error: Some(format!(
                                    "{message} Immediate rollback failed. {error}"
                                )),
                            })
                        }
                    };
                }
                ArrangementAfterApply::Unrelated => {
                    let message = applied.err().unwrap_or_else(|| {
                        "Windows reported a different arrangement after preview.".into()
                    });
                    return Err(format!(
                        "{message} Nothing was saved by the dashboard. Review Windows Display settings before arranging the displays again."
                    ));
                }
                ArrangementAfterApply::Unverified => {}
            }
        }
        // If a transient query failure prevented verification, retain the
        // guarded trial and its timeout rather than abandoning rollback.
        // Both Keep and Restore independently require a matching snapshot.
        Ok(Self {
            original,
            trial,
            mode: None,
            apply_error: applied.err(),
        })
    }

    pub fn preview_map(&self) -> Result<Vec<DisplayTile>, String> {
        if let Some(error) = &self.apply_error {
            // The existing DisplayMap error path leaves map_fresh false,
            // disables Keep, and displays our message with the countdown.
            // Revert remains available; the worker retains its timeout.
            return Err(format!(
                "{error} This preview cannot be kept. Rollback is pending."
            ));
        }
        let current = Snapshot::capture()?;
        if !self.matches_trial(&current)? {
            return Err("Windows changed the arrangement during preview. The dashboard cannot safely save or restore an unrelated layout.".into());
        }
        current.tiles()
    }

    fn matches_trial(&self, current: &Snapshot) -> Result<bool, String> {
        match &self.mode {
            Some(change) => change.matches_trial(current, &self.trial),
            None => current.matches(&self.trial),
        }
    }

    pub fn restore(&self) -> Result<(), String> {
        let current = Snapshot::capture()?;
        if let Some(change) = &self.mode {
            return change.restore(current, &self.original, &self.trial);
        }
        if current.matches(&self.original)? {
            return Ok(());
        }
        if !current.matches(&self.trial)?
            && !current.positions_at_known_locations(&self.original, &self.trial)?
        {
            return Err("The display arrangement changed during the trial. Open Windows Display settings to review it.".into());
        }
        Self::restore_positions(current, &self.original)
    }

    fn restore_positions(mut current: Snapshot, original: &Snapshot) -> Result<(), String> {
        let before = current.clone();
        // Restore the positions using the current mode tables so unrelated target
        // settings, such as a refresh rate changed during the trial, survive.
        for original_path in &original.paths {
            let path = current
                .paths
                .iter()
                .find(|path| route(path) == route(original_path))
                .ok_or("An original display is no longer active.")?;
            let (index, mut mode) = current.source(path)?;
            mode.position = original.source(original_path)?.1.position;
            current.modes[index].Anonymous.sourceMode = mode;
        }
        current.set(SDC_VALIDATE, "validate the original display positions")?;
        if !Snapshot::capture()?.matches_full(&before)? {
            return Err("Display modes changed during rollback validation. Review Windows Display settings.".into());
        }
        current.set(SDC_APPLY, "restore the display arrangement")?;
        if !Snapshot::capture()?.matches_full(&current)? {
            return Err("Windows did not restore the original arrangement. Review Windows Display settings.".into());
        }
        Ok(())
    }

    fn check_persistable(&self) -> Result<(), String> {
        match &self.apply_error {
            None => Ok(()),
            Some(error) => Err(format!("{error} This unverified preview cannot be saved.")),
        }
    }

    pub fn save_trial(&self) -> Result<(), String> {
        self.check_persistable()?;
        let current = Snapshot::capture()?;
        if !self.matches_trial(&current)? {
            return Err("The display arrangement changed during the trial. Open Windows Display settings to review it.".into());
        }
        current.set(
            SDC_APPLY | SDC_SAVE_TO_DATABASE,
            "save the display arrangement",
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ArrangementAfterApply {
    Adopt,
    Unchanged,
    Restore,
    Unrelated,
    Unverified,
}

fn classify_arrangement_apply(
    applied: bool,
    original: &Snapshot,
    trial: &Snapshot,
    observed: &Snapshot,
) -> ArrangementAfterApply {
    // Never adopt a trial when SetDisplayConfig reported failure, even if
    // the positions happen to be what we requested. If the observed change
    // is attributable to this attempt, restore it instead.
    match (observed.matches(original), observed.matches(trial)) {
        (Ok(true), _) => ArrangementAfterApply::Unchanged,
        (Ok(false), Ok(true)) if applied => ArrangementAfterApply::Adopt,
        (Ok(false), Ok(_)) => match observed.positions_at_known_locations(original, trial) {
            Ok(true) => ArrangementAfterApply::Restore,
            Ok(false) => ArrangementAfterApply::Unrelated,
            Err(_) => ArrangementAfterApply::Unverified,
        },
        _ => ArrangementAfterApply::Unverified,
    }
}

/// Read the real DisplayConfig topology rather than inferring positions from
/// a monitor's enumeration order or DPI-scaled Win32 window coordinates.
pub fn display_map() -> Result<Vec<DisplayTile>, String> {
    Snapshot::capture()?.tiles()
}

pub fn arrange(expected: &[DisplayTile], positions: &[DisplayPosition]) -> Result<Layout, String> {
    arrange_impl(expected, positions, None)
}

/// Restore positions and a chosen physical primary in one preview. Profiles
/// must be resolved against the live, same connected display set first.
pub fn arrange_with_primary(
    expected: &[DisplayTile],
    positions: &[DisplayPosition],
    primary: &str,
) -> Result<Layout, String> {
    arrange_impl(expected, positions, Some(primary))
}

pub fn make_primary(expected: &[DisplayTile], device_name: &str) -> Result<Layout, String> {
    arrange_with_primary(
        expected,
        &geometry::current_positions(expected),
        device_name,
    )
}

fn arrange_impl(
    expected: &[DisplayTile],
    positions: &[DisplayPosition],
    primary: Option<&str>,
) -> Result<Layout, String> {
    let original = Snapshot::capture()?;
    let tiles = original.tiles()?;
    geometry::check_expected(&tiles, expected)?;
    if tiles.len() < 2 {
        return Err("Connect and extend at least two displays to arrange them.".into());
    }
    let positions = if let Some(primary) = primary {
        geometry::arrangement_with_primary(&tiles, positions, primary)?
    } else {
        geometry::validate_arrangement(&tiles, positions)?
    };
    if positions == geometry::current_positions(&tiles) {
        return Err("Displays are already in that arrangement.".into());
    }
    let mut trial = original.clone();
    // Only positions change. Existing source dimensions and target signals are
    // preserved on every route.
    for (path, position) in original.paths.iter().zip(positions) {
        let (index, mut mode) = original.source(path)?;
        mode.position = POINTL {
            x: position.x,
            y: position.y,
        };
        trial.modes[index].Anonymous.sourceMode = mode;
    }
    Layout::validate_and_apply(
        original,
        trial,
        "validate the display arrangement",
        "preview the display arrangement",
    )
}

pub fn swap(first: &str, second: &str) -> Result<Layout, String> {
    let expected = display_map()?;
    swap_expected(&expected, first, second)
}

/// Bind a dropdown swap to the same native physical display identities the
/// user saw. DISPLAYn names may be reassigned immediately after a hotplug.
pub fn swap_expected(
    expected: &[DisplayTile],
    first: &str,
    second: &str,
) -> Result<Layout, String> {
    if first.eq_ignore_ascii_case(second) {
        return Err("Choose two different displays.".into());
    }

    let original = Snapshot::capture()?;
    geometry::check_expected(&original.tiles()?, expected)?;
    let mut trial = original.clone();
    let mut modes = Vec::with_capacity(original.paths.len());
    let mut selected = [None, None];
    for (path_index, path) in original.paths.iter().enumerate() {
        let name = source_name(path)?;
        let source = original.source(path)?;
        if modes.iter().any(|&(index, _)| index == source.0) {
            return Err("Duplicated displays cannot be swapped. Extend the displays in Windows Display settings first.".into());
        }
        for (name_to_find, slot) in [first, second].into_iter().zip(&mut selected) {
            if name.eq_ignore_ascii_case(name_to_find) && slot.replace(path_index).is_some() {
                return Err("Windows reported more than one match for a selected display.".into());
            }
        }
        modes.push(source);
    }

    let [Some(first), Some(second)] = selected else {
        return Err(
            "A selected display is no longer active. Refresh the display list and try again."
                .into(),
        );
    };
    exchange_positions(&mut modes, first, second)?;
    for (index, source_mode) in modes {
        trial.modes[index].Anonymous.sourceMode = source_mode;
    }
    Layout::validate_and_apply(
        original,
        trial,
        "validate the swapped positions",
        "swap the display positions",
    )
}

#[derive(Clone)]
struct Snapshot {
    paths: Vec<DISPLAYCONFIG_PATH_INFO>,
    modes: Vec<DISPLAYCONFIG_MODE_INFO>,
    // Target IDs can survive an unplug/replug on the same port, so also
    // capture Windows' physical device-interface path whenever available.
    targets: Vec<Option<String>>,
}

impl Snapshot {
    fn capture() -> Result<Self, String> {
        // A hotplug can change the required buffer sizes between calls.
        for _ in 0..3 {
            let mut path_count = 0;
            let mut mode_count = 0;
            let status = unsafe {
                GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count)
            };
            check_status(status as i32, "count the active displays")?;
            if path_count == 0 || mode_count == 0 {
                return Err("Windows reported no active display arrangement.".into());
            }

            let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
            let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
            let status = unsafe {
                QueryDisplayConfig(
                    QDC_ONLY_ACTIVE_PATHS,
                    &mut path_count,
                    paths.as_mut_ptr(),
                    &mut mode_count,
                    modes.as_mut_ptr(),
                    null_mut(),
                )
            };
            if status == ERROR_INSUFFICIENT_BUFFER {
                continue;
            }
            check_status(status as i32, "read the active displays")?;
            paths.truncate(path_count as usize);
            modes.truncate(mode_count as usize);
            let targets = paths.iter().map(target_identity).collect();
            return Ok(Self {
                paths,
                modes,
                targets,
            });
        }
        Err("The active displays kept changing. Refresh the display list and try again.".into())
    }

    fn source(
        &self,
        path: &DISPLAYCONFIG_PATH_INFO,
    ) -> Result<(usize, DISPLAYCONFIG_SOURCE_MODE), String> {
        // Without QDC_VIRTUAL_MODE_AWARE, the union contains a single 32-bit mode index.
        let index = unsafe { path.sourceInfo.Anonymous.modeInfoIdx } as usize;
        let info = self
            .modes
            .get(index)
            .filter(|mode| {
                mode.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE
                    && endpoint(mode.adapterId, mode.id)
                        == endpoint(path.sourceInfo.adapterId, path.sourceInfo.id)
            })
            .ok_or("Windows did not return the desktop mode for an active display.")?;
        Ok((index, unsafe { info.Anonymous.sourceMode }))
    }

    fn tiles(&self) -> Result<Vec<DisplayTile>, String> {
        let mut tiles: Vec<DisplayTile> = Vec::with_capacity(self.paths.len());
        let mut sources = Vec::with_capacity(self.paths.len());
        for (path_index, path) in self.paths.iter().enumerate() {
            let name = source_name(path)?;
            let (index, mode) = self.source(path)?;
            let active_route = route(path);
            // Duplicate (cloned) output paths use the same desktop source.
            // Never treat those targets as independently movable.
            if sources.iter().any(|&(existing_index, endpoint)| {
                existing_index == index || endpoint == active_route.0
            }) || tiles
                .iter()
                .any(|tile| tile.device_name.eq_ignore_ascii_case(&name))
            {
                return Err("Duplicated displays cannot be arranged. Extend them in Windows Display settings first.".into());
            }
            sources.push((index, active_route.0));
            if name.is_empty() || mode.width == 0 || mode.height == 0 {
                return Err(
                    "Windows returned an invalid display identity or size. Refresh displays."
                        .into(),
                );
            }
            if path.targetInfo.targetAvailable == 0 {
                return Err("An active display was disconnected. Refresh displays.".into());
            }
            let identity = self.targets[path_index].as_deref()
                .ok_or("Windows could not report a stable identity for an active display. Refresh displays or arrange them in Windows Display settings.")?;
            tiles.push(DisplayTile {
                device_name: name,
                route_key: format!("{:?}:{:?}:{identity}", active_route.0, active_route.1),
                x: mode.position.x,
                y: mode.position.y,
                width: mode.width,
                height: mode.height,
                primary: mode.position.x == 0 && mode.position.y == 0,
            });
        }
        if tiles.iter().filter(|tile| tile.primary).count() != 1 {
            return Err(
                "Windows did not identify one primary desktop origin. Refresh displays.".into(),
            );
        }
        Ok(tiles)
    }

    fn matches(&self, other: &Self) -> Result<bool, String> {
        if self.paths.len() != other.paths.len() {
            return Ok(false);
        }
        for (index, path) in self.paths.iter().enumerate() {
            let Some((other_index, other_path)) = other
                .paths
                .iter()
                .enumerate()
                .find(|(_, item)| route(item) == route(path))
            else {
                return Ok(false);
            };
            if self.targets[index].is_none()
                || self.targets[index] != other.targets[other_index]
                || path.targetInfo.rotation != other_path.targetInfo.rotation
                || path.targetInfo.targetAvailable == 0
                || other_path.targetInfo.targetAvailable == 0
            {
                return Ok(false);
            }
            let (_, a) = self.source(path)?;
            let (_, b) = other.source(other_path)?;
            if (a.position.x, a.position.y, a.width, a.height, a.pixelFormat)
                != (b.position.x, b.position.y, b.width, b.height, b.pixelFormat)
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn set(&self, flags: u32, action: &str) -> Result<(), String> {
        let status = unsafe {
            SetDisplayConfig(
                self.paths.len() as u32,
                self.paths.as_ptr(),
                self.modes.len() as u32,
                self.modes.as_ptr(),
                flags | SDC_USE_SUPPLIED_DISPLAY_CONFIG,
            )
        };
        check_status(status, action)
    }
}

type Endpoint = (i32, u32, u32);

fn endpoint(adapter: LUID, id: u32) -> Endpoint {
    (adapter.HighPart, adapter.LowPart, id)
}

fn route(path: &DISPLAYCONFIG_PATH_INFO) -> (Endpoint, Endpoint) {
    (
        endpoint(path.sourceInfo.adapterId, path.sourceInfo.id),
        endpoint(path.targetInfo.adapterId, path.targetInfo.id),
    )
}

fn source_name(path: &DISPLAYCONFIG_PATH_INFO) -> Result<String, String> {
    let mut name = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
            size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
            adapterId: path.sourceInfo.adapterId,
            id: path.sourceInfo.id,
        },
        ..Default::default()
    };
    let status = unsafe { DisplayConfigGetDeviceInfo(&mut name.header) };
    check_status(status, "identify an active display")?;
    let end = name
        .viewGdiDeviceName
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(name.viewGdiDeviceName.len());
    Ok(String::from_utf16_lossy(&name.viewGdiDeviceName[..end]))
}

fn target_identity(path: &DISPLAYCONFIG_PATH_INFO) -> Option<String> {
    let mut target = DISPLAYCONFIG_TARGET_DEVICE_NAME {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
            size: size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
            adapterId: path.targetInfo.adapterId,
            id: path.targetInfo.id,
        },
        ..Default::default()
    };
    if unsafe { DisplayConfigGetDeviceInfo(&mut target.header) } != ERROR_SUCCESS as i32 {
        return None;
    }
    let end = target
        .monitorDevicePath
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(target.monitorDevicePath.len());
    (end != 0)
        .then(|| String::from_utf16_lossy(&target.monitorDevicePath[..end]).to_ascii_uppercase())
}

fn check_status(status: i32, action: &str) -> Result<(), String> {
    if status == ERROR_SUCCESS as i32 {
        Ok(())
    } else {
        Err(format!(
            "Windows could not {action}. {}",
            io::Error::from_raw_os_error(status)
        ))
    }
}

fn exchange_positions(
    modes: &mut [(usize, DISPLAYCONFIG_SOURCE_MODE)],
    first: usize,
    second: usize,
) -> Result<(), String> {
    let mut primary = modes
        .iter()
        .enumerate()
        .filter(|(_, (_, mode))| mode.position.x == 0 && mode.position.y == 0);
    let Some((primary_index, _)) = primary.next() else {
        return Err("Windows did not identify a primary display at the desktop origin.".into());
    };
    if primary.next().is_some() {
        return Err("Duplicated displays cannot be swapped. Extend the displays in Windows Display settings first.".into());
    }

    let first_position = modes[first].1.position;
    modes[first].1.position = modes[second].1.position;
    modes[second].1.position = first_position;
    let origin = modes[primary_index].1.position;
    for (_, mode) in &mut *modes {
        let x = mode.position.x.checked_sub(origin.x);
        let y = mode.position.y.checked_sub(origin.y);
        let (Some(x), Some(y)) = (x, y) else {
            return Err(
                "The swapped desktop positions are outside the range Windows supports.".into(),
            );
        };
        mode.position = POINTL { x, y };
    }

    let rects: Vec<_> = modes
        .iter()
        .map(|(_, mode)| {
            let left = i64::from(mode.position.x);
            let top = i64::from(mode.position.y);
            (
                left,
                top,
                left + i64::from(mode.width),
                top + i64::from(mode.height),
            )
        })
        .collect();
    let mut connected = vec![false; rects.len()];
    connected[primary_index] = true;
    let mut pending = vec![primary_index];
    while let Some(index) = pending.pop() {
        let (left, top, right, bottom) = rects[index];
        for (other, &(other_left, other_top, other_right, other_bottom)) in rects.iter().enumerate()
        {
            if other == index {
                continue;
            }
            let shared_width = right.min(other_right) - left.max(other_left);
            let shared_height = bottom.min(other_bottom) - top.max(other_top);
            if shared_width > 0 && shared_height > 0 {
                return Err("Swapping these positions would overlap displays. Arrange them in Windows Display settings.".into());
            }
            let touches_edge = (shared_width == 0 && shared_height > 0)
                || (shared_width > 0 && shared_height == 0);
            if touches_edge && !connected[other] {
                connected[other] = true;
                pending.push(other);
            }
        }
    }
    if !connected.into_iter().all(|connected| connected) {
        return Err("Swapping these positions would leave a gap between displays. Arrange them in Windows Display settings.".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swapping_the_outer_displays_preserves_the_physical_primary() {
        let mut modes = [
            display(0, -3840, 67, 1920),
            display(1, -1920, 67, 1920),
            display(2, 0, 0, 1920),
        ];
        exchange_positions(&mut modes, 0, 2).unwrap();
        assert_eq!(
            modes.map(|(_, mode)| (mode.position.x, mode.position.y)),
            [(3840, -67), (1920, 0), (0, 0)]
        );
        exchange_positions(&mut modes, 0, 2).unwrap();
        assert_eq!(
            modes.map(|(_, mode)| (mode.position.x, mode.position.y)),
            [(-3840, 67), (-1920, 67), (0, 0)]
        );
    }

    #[test]
    fn rejects_swaps_that_would_overlap_or_disconnect_unequal_displays() {
        let mut overlapping = [display(0, 0, 0, 1280), display(1, 1280, 0, 1920)];
        assert!(
            exchange_positions(&mut overlapping, 0, 1)
                .unwrap_err()
                .contains("overlap")
        );

        let mut disconnected = [display(0, 0, 0, 1920), display(1, 1920, 0, 1280)];
        assert!(
            exchange_positions(&mut disconnected, 0, 1)
                .unwrap_err()
                .contains("gap")
        );
    }

    fn display(index: usize, x: i32, y: i32, width: u32) -> (usize, DISPLAYCONFIG_SOURCE_MODE) {
        (
            index,
            DISPLAYCONFIG_SOURCE_MODE {
                width,
                height: 1080,
                position: POINTL { x, y },
                ..Default::default()
            },
        )
    }
}
