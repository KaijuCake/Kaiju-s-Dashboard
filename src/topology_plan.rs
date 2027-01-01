//! Pure, fail-closed topology planning. A plan only expresses which enumerated
//! target/source routes should be active; the native caller must still validate
//! and preview the exact paths and retain a reversible physical snapshot.
use std::collections::{BTreeMap, BTreeSet, VecDeque};

const MAX_DEVICES: usize = 64;
const MAX_ROUTES: usize = 512;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct RouteId {
    pub adapter_high: i32,
    pub adapter_low: u32,
    pub id: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TopologyDevice {
    pub id: String,
    pub name: String,
    pub internal: bool,
    pub target: RouteId,
    pub active_source: Option<RouteId>,
    pub possible_sources: Vec<RouteId>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TopologyInventory {
    pub devices: Vec<TopologyDevice>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TopologyAction {
    Extend { target: String },
    Duplicate { target: String, from: String },
    Pause { target: String },
    PcOnly,
    ExternalOnly,
    ExtendAll,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TopologyPlan {
    /// Exactly the active targets, sorted by stable physical ID. Inactive
    /// targets are omitted. Clones intentionally share a source route.
    pub active: Vec<(String, RouteId)>,
}

fn validated(inventory: &TopologyInventory) -> Result<BTreeMap<&str, &TopologyDevice>, String> {
    if inventory.devices.is_empty() || inventory.devices.len() > MAX_DEVICES {
        return Err("Display topology has an unsupported device count; refresh displays.".into());
    }
    let mut devices = BTreeMap::new();
    let mut physical_ids = BTreeSet::new();
    let mut targets = BTreeSet::new();
    let mut route_count = 0usize;
    let mut active_count = 0;
    for device in &inventory.devices {
        if device.id.trim().is_empty()
            || !physical_ids.insert(device.id.to_ascii_lowercase())
            || !targets.insert(device.target)
        {
            return Err(
                "Display identities or target routes are ambiguous; refresh displays.".into(),
            );
        }
        route_count = route_count.saturating_add(device.possible_sources.len());
        if route_count > MAX_ROUTES {
            return Err("Display topology has too many candidate routes; refresh displays.".into());
        }
        let possible: BTreeSet<_> = device.possible_sources.iter().copied().collect();
        if possible.len() != device.possible_sources.len() {
            return Err("A display has ambiguous candidate routes; refresh displays.".into());
        }
        if let Some(active) = device.active_source {
            if !possible.contains(&active) {
                return Err(
                    "An active display route is no longer available; refresh displays.".into(),
                );
            }
            active_count += 1;
        }
        devices.insert(device.id.as_str(), device);
    }
    if active_count == 0 {
        return Err("No active display could be verified; refresh displays.".into());
    }
    Ok(devices)
}

fn lookup<'a>(
    devices: &BTreeMap<&'a str, &'a TopologyDevice>,
    id: &str,
) -> Result<&'a TopologyDevice, String> {
    devices
        .get(id)
        .copied()
        .ok_or_else(|| "The selected display is no longer available; refresh displays.".into())
}

fn available(device: &TopologyDevice) -> Vec<RouteId> {
    let mut routes = device.possible_sources.clone();
    routes.sort_unstable();
    if let Some(current) = device.active_source
        && let Some(index) = routes.iter().position(|&source| source == current)
    {
        routes.remove(index);
        routes.insert(0, current);
    }
    routes
}

/// A shortest augmenting path gives a complete matching when one exists; a
/// greedy first-free assignment can falsely reject a configuration. Search
/// breadth-first to prefer a free route, then the fewest displaced owners.
/// Each source is visited once per search, bounded by the validated inventory.
fn augment(
    target: usize,
    candidates: &[Vec<RouteId>],
    owners: &mut BTreeMap<RouteId, usize>,
) -> bool {
    let mut queue = VecDeque::from([target]);
    let mut requested_by = BTreeMap::new();
    let mut previously_owned = BTreeMap::new();
    while let Some(requester) = queue.pop_front() {
        for &source in &candidates[requester] {
            let std::collections::btree_map::Entry::Vacant(entry) = requested_by.entry(source)
            else {
                continue;
            };
            entry.insert(requester);
            if let Some(&owner) = owners.get(&source) {
                previously_owned.insert(owner, source);
                queue.push_back(owner);
            } else {
                // Walk the alternating path backward, replacing exactly
                // those assignments needed to free the original request.
                let mut assigned = source;
                loop {
                    let owner = requested_by[&assigned];
                    owners.insert(assigned, owner);
                    if let Some(&previous) = previously_owned.get(&owner) {
                        assigned = previous;
                    } else {
                        return true;
                    }
                }
            }
        }
    }
    false
}

fn extend_projection<'a>(
    selected: Vec<&'a TopologyDevice>,
) -> Result<BTreeMap<&'a str, RouteId>, String> {
    if selected.is_empty() {
        return Err("No connected displays match this projection mode.".into());
    }
    let candidates: Vec<_> = selected.iter().map(|device| available(device)).collect();
    let mut owners = BTreeMap::new();
    let mut matched = BTreeSet::new();
    // Keep one current owner of each source, deterministically for clones.
    for (target, device) in selected.iter().enumerate() {
        if let Some(source) = device.active_source
            && let std::collections::btree_map::Entry::Vacant(entry) = owners.entry(source)
        {
            entry.insert(target);
            matched.insert(target);
        }
    }
    for target in 0..selected.len() {
        if !matched.contains(&target) && !augment(target, &candidates, &mut owners) {
            return Err("These displays cannot all extend using the available routes.".into());
        }
    }
    Ok(owners
        .into_iter()
        .map(|(source, target)| (selected[target].id.as_str(), source))
        .collect())
}

