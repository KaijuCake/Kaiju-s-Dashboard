use std::{io, mem::size_of, ptr::null_mut};

use windows_sys::Win32::{
    Devices::Display::{
        DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_HEADER,
        DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE, DISPLAYCONFIG_PATH_INFO,
        DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_SOURCE_MODE, DisplayConfigGetDeviceInfo,
        GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig, SDC_APPLY,
        SDC_SAVE_TO_DATABASE, SDC_USE_SUPPLIED_DISPLAY_CONFIG, SDC_VALIDATE, SetDisplayConfig,
    },
    Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, LUID, POINTL},
};

pub struct Layout {
    original: Snapshot,
    trial: Snapshot,
}

impl Layout {
    pub fn restore(&self) -> Result<(), String> {
        let mut current = Snapshot::capture()?;
        if current.matches(&self.original)? {
            return Ok(());
        }
        if !current.matches(&self.trial)? {
            return Err("The display arrangement changed during the trial. Open Windows Display settings to review it.".into());
        }
        // Restore the positions using the current mode tables so unrelated target
        // settings, such as a refresh rate changed during the trial, survive.
        for original_path in &self.original.paths {
            let path = current
                .paths
                .iter()
                .find(|path| route(path) == route(original_path));
            let path = path.ok_or("An original display is no longer active.")?;
            let (index, mut mode) = current.source(path)?;
            mode.position = self.original.source(original_path)?.1.position;
            current.modes[index].Anonymous.sourceMode = mode;
        }
        current.set(SDC_VALIDATE, "validate the original display positions")?;
        current.set(SDC_APPLY, "restore the display arrangement")
    }

    pub fn save_trial(&self) -> Result<(), String> {
        let current = Snapshot::capture()?;
        if !current.matches(&self.trial)? {
            return Err("The display arrangement changed during the trial. Open Windows Display settings to review it.".into());
        }
        current.set(
            SDC_APPLY | SDC_SAVE_TO_DATABASE,
            "save the display arrangement",
        )
    }
}

pub fn swap(first: &str, second: &str) -> Result<Layout, String> {
    if first.eq_ignore_ascii_case(second) {
        return Err("Choose two different displays.".into());
    }

    let original = Snapshot::capture()?;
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
    trial.set(SDC_VALIDATE, "validate the swapped positions")?;
    trial.set(SDC_APPLY, "swap the display positions")?;
    Ok(Layout { original, trial })
}

#[derive(Clone)]
struct Snapshot {
    paths: Vec<DISPLAYCONFIG_PATH_INFO>,
    modes: Vec<DISPLAYCONFIG_MODE_INFO>,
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
            return Ok(Self { paths, modes });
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

    fn matches(&self, other: &Self) -> Result<bool, String> {
        if self.paths.len() != other.paths.len() {
            return Ok(false);
        }
        for path in &self.paths {
            let Some(other_path) = other.paths.iter().find(|item| route(item) == route(path))
            else {
                return Ok(false);
            };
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
