//! Pure validation for Windows WMI panel control records. The display interface
//! path and WMI InstanceName use different separators and the latter may append
//! a numeric provider suffix. Never choose among ambiguous matching records.

pub(super) fn matches(device_path: &str, instance: &str) -> bool {
    let Some(interface) = device_path.strip_prefix(r"\\?\") else {
        return false;
    };
    let Some((pnp_path, _)) = interface.rsplit_once("#{") else {
        return false;
    };
    let instance_name = instance
        .rsplit_once('_')
        .filter(|(_, suffix)| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()))
        .map_or(instance, |(name, _)| name);
    pnp_path
        .replace('#', "\\")
        .eq_ignore_ascii_case(instance_name)
}

pub(super) fn unique_match<T>(
    device_path: &str,
    records: impl IntoIterator<Item = (String, T)>,
) -> Result<Option<(String, T)>, String> {
    let mut found = None;
    for (instance, value) in records {
        if !matches(device_path, &instance) {
            continue;
        }
        if found.is_some() {
            return Err("Windows reported ambiguous brightness records for this panel. Refresh before making another change.".into());
        }
        found = Some((instance, value));
    }
    Ok(found)
}

/// Microsoft documents CurrentBrightness as one of the Level entries.
/// A malformed/inconsistent table is unavailable for reading or writing.
pub(super) fn validated_current(levels: &[u8], current: u32) -> Result<u8, String> {
    if levels.is_empty()
        || levels.len() > 101
        || levels.iter().any(|&level| level > 100)
        || current > 100
        || !levels.contains(&(current as u8))
    {
        return Err(
            "Windows returned invalid or inconsistent brightness levels for this panel.".into(),
        );
    }
    Ok(current as u8)
}

pub(super) fn choose_level(levels: &[u8], current: u32, requested: u8) -> Result<u8, String> {
    validated_current(levels, current)?;
    if requested > 100 {
        return Err("Choose a brightness value from 0 to 100.".into());
    }
    levels
        .iter()
        .copied()
        .min_by_key(|&level| (level.abs_diff(requested), level))
        .ok_or_else(|| "Windows could not find a brightness level for this panel.".into())
}

/// A successful method result is not itself a CurrentBrightness observation.
/// Re-read only the same exact instance, with bounded settling for an
/// asynchronous provider. Never retry the write or accept another instance.
pub(super) fn confirm_brightness(
    device_path: &str,
    expected_instance: &str,
    requested: u8,
    mut read: impl FnMut() -> Result<Vec<(String, u32)>, String>,
    mut settle: impl FnMut(),
) -> Result<u8, String> {
    const READS: usize = 8;
    for attempt in 0..READS {
        if attempt > 0 {
            settle();
        }
        let Some((instance, current)) = unique_match(device_path, read()?)? else {
            return Err("The panel disconnected while confirming brightness.".into());
        };
        if !instance.eq_ignore_ascii_case(expected_instance) {
            return Err(
                "The panel brightness instance changed while confirming the request.".into(),
            );
        }
        if current > 100 {
            return Err("Windows returned an invalid brightness readback.".into());
        }
        if current == u32::from(requested) {
            return Ok(current as u8);
        }
    }
    Err("Windows accepted the panel brightness request but did not confirm its value. Refresh the display to check the actual setting.".into())
}