pub fn plan(
    inventory: &TopologyInventory,
    action: &TopologyAction,
) -> Result<TopologyPlan, String> {
    let devices = validated(inventory)?;
    let mut active: BTreeMap<_, _> = devices
        .values()
        .filter_map(|device| {
            device
                .active_source
                .map(|source| (device.id.as_str(), source))
        })
        .collect();
    match action {
        TopologyAction::Extend { target } => {
            let device = lookup(&devices, target)?;
            // Do not reassign any other monitor to make this target fit.
            let occupied: BTreeSet<_> = active
                .iter()
                .filter_map(|(&id, &source)| (id != device.id).then_some(source))
                .collect();
            let source = available(device)
                .into_iter()
                .find(|source| !occupied.contains(source))
                .ok_or_else(|| {
                    "No unused extend route is available for the selected display.".to_string()
                })?;
            active.insert(device.id.as_str(), source);
        }
        TopologyAction::Duplicate { target, from } => {
            let device = lookup(&devices, target)?;
            let source_device = lookup(&devices, from)?;
            if device.id == source_device.id {
                return Err("Choose a different active display to duplicate.".into());
            }
            let source = source_device.active_source.ok_or_else(|| {
                "The display to duplicate is paused or no longer active.".to_string()
            })?;
            // Exact adapter + source ID, never a same-number route on a
            // different adapter without an enumerated path.
            if !device.possible_sources.contains(&source) {
                return Err(
                    "The selected displays do not have a compatible duplicate route.".into(),
                );
            }
            active.insert(device.id.as_str(), source);
        }
        TopologyAction::Pause { target } => {
            let device = lookup(&devices, target)?;
            active.remove(device.id.as_str());
        }
        TopologyAction::PcOnly => {
            active = extend_projection(devices.values().copied().filter(|d| d.internal).collect())?;
        }
        TopologyAction::ExternalOnly => {
            active =
                extend_projection(devices.values().copied().filter(|d| !d.internal).collect())?;
        }
        TopologyAction::ExtendAll => {
            active = extend_projection(devices.values().copied().collect())?;
        }
    }
    if active.is_empty() {
        return Err("The last active display cannot be paused.".into());
    }
    Ok(TopologyPlan {
        active: active
            .into_iter()
            .map(|(id, source)| (id.to_string(), source))
            .collect(),
    })
}
