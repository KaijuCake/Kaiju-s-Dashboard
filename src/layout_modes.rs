//! Display mode previews use the same CCD transaction as the arrangement
//! editor. The GDI mode list is a driver/monitor-filtered list, not a guessed
//! set of sizes or refresh rates.
use super::*;
use windows_sys::Win32::{
    Devices::Display::{
        DISPLAYCONFIG_MODE_INFO_TYPE_TARGET, DISPLAYCONFIG_RATIONAL,
        DISPLAYCONFIG_ROTATION_IDENTITY, DISPLAYCONFIG_ROTATION_ROTATE90,
        DISPLAYCONFIG_ROTATION_ROTATE180, DISPLAYCONFIG_ROTATION_ROTATE270,
        DISPLAYCONFIG_SCANLINE_ORDERING_PROGRESSIVE, DISPLAYCONFIG_TARGET_MODE,
    },
    Graphics::Gdi::{
        DEVMODEW, DISPLAYCONFIG_PATH_MODE_IDX_INVALID, DM_BITSPERPEL, DM_DISPLAYFLAGS,
        DM_DISPLAYFREQUENCY, DM_DISPLAYORIENTATION, DM_INTERLACED, DM_PELSHEIGHT, DM_PELSWIDTH,
        EDS_ROTATEDMODE, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsExW,
    },
};

/// Width/height are the oriented desktop dimensions. Rotation is clockwise
/// from the natural display orientation (matching CCD), not DEVMODE's
/// counter-clockwise enum. Refresh is Windows' nominal whole-Hz GDI label.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct DisplayMode {
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub rotation: u32,
}

#[derive(Clone, Debug)]
pub struct DisplayModes {
    pub current: DisplayMode,
    pub available: Vec<DisplayMode>,
}

type Route = (Endpoint, Endpoint);

#[derive(Clone)]
pub(super) struct ModeChange {
    selected: Route,
    requested: DisplayMode,
    /// An unchanged nominal rate must retain the original exact physical
    /// refresh rational (for example 60000/1001, not merely label "59 Hz").
    required_rate: Option<DISPLAYCONFIG_RATIONAL>,
    /// A captured, verified trial includes the actual complete signal timing
    /// table. A predicted trial (transient query failure) has a missing target
    /// mode and must be checked against the requested GDI mode before saving.
    verified: bool,
}

fn ccd_rotation(rotation: u32) -> Option<i32> {
    match rotation {
        0 => Some(DISPLAYCONFIG_ROTATION_IDENTITY),
        90 => Some(DISPLAYCONFIG_ROTATION_ROTATE90),
        180 => Some(DISPLAYCONFIG_ROTATION_ROTATE180),
        270 => Some(DISPLAYCONFIG_ROTATION_ROTATE270),
        _ => None,
    }
}

fn decode_mode(mode: &DEVMODEW) -> Option<DisplayMode> {
    let needed = DM_BITSPERPEL | DM_DISPLAYFREQUENCY | DM_PELSWIDTH | DM_PELSHEIGHT;
    if mode.dmFields & needed != needed
        || mode.dmBitsPerPel != 32
        || mode.dmPelsWidth == 0
        || mode.dmPelsHeight == 0
        || mode.dmDisplayFrequency <= 1
        || (mode.dmFields & DM_DISPLAYFLAGS != 0
            && unsafe { mode.Anonymous2.dmDisplayFlags } & DM_INTERLACED != 0)
    {
        return None;
    }
    let orientation = if mode.dmFields & DM_DISPLAYORIENTATION != 0 {
        unsafe { mode.Anonymous1.Anonymous2.dmDisplayOrientation }
    } else {
        0
    };
    if orientation > 3 {
        return None;
    }
    Some(DisplayMode {
        width: mode.dmPelsWidth,
        height: mode.dmPelsHeight,
        refresh_hz: mode.dmDisplayFrequency,
        rotation: (360 - orientation * 90) % 360,
    })
}

fn gdi_mode(device: &[u16], index: u32, flags: u32) -> Option<DEVMODEW> {
    let mut mode = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    let ok = unsafe { EnumDisplaySettingsExW(device.as_ptr(), index, &mut mode, flags) };
    (ok != 0).then_some(mode)
}

fn current_mode(
    snapshot: &Snapshot,
    path: &DISPLAYCONFIG_PATH_INFO,
) -> Result<DisplayMode, String> {
    let device: Vec<u16> = source_name(path)?.encode_utf16().chain([0]).collect();
    let current = gdi_mode(&device, ENUM_CURRENT_SETTINGS, 0)
        .as_ref()
        .and_then(decode_mode)
        .ok_or("Windows did not report a supported current display mode.")?;
    let (_, source) = snapshot.source(path)?;
    if (current.width, current.height) != (source.width, source.height)
        || ccd_rotation(current.rotation) != Some(path.targetInfo.rotation)
    {
        return Err(
            "Windows reported inconsistent display modes. Refresh displays and try again.".into(),
        );
    }
    Ok(current)
}

fn enumerated_modes(
    snapshot: &Snapshot,
    path: &DISPLAYCONFIG_PATH_INFO,
) -> Result<DisplayModes, String> {
    // Refuse modes for a disconnected path even if Windows momentarily keeps
    // its active flag set during hotplug.
    if path.targetInfo.targetAvailable == 0 {
        return Err("The selected display is no longer available.".into());
    }
    let current = current_mode(snapshot, path)?;
    let device: Vec<u16> = source_name(path)?.encode_utf16().chain([0]).collect();
    let mut available = Vec::new();
    // Calling index zero begins a fresh enumeration. EDS_ROTATEDMODE asks
    // for explicitly reported orientations, not the unfiltered RAWMODE list.
    for i in 0..8192 {
        match gdi_mode(&device, i, EDS_ROTATEDMODE) {
            Some(mode) => {
                if let Some(mode) = decode_mode(&mode) {
                    available.push(mode);
                }
            }
            None => break,
        }
        if i == 8191 {
            return Err("Windows returned an unusually large display mode list. Use Windows Display settings.".into());
        }
    }
    available.sort_unstable();
    available.dedup();
    if available.is_empty() {
        return Err("Windows did not report selectable display modes for this monitor.".into());
    }
    Ok(DisplayModes { current, available })
}

fn selected_index(tiles: &[DisplayTile], device_name: &str) -> Result<usize, String> {
    tiles
        .iter()
        .position(|tile| tile.device_name.eq_ignore_ascii_case(device_name))
        .ok_or_else(|| "The selected display is no longer active. Refresh displays.".into())
}

pub fn display_modes(expected: &[DisplayTile], device_name: &str) -> Result<DisplayModes, String> {
    let snapshot = Snapshot::capture()?;
    let tiles = snapshot.tiles()?;
    geometry::check_expected(&tiles, expected)?;
    let selected = selected_index(&tiles, device_name)?;
    let list = enumerated_modes(&snapshot, &snapshot.paths[selected])?;
    if !Snapshot::capture()?.matches_full(&snapshot)? {
        return Err(
            "Windows changed display modes during enumeration. Refresh and try again.".into(),
        );
    }
    Ok(list)
}

pub fn preview_mode(
    expected: &[DisplayTile],
    device_name: &str,
    original_mode: DisplayMode,
    requested: DisplayMode,
) -> Result<Layout, String> {
    let original = Snapshot::capture()?;
    let tiles = original.tiles()?;
    geometry::check_expected(&tiles, expected)?;
    let selected = selected_index(&tiles, device_name)?;
    let modes = enumerated_modes(&original, &original.paths[selected])?;
    if modes.current != original_mode {
        return Err(
            "The display mode changed since it was loaded. Refresh modes and try again.".into(),
        );
    }
    if original_mode == requested {
        return Err("The display is already in that mode.".into());
    }
    if !modes.available.contains(&requested) {
        return Err("The monitor did not report this display mode as supported.".into());
    }
    let positions = geometry::resize_display(&tiles, selected, requested.width, requested.height)?;
    let mut trial = original.clone();
    for (index, (path, position)) in original.paths.iter().zip(positions).enumerate() {
        let (mode_index, mut mode) = original.source(path)?;
        mode.position = POINTL {
            x: position.x,
            y: position.y,
        };
        if index == selected {
            mode.width = requested.width;
            mode.height = requested.height;
        }
        trial.modes[mode_index].Anonymous.sourceMode = mode;
    }
    // The target signal (including detailed timings) must be chosen by
    // Windows best-mode logic. Keep every other supplied target/source mode
    // intact and do NOT ask for SDC_ALLOW_CHANGES.
    trial.omit_target_mode(selected)?;
    let target = &mut trial.paths[selected].targetInfo;
    target.rotation = ccd_rotation(requested.rotation).ok_or("Unsupported rotation.")?;
    let required_rate = if requested.refresh_hz == original_mode.refresh_hz {
        let (_, original_target) = original.target(&original.paths[selected])?;
        let rate = original_target.targetVideoSignalInfo.vSyncFreq;
        if rate.Numerator == 0 || rate.Denominator == 0 {
            return Err("Windows did not report an exact current refresh rate. Use Windows Display settings.".into());
        }
        target.refreshRate = rate;
        Some(rate)
    } else {
        target.refreshRate = DISPLAYCONFIG_RATIONAL {
            Numerator: requested.refresh_hz,
            Denominator: 1,
        };
        None
    };
    // GDI provides nominal integer Hz. A fractional-only rate may not accept
    // this exact request; validation then rejects it. For unchanged refresh
    // requests use the original CCD rational, not a rounded GDI value.
    target.scanLineOrdering = DISPLAYCONFIG_SCANLINE_ORDERING_PROGRESSIVE;
    let selected_route = route(&original.paths[selected]);
    let mut change = ModeChange {
        selected: selected_route,
        requested,
        required_rate,
        verified: false,
    };
    trial.set(SDC_VALIDATE, "validate the selected display mode")?;
    if !Snapshot::capture()?.matches_full(&original)? {
        return Err(
            "Windows changed display modes during validation. Refresh and try again.".into(),
        );
    }
    let applied = trial.set(SDC_APPLY, "preview the selected display mode");
    match Snapshot::capture() {
        Ok(observed) => {
            if applied.is_ok() && change.matches_trial(&observed, &trial).unwrap_or(false) {
                change.verified = true;
                return Ok(Layout {
                    original,
                    trial: observed,
                    mode: Some(change),
                    apply_error: None,
                });
            }
            if observed.matches_full(&original).unwrap_or(false) {
                return Err(applied.err().unwrap_or_else(|| {
                    "Windows did not change the display mode. Nothing was saved.".into()
                }));
            }
            // The native driver may apply slightly different timing or
            // geometry. If the same physical routes remain and only the
            // intended target + predicted/original positions changed, undo
            // immediately. Never overwrite a hotplug or unrelated resize.
            // First verify attribution without writing. Only a failed
            // repair of an attributable change warrants a delayed retry.
            // Verify again in restore_known before the native write.
            if let Err(error) = change.check_restore(&observed, &original, &trial, true) {
                return Err(format!(
                    "Windows applied an unexpected display mode. Nothing was saved. {error}"
                ));
            }
            match change.restore_known(observed.clone(), &original, &trial, true) {
                Ok(()) => Err(
                    "Windows applied a different display mode. The previous mode was restored."
                        .into(),
                ),
                Err(error) => {
                    // Relaxed correction is allowed only on immediate capture.
                    // Retry later against the full observed anchor if possible,
                    // never by accepting arbitrary changes to the selected
                    // target. An incomplete capture uses the narrower original
                    // or requested-mode guard instead.
                    let retry_anchor = if observed.matches_full(&observed).unwrap_or(false) {
                        change.verified = true;
                        observed
                    } else {
                        trial
                    };
                    Ok(Layout {
                        original,
                        trial: retry_anchor,
                        mode: Some(change),
                        apply_error: Some(format!(
                            "Windows applied an unexpected display mode. Immediate rollback failed. {error}"
                        )),
                    })
                }
            }
        }
        // Transient query failure must not cancel the worker's rollback timer.
        Err(_) => Ok(Layout {
            original,
            trial,
            mode: Some(change),
            apply_error: applied.err(),
        }),
    }
}

impl ModeChange {
    pub(super) fn promote_observation(
        &mut self,
        current: &Snapshot,
        trial: &mut Snapshot,
    ) -> Result<(), String> {
        // Caller has already matched the requested preview and confirmed
        // its tiles. A verified capture owns the real target signal entry.
        if !self.verified {
            if !current.matches_full(current)? {
                return Err(
                    "Windows did not report complete preview timings. The preview cannot be kept."
                        .into(),
                );
            }
            self.verified = true;
            *trial = current.clone();
        }
        Ok(())
    }

    fn matches_required_rate(
        &self,
        current: &Snapshot,
        path: &DISPLAYCONFIG_PATH_INFO,
    ) -> Result<bool, String> {
        let Some(rate) = self.required_rate else {
            return Ok(true);
        };
        let (_, target) = current.target(path)?;
        Ok(same_rate(rate, target.targetVideoSignalInfo.vSyncFreq))
    }

    pub(super) fn matches_trial(
        &self,
        current: &Snapshot,
        trial: &Snapshot,
    ) -> Result<bool, String> {
        if !current.matches(trial)? {
            return Ok(false);
        }
        let current_path = current.find_route(self.selected)?;
        let trial_path = trial.find_route(self.selected)?;
        // Always require the actual physical signal entry, even if the
        // requested refresh changed and no original fractional rate is pinned.
        // A nominal GDI label alone cannot establish a verified rollback anchor.
        current.target(current_path)?;
        if current_mode(current, current_path)? != self.requested {
            return Ok(false);
        }
        if !self.matches_required_rate(current, current_path)? {
            return Ok(false);
        }
        // For a verified trial we guard the selected timing exactly (including
        // numerator/denominator). Other monitors may change their refresh while
        // the dialog is open; saving the freshly captured configuration does
        // not overwrite those changes.
        if self.verified {
            return current.target_matches(current_path, trial, trial_path);
        }
        // The selected target can be supplied by Windows best-mode logic, but
        // all other target timings must match the predicted candidate exactly.
        for path in &current.paths {
            if route(path) != self.selected
                && !current.target_matches(path, trial, trial.find_route(route(path))?)?
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Restore only the modified source dimensions, positions and selected
    /// target, using current modes for unchanged displays. A concurrent
    /// topology or resolution change makes rollback unsafe.
    pub(super) fn restore(
        &self,
        current: Snapshot,
        original: &Snapshot,
        trial: &Snapshot,
    ) -> Result<(), String> {
        self.restore_known(current, original, trial, false)
    }

    // Returns true if already restored, false if restoring this observation
    // is safe, and Err for unrelated/unverifiable observations.
    fn check_restore(
        &self,
        current: &Snapshot,
        original: &Snapshot,
        trial: &Snapshot,
        immediate_driver_correction: bool,
    ) -> Result<bool, String> {
        if current.matches(original)?
            && current.target_matches(
                current.find_route(self.selected)?,
                original,
                original.find_route(self.selected)?,
            )?
        {
            return Ok(true);
        }
        if !current.same_routes(original) || !current.same_routes(trial) {
            return Err("The connected displays changed. Review Windows Display settings; the dashboard will not overwrite an unrelated topology.".into());
        }
        for path in &current.paths {
            // Preserve immediate-driver correction policy: the selected
            // source may not yet have a readable mode table. All unrelated
            // routes still have to prove original signal + known positions.
            if route(path) == self.selected && immediate_driver_correction && !self.verified {
                continue;
            }
            let before = original.find_route(route(path))?;
            let predicted = trial.find_route(route(path))?;
            let (_, source) = current.source(path)?;
            let (_, old) = original.source(before)?;
            let (_, proposed) = trial.source(predicted)?;
            let at_known_position = [old.position, proposed.position]
                .iter()
                .any(|p| (p.x, p.y) == (source.position.x, source.position.y));

            if route(path) == self.selected {
                // Every delayed retry needs actual known evidence.
                let original_signal = (source.width, source.height, source.pixelFormat)
                    == (old.width, old.height, old.pixelFormat)
                    && current.target_matches(path, original, before)?;
                let requested_signal = if original_signal {
                    // A partial restore may already have recovered the exact
                    // old selected signal while another position remains at
                    // the verified preview. No GDI requery is needed here.
                    false
                } else if (source.width, source.height, source.pixelFormat)
                    != (proposed.width, proposed.height, proposed.pixelFormat)
                {
                    false
                } else if self.verified {
                    current.target_matches(path, trial, predicted)?
                } else {
                    // With no observed anchor, do not treat an arbitrary
                    // timing of the same nominal GDI rate as our mode.
                    let (_, target) = current.target(path)?;
                    path.targetInfo.rotation == predicted.targetInfo.rotation
                        && path.targetInfo.outputTechnology == predicted.targetInfo.outputTechnology
                        && self.matches_required_rate(current, path)?
                        && same_rate(
                            target.targetVideoSignalInfo.vSyncFreq,
                            predicted.targetInfo.refreshRate,
                        )
                        && current_mode(current, path)? == self.requested
                };
                if !at_known_position || !(original_signal || requested_signal) {
                    return Err("The selected display changed during preview. Review Windows Display settings.".into());
                }
            } else if !at_known_position
                || (source.width, source.height, source.pixelFormat)
                    != (old.width, old.height, old.pixelFormat)
                || path.targetInfo.rotation != before.targetInfo.rotation
                || path.targetInfo.outputTechnology != before.targetInfo.outputTechnology
            {
                return Err(
                    "An unrelated display changed during preview. Review Windows Display settings."
                        .into(),
                );
            }
        }
        Ok(false)
    }

    fn restore_known(
        &self,
        current: Snapshot,
        original: &Snapshot,
        trial: &Snapshot,
        immediate_driver_correction: bool,
    ) -> Result<(), String> {
        if self.check_restore(&current, original, trial, immediate_driver_correction)? {
            return Ok(());
        }
        let mut restore = current.clone();
        for path in &current.paths {
            let original_path = original.find_route(route(path))?;
            let (index, mut source) = current.source(path)?;
            let (_, previous) = original.source(original_path)?;
            source.position = previous.position;
            if route(path) == self.selected {
                source = previous;
            }
            restore.modes[index].Anonymous.sourceMode = source;
        }
        let before = original.find_route(self.selected)?;
        let path_index = restore
            .paths
            .iter()
            .position(|p| route(p) == self.selected)
            .ok_or("The selected display is no longer active.")?;
        let (target_index, _) = current.target(current.find_route(self.selected)?)?;
        let (_, original_target) = original.target(before)?;
        // Keep table indices belonging to this fresh capture; replace the
        // selected target's exact full timing and path settings.
        restore.modes[target_index].Anonymous.targetMode = original_target;
        let mut target_info = before.targetInfo;
        target_info.Anonymous.modeInfoIdx = target_index as u32;
        restore.paths[path_index].targetInfo = target_info;
        restore.set(SDC_VALIDATE, "validate the previous display mode")?;
        if !Snapshot::capture()?.matches_full(&current)? {
            return Err("Display modes changed during rollback validation. Review Windows Display settings.".into());
        }
        restore.set(SDC_APPLY, "restore the previous display mode")?;
        if !Snapshot::capture()?.matches_full(&restore)? {
            return Err("Windows did not restore the complete previous display mode. Review Windows Display settings.".into());
        }
        Ok(())
    }
}

fn same_rate(a: DISPLAYCONFIG_RATIONAL, b: DISPLAYCONFIG_RATIONAL) -> bool {
    if a.Denominator == 0 || b.Denominator == 0 {
        return (a.Numerator, a.Denominator) == (b.Numerator, b.Denominator);
    }
    u64::from(a.Numerator) * u64::from(b.Denominator)
        == u64::from(b.Numerator) * u64::from(a.Denominator)
}

impl Snapshot {
    fn find_route(&self, selected: Route) -> Result<&DISPLAYCONFIG_PATH_INFO, String> {
        self.paths
            .iter()
            .find(|path| route(path) == selected)
            .ok_or_else(|| "A display is no longer active.".into())
    }

    // A rollback or confirmation must compare a bijective physical route
    // set. Repeated source/target endpoints, missing identities and clones
    // are not safe layouts, even if every duplicate matches one old route.
    fn has_independent_routes(&self) -> bool {
        if self.paths.is_empty() || self.paths.len() != self.targets.len() {
            return false;
        }
        self.paths.iter().enumerate().all(|(i, path)| {
            let Some(identity) = self.targets[i].as_deref().filter(|id| !id.is_empty()) else {
                return false;
            };
            let (source, target) = route(path);
            path.targetInfo.targetAvailable != 0
                && self.paths[..i].iter().all(|previous| {
                    let (other_source, other_target) = route(previous);
                    source != other_source && target != other_target
                })
                && !self.targets[..i]
                    .iter()
                    .any(|previous| previous.as_deref() == Some(identity))
        })
    }

    pub(super) fn same_routes(&self, other: &Self) -> bool {
        self.paths.len() == other.paths.len()
            && self.has_independent_routes()
            && other.has_independent_routes()
            && self.paths.iter().enumerate().all(|(i, path)| {
                other
                    .paths
                    .iter()
                    .enumerate()
                    .any(|(j, p)| route(p) == route(path) && self.targets[i] == other.targets[j])
            })
    }

    // Native SetDisplayConfig should be atomic, but if a driver reports a
    // partial application, only rollback when every observed position came
    // from our exact original or proposed layout. Unrelated rotations,
    // resolutions or timings are never overwritten.
    pub(super) fn positions_at_known_locations(
        &self,
        original: &Self,
        trial: &Self,
    ) -> Result<bool, String> {
        if !self.same_routes(original) || !self.same_routes(trial) {
            return Ok(false);
        }
        for path in &self.paths {
            let old_path = original.find_route(route(path))?;
            let trial_path = trial.find_route(route(path))?;
            let (_, source) = self.source(path)?;
            let (_, old) = original.source(old_path)?;
            let (_, proposed) = trial.source(trial_path)?;
            let is_known = [old.position, proposed.position]
                .iter()
                .any(|p| (p.x, p.y) == (source.position.x, source.position.y));
            if !is_known
                || (source.width, source.height, source.pixelFormat)
                    != (old.width, old.height, old.pixelFormat)
                || path.targetInfo.rotation != old_path.targetInfo.rotation
                || path.targetInfo.outputTechnology != old_path.targetInfo.outputTechnology
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn target(
        &self,
        path: &DISPLAYCONFIG_PATH_INFO,
    ) -> Result<(usize, DISPLAYCONFIG_TARGET_MODE), String> {
        let index = unsafe { path.targetInfo.Anonymous.modeInfoIdx } as usize;
        let mode = self
            .modes
            .get(index)
            .filter(|mode| {
                mode.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_TARGET
                    && endpoint(mode.adapterId, mode.id)
                        == endpoint(path.targetInfo.adapterId, path.targetInfo.id)
            })
            .ok_or(
                "Windows did not report the physical target timing. Use Windows Display settings.",
            )?;
        Ok((index, unsafe { mode.Anonymous.targetMode }))
    }

    fn omit_target_mode(&mut self, selected: usize) -> Result<(), String> {
        let (index, _) = self.target(&self.paths[selected])?;
        let index = index as u32;
        // There must be just one independent target (clones were rejected).
        self.modes.remove(index as usize);
        for (i, path) in self.paths.iter_mut().enumerate() {
            let source = unsafe { path.sourceInfo.Anonymous.modeInfoIdx };
            let target = unsafe { path.targetInfo.Anonymous.modeInfoIdx };
            if source == index || (target == index && i != selected) {
                return Err(
                    "Windows returned shared mode tables. Use Windows Display settings.".into(),
                );
            }
            if source > index && source != DISPLAYCONFIG_PATH_MODE_IDX_INVALID {
                path.sourceInfo.Anonymous.modeInfoIdx = source - 1;
            }
            if i == selected {
                path.targetInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
            } else if target > index && target != DISPLAYCONFIG_PATH_MODE_IDX_INVALID {
                path.targetInfo.Anonymous.modeInfoIdx = target - 1;
            }
        }
        Ok(())
    }

    fn target_matches(
        &self,
        a: &DISPLAYCONFIG_PATH_INFO,
        other: &Self,
        b: &DISPLAYCONFIG_PATH_INFO,
    ) -> Result<bool, String> {
        let (_, a_mode) = self.target(a)?;
        let (_, b_mode) = other.target(b)?;
        let (a_signal, b_signal) = (a_mode.targetVideoSignalInfo, b_mode.targetVideoSignalInfo);
        let (x, y) = (a.targetInfo, b.targetInfo);
        Ok(x.rotation == y.rotation
            && x.scaling == y.scaling
            && x.outputTechnology == y.outputTechnology
            && x.scanLineOrdering == y.scanLineOrdering
            && same_rate(x.refreshRate, y.refreshRate)
            && a_signal.pixelRate == b_signal.pixelRate
            && same_rate(a_signal.hSyncFreq, b_signal.hSyncFreq)
            && same_rate(a_signal.vSyncFreq, b_signal.vSyncFreq)
            && (a_signal.activeSize.cx, a_signal.activeSize.cy)
                == (b_signal.activeSize.cx, b_signal.activeSize.cy)
            && (a_signal.totalSize.cx, a_signal.totalSize.cy)
                == (b_signal.totalSize.cx, b_signal.totalSize.cy)
            && a_signal.scanLineOrdering == b_signal.scanLineOrdering
            && unsafe { a_signal.Anonymous.videoStandard == b_signal.Anonymous.videoStandard })
    }

    pub(super) fn matches_full(&self, other: &Self) -> Result<bool, String> {
        if !self.matches(other)? {
            return Ok(false);
        }
        for path in &self.paths {
            if !self.target_matches(path, other, other.find_route(route(path))?)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn driver_labels_are_clockwise_ccd_and_require_real_progressive_modes() {
        let mut mode = DEVMODEW {
            dmFields: DM_BITSPERPEL
                | DM_DISPLAYFREQUENCY
                | DM_PELSWIDTH
                | DM_PELSHEIGHT
                | DM_DISPLAYORIENTATION
                | DM_DISPLAYFLAGS,
            dmBitsPerPel: 32,
            dmDisplayFrequency: 144,
            dmPelsWidth: 1080,
            dmPelsHeight: 1920,
            ..Default::default()
        };
        mode.Anonymous1.Anonymous2.dmDisplayOrientation = 1;
        assert_eq!(
            decode_mode(&mode),
            Some(DisplayMode {
                width: 1080,
                height: 1920,
                refresh_hz: 144,
                rotation: 270
            })
        );
        mode.Anonymous2.dmDisplayFlags = DM_INTERLACED;
        assert!(decode_mode(&mode).is_none());
        mode.Anonymous2.dmDisplayFlags = 0;
        mode.dmDisplayFrequency = 1;
        assert!(decode_mode(&mode).is_none());
    }

    #[test]
    fn preserves_true_rational_timing_not_just_nominal_whole_hz() {
        let a = DISPLAYCONFIG_RATIONAL {
            Numerator: 60_000,
            Denominator: 1001,
        };
        let b = DISPLAYCONFIG_RATIONAL {
            Numerator: 120_000,
            Denominator: 2002,
        };
        let c = DISPLAYCONFIG_RATIONAL {
            Numerator: 60,
            Denominator: 1,
        };
        assert!(same_rate(a, b));
        assert!(!same_rate(a, c));
        assert!(!same_rate(
            c,
            DISPLAYCONFIG_RATIONAL {
                Numerator: 60,
                Denominator: 0
            }
        ));
    }

    fn example_snapshot() -> Snapshot {
        let source = DISPLAYCONFIG_SOURCE_MODE {
            width: 1920,
            height: 1080,
            position: POINTL { x: 0, y: 0 },
            ..Default::default()
        };
        let mut paths = Vec::new();
        let mut modes = Vec::new();
        let mut targets = Vec::new();
        for i in 0..2 {
            let adapter = LUID {
                HighPart: 0,
                LowPart: 100 + i,
            };
            let mut path = DISPLAYCONFIG_PATH_INFO::default();
            path.sourceInfo.adapterId = adapter;
            path.sourceInfo.id = i;
            path.sourceInfo.Anonymous.modeInfoIdx = i * 2;
            path.targetInfo.adapterId = adapter;
            path.targetInfo.id = i + 10;
            path.targetInfo.Anonymous.modeInfoIdx = i * 2 + 1;
            path.targetInfo.rotation = DISPLAYCONFIG_ROTATION_IDENTITY;
            path.targetInfo.targetAvailable = 1;
            path.targetInfo.refreshRate = DISPLAYCONFIG_RATIONAL {
                Numerator: 60_000,
                Denominator: 1001,
            };
            let mut src = DISPLAYCONFIG_MODE_INFO {
                adapterId: adapter,
                id: i,
                infoType: DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE,
                ..Default::default()
            };
            let mut source = source;
            source.position.x = i as i32 * 1920;
            src.Anonymous.sourceMode = source;
            let mut dest = DISPLAYCONFIG_MODE_INFO {
                adapterId: adapter,
                id: i + 10,
                infoType: DISPLAYCONFIG_MODE_INFO_TYPE_TARGET,
                ..Default::default()
            };
            let mut target = DISPLAYCONFIG_TARGET_MODE::default();
            target.targetVideoSignalInfo.vSyncFreq = path.targetInfo.refreshRate;
            dest.Anonymous.targetMode = target;
            paths.push(path);
            modes.push(src);
            modes.push(dest);
            targets.push(Some(format!("MONITOR-{i}")));
        }
        Snapshot {
            paths,
            modes,
            targets,
        }
    }

    #[test]
    fn duplicate_or_cloned_snapshot_never_matches_or_authorizes_rollback() {
        let original = example_snapshot();
        let mut reordered = original.clone();
        reordered.paths.swap(0, 1);
        reordered.targets.swap(0, 1);
        assert!(reordered.same_routes(&original));
        assert!(reordered.matches(&original).unwrap());
        assert!(reordered.matches_full(&original).unwrap());

        let mut duplicate = original.clone();
        duplicate.paths[1] = original.paths[0];
        duplicate.targets[1] = original.targets[0].clone();
        let mut cloned = original.clone();
        cloned.paths[1].sourceInfo = original.paths[0].sourceInfo;
        let mut duplicate_target = original.clone();
        duplicate_target.paths[1].targetInfo = original.paths[0].targetInfo;
        let mut duplicate_identity = original.clone();
        duplicate_identity.targets[1] = original.targets[0].clone();
        let mut disconnected = original.clone();
        disconnected.paths[1].targetInfo.targetAvailable = 0;
        let mut missing_identity = original.clone();
        missing_identity.targets.pop();
        let mut empty = original.clone();
        empty.paths.clear();
        empty.targets.clear();

        for invalid in [
            duplicate,
            cloned,
            duplicate_target,
            duplicate_identity,
            disconnected,
            missing_identity,
            empty,
        ] {
            assert!(!invalid.same_routes(&original));
            assert!(!original.same_routes(&invalid));
            assert!(!invalid.matches(&original).unwrap());
            assert!(!original.matches(&invalid).unwrap());
            assert!(
                !invalid
                    .positions_at_known_locations(&original, &original)
                    .unwrap()
            );
            assert!(!invalid.matches_full(&original).unwrap());
        }
    }

    #[test]
    fn removing_one_target_does_not_remove_other_mode_or_source_entries() {
        let original = example_snapshot();
        let mut trial = original.clone();
        trial.omit_target_mode(0).unwrap();
        assert_eq!(trial.modes.len(), 3);
        assert_eq!(
            unsafe { trial.paths[0].targetInfo.Anonymous.modeInfoIdx },
            DISPLAYCONFIG_PATH_MODE_IDX_INVALID
        );
        assert_eq!(trial.source(&trial.paths[1]).unwrap().0, 1);
        assert_eq!(trial.target(&trial.paths[1]).unwrap().0, 2);
        assert!(
            trial
                .target_matches(&trial.paths[1], &original, &original.paths[1])
                .unwrap()
        );
    }

    #[test]
    fn rollback_only_retry_is_bound_to_observed_mode_and_physical_routes() {
        let original = example_snapshot();
        let mut requested = original.clone();
        requested.modes[0].Anonymous.sourceMode.width = 1440;
        requested.modes[2].Anonymous.sourceMode.position.x = 1440;
        // Driver adjusted just the chosen mode, and placed the other display
        // at a known proposed position.
        let mut observed = requested.clone();
        observed.modes[0].Anonymous.sourceMode.width = 1400;
        let mut change = ModeChange {
            selected: route(&original.paths[0]),
            requested: DisplayMode {
                width: 1440,
                height: 1080,
                refresh_hz: 60,
                rotation: 0,
            },
            required_rate: None,
            verified: false,
        };
        assert_eq!(
            change.check_restore(&observed, &original, &requested, true),
            Ok(false)
        );

        // A transient immediate restore failure may be retried, but only
        // against this exact observed anchor, without arbitrary correction.
        change.verified = true;
        assert_eq!(
            change.check_restore(&observed, &original, &observed, false),
            Ok(false)
        );
        assert_eq!(
            change.check_restore(&original, &original, &observed, false),
            Ok(true)
        );
        // An immediate repair may have restored the selected signal
        // but left the other display at its previously verified position.
        // Exact old and exact observed signals with known positions are
        // attributable; a third timing/position must still be refused.
        let mut partial_restore = original.clone();
        partial_restore.modes[2].Anonymous.sourceMode.position.x = 1440;
        assert_eq!(
            change.check_restore(&partial_restore, &original, &observed, false),
            Ok(false)
        );
        let mut partial_other = observed.clone();
        partial_other.modes[2].Anonymous.sourceMode.position.x = 1920;
        assert_eq!(
            change.check_restore(&partial_other, &original, &observed, false),
            Ok(false)
        );
        let mut third_timing = observed.clone();
        third_timing.modes[1]
            .Anonymous
            .targetMode
            .targetVideoSignalInfo
            .vSyncFreq
            .Numerator = 60;
        third_timing.modes[1]
            .Anonymous
            .targetMode
            .targetVideoSignalInfo
            .vSyncFreq
            .Denominator = 1;
        assert!(
            change
                .check_restore(&third_timing, &original, &observed, false)
                .is_err()
        );
        let mut third_position = observed.clone();
        third_position.modes[2].Anonymous.sourceMode.position.x = 1600;
        assert!(
            change
                .check_restore(&third_position, &original, &observed, false)
                .is_err()
        );
        let mut external = observed.clone();
        external.modes[0].Anonymous.sourceMode.width = 1280;
        assert!(
            change
                .check_restore(&external, &original, &observed, false)
                .is_err()
        );
        let mut hotplug = observed.clone();
        hotplug.targets[1] = Some("REPLACEMENT-MONITOR".into());
        assert!(
            change
                .check_restore(&hotplug, &original, &observed, false)
                .is_err()
        );

        // Both UI verification/Keep paths reject before any native IO.
        let mut layout = Layout {
            original,
            trial: observed,
            mode: Some(change),
            apply_error: Some("Immediate rollback failed".into()),
        };
        assert!(
            layout
                .preview_map()
                .unwrap_err()
                .contains("Rollback is pending")
        );
        assert!(
            layout
                .save_trial(Instant::now(), &AtomicBool::new(false))
                .unwrap_err()
                .contains("cannot be saved")
        );
    }

    #[test]
    fn later_complete_capture_pins_exact_mode_and_fractional_rate() {
        let original = example_snapshot();
        let mut predicted = original.clone();
        predicted.omit_target_mode(0).unwrap();
        let mut change = ModeChange {
            selected: route(&original.paths[0]),
            requested: DisplayMode {
                width: 1920,
                height: 1080,
                refresh_hz: 60,
                rotation: 0,
            },
            required_rate: Some(DISPLAYCONFIG_RATIONAL {
                Numerator: 60_000,
                Denominator: 1001,
            }),
            verified: false,
        };
        let incomplete = predicted.clone();
        assert!(
            change
                .promote_observation(&incomplete, &mut predicted)
                .is_err()
        );
        assert!(!change.verified);
        change
            .promote_observation(&original, &mut predicted)
            .unwrap();
        assert!(change.verified);
        assert!(predicted.matches_full(&original).unwrap());
        assert!(
            change
                .matches_required_rate(&original, &original.paths[0])
                .unwrap()
        );
        let mut normalized_to_different_rate = original.clone();
        normalized_to_different_rate.modes[1]
            .Anonymous
            .targetMode
            .targetVideoSignalInfo
            .vSyncFreq
            .Numerator = 60;
        normalized_to_different_rate.modes[1]
            .Anonymous
            .targetMode
            .targetVideoSignalInfo
            .vSyncFreq
            .Denominator = 1;
        assert!(
            !change
                .matches_required_rate(
                    &normalized_to_different_rate,
                    &normalized_to_different_rate.paths[0]
                )
                .unwrap()
        );
        change
            .promote_observation(&normalized_to_different_rate, &mut predicted)
            .unwrap();
        assert!(
            predicted.matches_full(&original).unwrap(),
            "a verified anchor must never be replaced"
        );
    }

    #[test]
    fn unverified_rollback_rejects_a_different_fractional_rate_before_gdi_query() {
        let original = example_snapshot();
        let mut predicted = original.clone();
        predicted.modes[0].Anonymous.sourceMode.width = 1440;
        predicted.omit_target_mode(0).unwrap();
        let mut external = original.clone();
        external.modes[0].Anonymous.sourceMode.width = 1440;
        external.modes[1]
            .Anonymous
            .targetMode
            .targetVideoSignalInfo
            .vSyncFreq
            .Numerator = 60;
        external.modes[1]
            .Anonymous
            .targetMode
            .targetVideoSignalInfo
            .vSyncFreq
            .Denominator = 1;
        let change = ModeChange {
            selected: route(&original.paths[0]),
            requested: DisplayMode {
                width: 1440,
                height: 1080,
                refresh_hz: 60,
                rotation: 0,
            },
            required_rate: Some(DISPLAYCONFIG_RATIONAL {
                Numerator: 60_000,
                Denominator: 1001,
            }),
            verified: false,
        };
        // Different actual rate, same possible nominal 60 Hz label. The
        // exact rational check rejects without invoking Windows GDI.
        assert!(
            change
                .check_restore(&external, &original, &predicted, false)
                .is_err()
        );
    }

    #[test]
    fn failed_unverified_preview_cannot_be_persisted() {
        let original = example_snapshot();
        let trial = original.clone();
        let mut change = Layout {
            original,
            trial,
            mode: None,
            apply_error: Some("Mock driver apply error".into()),
        };
        // Keep and its UI enable gate must reject before hardware access.
        assert!(
            change
                .preview_map()
                .unwrap_err()
                .contains("Rollback is pending")
        );
        assert!(
            change
                .save_trial(Instant::now(), &AtomicBool::new(false))
                .unwrap_err()
                .contains("Mock driver apply error")
        );
    }

    #[test]
    fn arrangement_driver_error_still_requires_guarded_rollback() {
        use super::super::{ArrangementAfterApply, classify_arrangement_apply};
        let original = example_snapshot();
        let mut trial = original.clone();
        trial.modes[0].Anonymous.sourceMode.position.x = -1920;
        trial.modes[2].Anonymous.sourceMode.position.x = 0;
        let mut partial = original.clone();
        partial.modes[0].Anonymous.sourceMode.position.x = -1920;

        // Success may adopt only the complete requested layout. A driver
        // failure that did move one or both screens must still be undone.
        assert_eq!(
            classify_arrangement_apply(true, &original, &trial, &trial),
            ArrangementAfterApply::Adopt
        );
        assert_eq!(
            classify_arrangement_apply(false, &original, &trial, &trial),
            ArrangementAfterApply::Restore
        );
        assert_eq!(
            classify_arrangement_apply(false, &original, &trial, &partial),
            ArrangementAfterApply::Restore
        );
        assert_eq!(
            classify_arrangement_apply(true, &original, &trial, &partial),
            ArrangementAfterApply::Restore
        );
        assert_eq!(
            classify_arrangement_apply(false, &original, &trial, &original),
            ArrangementAfterApply::Unchanged
        );
        // Hotplug and unrelated edits must *not* be overwritten.
        let mut external = partial.clone();
        external.targets[1] = Some("REPLACEMENT-MONITOR".into());
        assert_eq!(
            classify_arrangement_apply(false, &original, &trial, &external),
            ArrangementAfterApply::Unrelated
        );
        let mut external_move = partial.clone();
        external_move.modes[2].Anonymous.sourceMode.position.x = 2500;
        assert_eq!(
            classify_arrangement_apply(false, &original, &trial, &external_move),
            ArrangementAfterApply::Unrelated
        );
        // If a capture cannot supply the desktop source, retain the guarded
        // preview for a later verification rather than losing rollback.
        let mut unverified = partial;
        unverified.paths[0].sourceInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
        assert_eq!(
            classify_arrangement_apply(false, &original, &trial, &unverified),
            ArrangementAfterApply::Unverified
        );
    }

    #[test]
    fn partial_position_apply_requires_same_identified_routes_and_timing() {
        let original = example_snapshot();
        let mut trial = original.clone();
        trial.modes[0].Anonymous.sourceMode.position.x = -1920;
        trial.modes[2].Anonymous.sourceMode.position.x = 0;
        let mut partial = original.clone();
        partial.modes[0].Anonymous.sourceMode.position.x = -1920;
        assert!(
            partial
                .positions_at_known_locations(&original, &trial)
                .unwrap()
        );
        partial.paths[1].targetInfo.refreshRate.Numerator = 144;
        assert!(
            partial
                .positions_at_known_locations(&original, &trial)
                .unwrap()
        );
        partial.paths[1].targetInfo.rotation = DISPLAYCONFIG_ROTATION_ROTATE90;
        assert!(
            !partial
                .positions_at_known_locations(&original, &trial)
                .unwrap()
        );
        partial = original.clone();
        partial.targets[1] = Some("REPLACEMENT-MONITOR".into());
        assert!(
            !partial
                .positions_at_known_locations(&original, &trial)
                .unwrap()
        );
    }
}
