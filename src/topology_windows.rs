//! Explicit Windows CCD topology previews. Never poll QDC_ALL_PATHS in
//! regular monitor refreshes: this expensive inventory is loaded on demand.
//! https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-querydisplayconfig
//! https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-setdisplayconfig
use crate::topology_plan::{
    self, RouteId, TopologyAction, TopologyDevice, TopologyInventory, TopologyPlan,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    mem::size_of,
    ptr::{null, null_mut},
    sync::atomic::AtomicBool,
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Devices::Display::*,
    Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, LUID, POINTL},
    Graphics::Gdi::{
        DISPLAYCONFIG_PATH_ACTIVE, DISPLAYCONFIG_PATH_MODE_IDX_INVALID,
        DISPLAYCONFIG_TARGET_FORCED_AVAILABILITY_BOOT,
        DISPLAYCONFIG_TARGET_FORCED_AVAILABILITY_PATH,
        DISPLAYCONFIG_TARGET_FORCED_AVAILABILITY_SYSTEM, DISPLAYCONFIG_TARGET_IS_HMD,
    },
};

#[path = "layout_confirmation.rs"]
mod confirmation;

const MAX_PATHS: usize = 4096;
const MAX_MODES: usize = 8192;
const MAX_TARGETS: usize = 64;
const MAX_AVAILABLE_ROUTES: usize = 512;
const UNSAFE_TARGET_FLAGS: u32 = DISPLAYCONFIG_TARGET_FORCED_AVAILABILITY_BOOT
    | DISPLAYCONFIG_TARGET_FORCED_AVAILABILITY_PATH
    | DISPLAYCONFIG_TARGET_FORCED_AVAILABILITY_SYSTEM
    | DISPLAYCONFIG_TARGET_IS_HMD;
const REVIEW: &str = "Review Windows Display settings before trying again.";

type Route = (RouteId, RouteId);

fn endpoint(adapter: LUID, id: u32) -> RouteId {
    RouteId {
        adapter_high: adapter.HighPart,
        adapter_low: adapter.LowPart,
        id,
    }
}
fn route(path: &DISPLAYCONFIG_PATH_INFO) -> Route {
    (
        endpoint(path.sourceInfo.adapterId, path.sourceInfo.id),
        endpoint(path.targetInfo.adapterId, path.targetInfo.id),
    )
}
fn active(path: &DISPLAYCONFIG_PATH_INFO) -> bool {
    path.flags & DISPLAYCONFIG_PATH_ACTIVE != 0
}
fn usable(path: &DISPLAYCONFIG_PATH_INFO) -> bool {
    path.targetInfo.targetAvailable != 0 && path.targetInfo.statusFlags & UNSAFE_TARGET_FLAGS == 0
}
fn status(result: i32, activity: &str) -> Result<(), String> {
    if result == ERROR_SUCCESS as i32 {
        Ok(())
    } else {
        Err(format!(
            "Windows could not {activity}: {}. {REVIEW}",
            io::Error::from_raw_os_error(result)
        ))
    }
}
fn wide_identity(value: &[u16]) -> Option<String> {
    let end = value.iter().position(|&v| v == 0)?;
    let s = String::from_utf16(&value[..end]).ok()?;
    (!s.trim().is_empty() && !s.chars().any(char::is_control)).then(|| s.to_ascii_uppercase())
}
#[derive(Clone, Debug)]
struct Identity {
    id: String,
    name: String,
    technology: i32,
    internal: bool,
}
impl PartialEq for Identity {
    fn eq(&self, other: &Self) -> bool {
        // A localized/renamed friendly caption is not a physical identity.
        self.id == other.id
            && self.technology == other.technology
            && self.internal == other.internal
    }
}
impl Eq for Identity {}
fn identify(path: &DISPLAYCONFIG_PATH_INFO) -> Result<Identity, String> {
    let mut target = DISPLAYCONFIG_TARGET_DEVICE_NAME {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
            size: size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
            adapterId: path.targetInfo.adapterId,
            id: path.targetInfo.id,
        },
        ..Default::default()
    };
    status(
        unsafe { DisplayConfigGetDeviceInfo(&mut target.header) },
        "identify a connected display",
    )?;
    let id = wide_identity(&target.monitorDevicePath)
        .ok_or("Windows did not provide a stable physical display identifier.")?;
    let technology = target.outputTechnology;
    // No forced, HMD, virtual or unknown output routes may participate.
    let internal = matches!(
        technology,
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL
            | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED
            | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED
            | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_LVDS
    );
    if !internal
        && !matches!(
            technology,
            DISPLAYCONFIG_OUTPUT_TECHNOLOGY_HDMI
                | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EXTERNAL
                | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_USB_TUNNEL
                | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DVI
                | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_HD15
                | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EXTERNAL
                | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_WIRED
                | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_SDI
                | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_MIRACAST
        )
    {
        return Err(format!(
            "Windows reported a virtual or unidentified connected target. {REVIEW}"
        ));
    }
    let raw = &target.monitorFriendlyDeviceName;
    let end = raw.iter().position(|&v| v == 0).unwrap_or(raw.len());
    let name: String = String::from_utf16_lossy(&raw[..end])
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    let name = if name.trim().is_empty() {
        if internal {
            "Built-in display"
        } else {
            "External display"
        }
        .into()
    } else {
        name
    };
    Ok(Identity {
        id,
        name,
        technology,
        internal,
    })
}
#[derive(Clone)]
struct Config {
    paths: Vec<DISPLAYCONFIG_PATH_INFO>,
    modes: Vec<DISPLAYCONFIG_MODE_INFO>,
}
impl Config {
    fn query(flags: u32) -> Result<Self, String> {
        for _ in 0..3 {
            let (mut pc, mut mc) = (0, 0);
            status(
                unsafe { GetDisplayConfigBufferSizes(flags, &mut pc, &mut mc) } as i32,
                "count display routes",
            )?;
            if pc == 0 || mc == 0 || pc as usize > MAX_PATHS || mc as usize > MAX_MODES {
                return Err(format!(
                    "Windows returned an incomplete or oversized route inventory. {REVIEW}"
                ));
            }
            let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); pc as usize];
            let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mc as usize];
            let result = unsafe {
                QueryDisplayConfig(
                    flags,
                    &mut pc,
                    paths.as_mut_ptr(),
                    &mut mc,
                    modes.as_mut_ptr(),
                    null_mut(),
                )
            };
            if result == ERROR_INSUFFICIENT_BUFFER {
                continue;
            }
            status(result as i32, "read display routes")?;
            if pc == 0 || mc == 0 || pc as usize > paths.len() || mc as usize > modes.len() {
                return Err("Windows returned inconsistent display route counts.".into());
            }
            paths.truncate(pc as usize);
            modes.truncate(mc as usize);
            return Ok(Self { paths, modes });
        }
        Err("Display routes kept changing. Refresh the topology list.".into())
    }
    fn source(&self, path: &DISPLAYCONFIG_PATH_INFO) -> Result<DISPLAYCONFIG_MODE_INFO, String> {
        let idx = unsafe { path.sourceInfo.Anonymous.modeInfoIdx } as usize;
        self.modes
            .get(idx)
            .filter(|m| {
                m.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE
                    && endpoint(m.adapterId, m.id) == route(path).0
            })
            .copied()
            .ok_or("Incomplete current desktop source mode.".into())
    }
    fn target(&self, path: &DISPLAYCONFIG_PATH_INFO) -> Result<DISPLAYCONFIG_MODE_INFO, String> {
        let idx = unsafe { path.targetInfo.Anonymous.modeInfoIdx } as usize;
        self.modes
            .get(idx)
            .filter(|m| {
                m.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_TARGET
                    && endpoint(m.adapterId, m.id) == route(path).1
            })
            .copied()
            .ok_or("Incomplete current target signal.".into())
    }
    fn set(&self, flags: u32, action: &str) -> Result<(), String> {
        if self.paths.is_empty() {
            return Err("Refusing to disable all screens.".into());
        }
        status(
            unsafe {
                SetDisplayConfig(
                    self.paths.len() as u32,
                    self.paths.as_ptr(),
                    self.modes.len() as u32,
                    if self.modes.is_empty() {
                        null()
                    } else {
                        self.modes.as_ptr()
                    },
                    flags | SDC_USE_SUPPLIED_DISPLAY_CONFIG,
                )
            },
            action,
        )
    }
    fn path(&self, r: Route) -> Option<&DISPLAYCONFIG_PATH_INFO> {
        self.paths.iter().find(|p| route(p) == r)
    }
}
type SourceSignature = (i32, i32, u32, u32, i32);
#[derive(Clone, Debug, PartialEq, Eq)]
struct Signal {
    output: i32,
    rotation: i32,
    scaling: i32,
    scanning: i32,
    refresh: (u32, u32),
    pixel_rate: u64,
    h: (u32, u32),
    v: (u32, u32),
    size: (u32, u32),
    total: (u32, u32),
    standard: u32,
    scan: i32,
}
fn rational(r: DISPLAYCONFIG_RATIONAL) -> (u32, u32) {
    (r.Numerator, r.Denominator)
}
fn source_signature(m: DISPLAYCONFIG_MODE_INFO) -> Result<SourceSignature, String> {
    let m = unsafe { m.Anonymous.sourceMode };
    if m.width == 0 || m.height == 0 || m.width > i32::MAX as u32 || m.height > i32::MAX as u32 {
        return Err("Windows reported an invalid desktop size.".into());
    }
    Ok((m.position.x, m.position.y, m.width, m.height, m.pixelFormat))
}
fn signal(path: &DISPLAYCONFIG_PATH_INFO, m: DISPLAYCONFIG_MODE_INFO) -> Result<Signal, String> {
    let p = path.targetInfo;
    let s = unsafe { m.Anonymous.targetMode.targetVideoSignalInfo };
    if s.pixelRate == 0
        || s.activeSize.cx == 0
        || s.activeSize.cy == 0
        || s.totalSize.cx < s.activeSize.cx
        || s.totalSize.cy < s.activeSize.cy
        || s.hSyncFreq.Numerator == 0
        || s.hSyncFreq.Denominator == 0
        || s.vSyncFreq.Numerator == 0
        || s.vSyncFreq.Denominator == 0
        || p.refreshRate.Numerator == 0
        || p.refreshRate.Denominator == 0
        || !matches!(
            p.rotation,
            DISPLAYCONFIG_ROTATION_IDENTITY
                | DISPLAYCONFIG_ROTATION_ROTATE90
                | DISPLAYCONFIG_ROTATION_ROTATE180
                | DISPLAYCONFIG_ROTATION_ROTATE270
        )
    {
        return Err("Windows did not report complete physical display timings.".into());
    }
    Ok(Signal {
        output: p.outputTechnology,
        rotation: p.rotation,
        scaling: p.scaling,
        scanning: p.scanLineOrdering,
        refresh: rational(p.refreshRate),
        pixel_rate: s.pixelRate,
        h: rational(s.hSyncFreq),
        v: rational(s.vSyncFreq),
        size: (s.activeSize.cx, s.activeSize.cy),
        total: (s.totalSize.cx, s.totalSize.cy),
        standard: unsafe { s.Anonymous.videoStandard },
        scan: s.scanLineOrdering,
    })
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct PathSignature {
    route: Route,
    identity: Identity,
    source: SourceSignature,
    signal: Signal,
}
#[derive(Clone)]
struct Active {
    config: Config,
    fingerprint: Vec<PathSignature>,
}
impl Active {
    fn capture() -> Result<Self, String> {
        let config = Config::query(QDC_ONLY_ACTIVE_PATHS)?;
        let mut fingerprint = Vec::new();
        let mut targets = BTreeSet::new();
        let mut ids = BTreeSet::new();
        let mut sources = BTreeMap::new();
        let mut referenced_modes = BTreeSet::new();
        for path in &config.paths {
            let r = route(path);
            if !active(path) || !usable(path) || !targets.insert(r.1) {
                return Err(format!(
                    "An active route is disconnected, forced or ambiguous. {REVIEW}"
                ));
            }
            let identity = identify(path)?;
            if !ids.insert(identity.id.clone())
                || identity.technology != path.targetInfo.outputTechnology
            {
                return Err("Windows reported inconsistent physical display identities.".into());
            }
            let mode = config.source(path)?;
            let source = source_signature(mode)?;
            let idx = unsafe { path.sourceInfo.Anonymous.modeInfoIdx };
            referenced_modes.insert(idx);
            if !referenced_modes.insert(unsafe { path.targetInfo.Anonymous.modeInfoIdx }) {
                return Err("Windows reused an incompatible target mode index.".into());
            }
            if let Some(prior) = sources.insert(r.0, (idx, source)) {
                if prior != (idx, source) {
                    return Err("A duplicated source has inconsistent mode data.".into());
                }
            }
            let signal = signal(path, config.target(path)?)?;
            fingerprint.push(PathSignature {
                route: r,
                identity,
                source,
                signal,
            });
        }
        if referenced_modes.len() != config.modes.len() {
            return Err(format!(
                "Windows returned unreferenced or ambiguous display mode data. {REVIEW}"
            ));
        }
        if fingerprint.len() > MAX_TARGETS
            || sources
                .values()
                .filter(|(_, s)| s.0 == 0 && s.1 == 0)
                .count()
                != 1
        {
            return Err(format!(
                "Windows did not report a complete desktop with one origin. {REVIEW}"
            ));
        }
        Ok(Self {
            config,
            fingerprint,
        })
    }
}
#[derive(Clone)]
struct Capture {
    active: Active,
    inventory: TopologyInventory,
    // Every selectable physical target route, excluding disconnected/forced.
    available: BTreeMap<Route, DISPLAYCONFIG_PATH_INFO>,
    identities: BTreeMap<RouteId, Identity>,
}
impl Capture {
    fn read() -> Result<Self, String> {
        let first = Active::capture()?;
        let all = Config::query(QDC_ALL_PATHS)?;
        let mut available = BTreeMap::new();
        let mut identities = BTreeMap::new();
        let mut devices: BTreeMap<RouteId, TopologyDevice> = BTreeMap::new();
        let mut ids = BTreeSet::new();
        for path in &all.paths {
            let (source, target) = route(path);
            if !usable(path) {
                if active(path) {
                    return Err("The active display inventory changed. Refresh topology.".into());
                }
                continue;
            }
            if !identities.contains_key(&target) {
                let identity = identify(path)?;
                if !ids.insert(identity.id.clone()) || identities.len() >= MAX_TARGETS {
                    return Err("Windows reported ambiguous or excessive connected targets.".into());
                }
                devices.insert(
                    target,
                    TopologyDevice {
                        id: identity.id.clone(),
                        name: identity.name.clone(),
                        internal: identity.internal,
                        target,
                        active_source: None,
                        possible_sources: vec![],
                    },
                );
                identities.insert(target, identity);
            }
            if available.len() >= MAX_AVAILABLE_ROUTES
                || available.insert((source, target), *path).is_some()
            {
                return Err("Windows reported duplicate or excessive physical routes.".into());
            }
            let device = devices
                .get_mut(&target)
                .expect("identity inserted with device");
            device.possible_sources.push(source);
            if active(path) && device.active_source.replace(source).is_some() {
                return Err(
                    "Windows reported multiple active routes for one physical monitor.".into(),
                );
            }
        }
        let active = Active::capture()?;
        if first.fingerprint != active.fingerprint {
            return Err(
                "Display modes changed while reading topology. Refresh and try again.".into(),
            );
        }
        let active_count = devices
            .values()
            .filter(|d| d.active_source.is_some())
            .count();
        if active_count != active.fingerprint.len() {
            return Err("Windows reported inconsistent active target inventory.".into());
        }
        for path in &active.fingerprint {
            if identities.get(&path.route.1) != Some(&path.identity)
                || devices.get(&path.route.1).and_then(|d| d.active_source) != Some(path.route.0)
            {
                return Err(
                    "A connected display changed while reading topology. Refresh and try again."
                        .into(),
                );
            }
        }
        let mut devices: Vec<_> = devices.into_values().collect();
        for device in &mut devices {
            device.possible_sources.sort_unstable();
        }
        devices.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(Self {
            active,
            inventory: TopologyInventory { devices },
            available,
            identities,
        })
    }
    fn same_physical(&self, other: &Self) -> bool {
        self.identities == other.identities
    }
    fn same_active(&self, other: &Self) -> bool {
        self.same_physical(other) && self.active.fingerprint == other.active.fingerprint
    }
    fn same_exact(&self, other: &Self) -> bool {
        self.same_active(other) && same_inventory(&self.inventory, &other.inventory)
    }
    fn requested(&self, plan: &TopologyPlan) -> bool {
        let mut actual: Vec<_> = self
            .inventory
            .devices
            .iter()
            .filter_map(|d| d.active_source.map(|s| (d.id.clone(), s)))
            .collect();
        actual.sort_unstable();
        actual == plan.active
    }
}
fn same_inventory(a: &TopologyInventory, b: &TopologyInventory) -> bool {
    // Canonical native ordering, with captions omitted from comparisons.
    a.devices.len() == b.devices.len()
        && a.devices.iter().zip(&b.devices).all(|(x, y)| {
            x.id == y.id
                && x.target == y.target
                && x.internal == y.internal
                && x.active_source == y.active_source
                && x.possible_sources == y.possible_sources
        })
}

pub fn read_inventory() -> Result<TopologyInventory, String> {
    Ok(Capture::read()?.inventory)
}

fn proposal(original: &Capture, plan: &TopologyPlan, compact: bool) -> Result<Config, String> {
    let mut result = Config {
        paths: vec![],
        modes: vec![],
    };
    let mut selected = Vec::new();
    let mut chosen = BTreeSet::new();
    for (id, source) in &plan.active {
        let target = original
            .inventory
            .devices
            .iter()
            .find(|d| d.id == *id)
            .ok_or("A requested display is no longer connected.")?
            .target;
        let r = (*source, target);
        let path = *original
            .available
            .get(&r)
            .ok_or("Windows did not report this physical display route.")?;
        if !usable(&path) || !chosen.insert(target) {
            return Err("Invalid or duplicate selected display route.".into());
        }
        selected.push(path);
    }
    // Keep the original Windows path priority for retained routes; new
    // targets follow, rather than arbitrarily changing the primary output.
    selected.sort_by_key(|p| {
        original
            .active
            .config
            .paths
            .iter()
            .position(|x| route(x) == route(p))
            .unwrap_or(usize::MAX)
    });
    // Only an exact retained physical route anchors a source mode. A
    // recycled source ID used solely by a different target must obtain its
    // mode from Windows rather than inheriting another monitor's dimensions.
    let retained: BTreeSet<_> = selected
        .iter()
        .filter(|p| original.active.config.path(route(p)).is_some())
        .map(|p| route(p).0)
        .collect();
    let mut existing = BTreeMap::new();
    for path in &original.active.config.paths {
        if retained.contains(&route(path).0) {
            existing.insert(route(path).0, original.active.config.source(path)?);
        }
    }
    // Normalize the origin only when the previous primary source is removed.
    let origin = original
        .active
        .fingerprint
        .iter()
        .filter(|p| retained.contains(&p.route.0))
        .find(|p| p.source.0 == 0 && p.source.1 == 0)
        .or_else(|| {
            original
                .active
                .fingerprint
                .iter()
                .find(|p| retained.contains(&p.route.0))
        })
        .map(|p| (p.source.0, p.source.1));
    let mut indices = BTreeMap::new();
    let mut next_x = 0i32;
    for mut path in selected {
        let r = route(&path);
        path.flags |= DISPLAYCONFIG_PATH_ACTIVE;
        path.sourceInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
        path.targetInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
        if let Some(mode) = existing.get(&r.0) {
            let index = if let Some(i) = indices.get(&r.0) {
                *i
            } else {
                let mut mode = *mode;
                let mut src = unsafe { mode.Anonymous.sourceMode };
                let (ox, oy) = origin.ok_or("Missing origin for a retained desktop.")?;
                src.position = if compact {
                    let p = POINTL { x: next_x, y: 0 };
                    next_x = next_x
                        .checked_add(
                            i32::try_from(src.width).map_err(|_| "Invalid desktop width.")?,
                        )
                        .ok_or("Desktop layout is too wide.")?;
                    p
                } else {
                    POINTL {
                        x: src
                            .position
                            .x
                            .checked_sub(ox)
                            .ok_or("Invalid desktop origin.")?,
                        y: src
                            .position
                            .y
                            .checked_sub(oy)
                            .ok_or("Invalid desktop origin.")?,
                    }
                };
                mode.Anonymous.sourceMode = src;
                let i = result.modes.len() as u32;
                result.modes.push(mode);
                indices.insert(r.0, i);
                i
            };
            path.sourceInfo.Anonymous.modeInfoIdx = index;
            if let Some(current) = original.active.config.path(r) {
                // Unchanged route: preserve exact physical target signal and
                // associated rotation/scaling/rate. Windows picks only missing modes.
                path = *current;
                path.sourceInfo.Anonymous.modeInfoIdx = index;
                path.targetInfo.Anonymous.modeInfoIdx = result.modes.len() as u32;
                result.modes.push(original.active.config.target(current)?);
            }
        }
        result.paths.push(path);
    }
    if result.paths.is_empty() {
        return Err("Refusing to disable all screens.".into());
    }
    Ok(result)
}
fn supplied_path_matches(
    trial: &Config,
    p: &DISPLAYCONFIG_PATH_INFO,
    observed: &Active,
) -> Result<bool, String> {
    let actual = observed
        .config
        .path(route(p))
        .ok_or("Windows selected a different display route.")?;
    if unsafe { p.sourceInfo.Anonymous.modeInfoIdx } != DISPLAYCONFIG_PATH_MODE_IDX_INVALID
        && source_signature(trial.source(p)?)? != source_signature(observed.config.source(actual)?)?
    {
        return Ok(false);
    }
    if unsafe { p.targetInfo.Anonymous.modeInfoIdx } != DISPLAYCONFIG_PATH_MODE_IDX_INVALID
        && signal(p, trial.target(p)?)? != signal(actual, observed.config.target(actual)?)?
    {
        return Ok(false);
    }
    Ok(true)
}
fn matches_supplied(trial: &Config, observed: &Active) -> Result<bool, String> {
    for p in &trial.paths {
        if !supplied_path_matches(trial, p, observed)? {
            return Ok(false);
        }
    }
    Ok(true)
}

// A failed native apply may have enabled only some of the requested paths.
// Pin an immediately observed partial result solely for rollback if every
// live route belongs to our original or requested set, all retained modes
// match one of those configurations, and at least one topology edge changed.
// Never infer a partial operation from unrelated mode-only changes.
fn attributable_partial(original: &Capture, proposed: &Config, actual: &Capture) -> bool {
    if !actual.same_physical(original) {
        return false;
    }
    let old_routes: BTreeSet<_> = original
        .active
        .fingerprint
        .iter()
        .map(|p| p.route)
        .collect();
    let actual_routes: BTreeSet<_> = actual.active.fingerprint.iter().map(|p| p.route).collect();
    let proposed_routes: BTreeSet<_> = proposed.paths.iter().map(route).collect();
    if actual_routes.is_empty()
        || actual_routes == old_routes
        || !actual_routes.is_subset(&old_routes.union(&proposed_routes).copied().collect())
        || !old_routes
            .intersection(&proposed_routes)
            .all(|r| actual_routes.contains(r))
    {
        return false;
    }
    actual.active.fingerprint.iter().all(|path| {
        // Exact old mode/route is attributable; a requested route must
        // match every supplied mode. New Windows-selected timings were
        // deliberately unspecified, so pin their immediate observation.
        original.active.fingerprint.contains(path)
            || proposed.path(path.route).is_some_and(|p| {
                supplied_path_matches(proposed, p, &actual.active).unwrap_or(false)
            })
    })
}

// Display route availability and the driver's reported modes can briefly
// disagree immediately after a path is disabled (MS DISPLAYCONFIG_PATH_TARGET_INFO
// documents asynchronous changes). Read only, never repeat SetDisplayConfig.
// A Capture already checks the active paths twice. Preserve the same strict
// physical identity, requested routes and supplied-mode checks, but allow a
// bounded settle interval before classifying a failure/partial application.
const PREVIEW_READ_ATTEMPTS: usize = 5;
const PREVIEW_READ_GAP: Duration = Duration::from_millis(150);

fn observe_preview(
    original: &Capture,
    plan: &TopologyPlan,
    proposed: &Config,
    mut read: impl FnMut() -> Result<Capture, String>,
    mut wait: impl FnMut(),
) -> Result<Capture, String> {
    for attempt in 0..PREVIEW_READ_ATTEMPTS {
        let actual = read();
        if actual.as_ref().is_ok_and(|current| {
            current.same_physical(original)
                && current.requested(plan)
                && matches_supplied(proposed, &current.active).unwrap_or(false)
        }) || attempt + 1 == PREVIEW_READ_ATTEMPTS
        {
            return actual;
        }
        wait();
    }
    unreachable!("at least one post-apply observation")
}

pub struct TopologyPreview {
    original: Capture,
    plan: TopologyPlan,
    proposed: Config,
    observed: Option<Capture>,
    error: Option<String>,
}
pub fn preview(
    expected: &TopologyInventory,
    action: &TopologyAction,
) -> Result<TopologyPreview, String> {
    let original = Capture::read()?;
    if !same_inventory(&original.inventory, expected) {
        return Err("The connected displays changed. Refresh topology and try again.".into());
    }
    let plan = topology_plan::plan(&original.inventory, action)?;
    if original.requested(&plan) {
        return Err("Displays are already in that topology.".into());
    }
    let mut proposed = proposal(&original, &plan, false)?;
    if proposed
        .set(SDC_VALIDATE, "validate the requested display topology")
        .is_err()
    {
        // Removing an intervening source may leave a noncontiguous desktop.
        // Retry with retained desktop sources adjacent, preserving timings.
        proposed = proposal(&original, &plan, true)?;
        proposed.set(SDC_VALIDATE, "validate the requested display topology")?;
    }
    if !Capture::read()?.same_exact(&original) {
        return Err(
            "Connected displays or their modes changed during validation. Refresh topology.".into(),
        );
    }
    // No SDC_SAVE_TO_DATABASE, forced paths, or SDC_ALLOW_CHANGES in a trial.
    let result = proposed.set(SDC_APPLY, "preview the display topology");
    let mut error = result.err();
    let observed = match observe_preview(&original, &plan, &proposed, Capture::read, || {
        thread::sleep(PREVIEW_READ_GAP)
    }) {
        Ok(actual) if actual.same_active(&original) => {
            return Err(
                error.unwrap_or_else(|| "Windows did not change the display topology.".into())
            );
        }
        Ok(actual) if actual.same_physical(&original) && actual.requested(&plan) => {
            if !matches_supplied(&proposed, &actual.active).unwrap_or(false) {
                error=Some("Windows changed a retained display mode unexpectedly. The preview cannot be saved.".into());
            }
            Some(actual)
        }
        Ok(actual) if attributable_partial(&original, &proposed, &actual) => {
            error = Some(format!(
                "{} Only part of the requested topology was observed; this preview cannot be kept.",
                error.unwrap_or_else(|| "Windows did not apply the complete topology.".into())
            ));
            Some(actual)
        }
        Ok(_) => {
            return Err(format!(
                "Windows applied a different topology or the connected displays changed. Nothing was saved by the dashboard. {REVIEW}"
            ));
        }
        Err(e) => {
            error = Some(format!("Windows could not verify the preview: {e}"));
            None
        }
    };
    Ok(TopologyPreview {
        original,
        plan,
        proposed,
        observed,
        error,
    })
}
impl TopologyPreview {
    pub fn verified_inventory(&self) -> Result<TopologyInventory, String> {
        if let Some(error) = &self.error {
            return Err(format!("{error} Rollback is pending."));
        }
        let observed = self
            .observed
            .as_ref()
            .ok_or("The display topology was not verified.")?;
        Ok(observed.inventory.clone())
    }
    pub fn restore(&self) -> Result<(), String> {
        let current = Capture::read()?;
        if current.same_active(&self.original) {
            return Ok(());
        }
        // Only restore an exact recorded preview, or an unobserved but
        // completely matching requested topology with retained modes intact.
        let attributable = if let Some(observed) = &self.observed {
            current.same_active(observed)
        } else {
            current.same_physical(&self.original)
                && current.requested(&self.plan)
                && matches_supplied(&self.proposed, &current.active)?
        };
        if !attributable {
            return Err(format!(
                "The topology changed independently during preview. {REVIEW}"
            ));
        }
        if !self
            .original
            .active
            .config
            .paths
            .iter()
            .all(|p| current.available.contains_key(&route(p)))
        {
            return Err(format!(
                "An original display route is no longer available. {REVIEW}"
            ));
        }
        self.original
            .active
            .config
            .set(SDC_VALIDATE, "validate the original display topology")?;
        if !Capture::read()?.same_exact(&current) {
            return Err(format!(
                "Display routes changed during rollback validation. {REVIEW}"
            ));
        }
        self.original
            .active
            .config
            .set(SDC_APPLY, "restore the original display topology")?;
        let actual = Capture::read()?;
        if !actual.same_active(&self.original) {
            return Err(format!(
                "Windows did not restore the original topology exactly. {REVIEW}"
            ));
        }
        Ok(())
    }
    pub fn save_trial(&self, deadline: Instant, stopping: &AtomicBool) -> Result<(), String> {
        self.verified_inventory()?;
        let observed = self
            .observed
            .as_ref()
            .ok_or("Unverified topology cannot be saved.")?;
        confirmation::commit_before(
            deadline,
            stopping,
            Instant::now,
            || {
                let current = Capture::read()?;
                if !current.same_active(observed) {
                    return Err(format!(
                        "Display topology or modes changed before confirmation. {REVIEW}"
                    ));
                }
                current
                    .active
                    .config
                    .set(SDC_VALIDATE, "validate the preview before saving")?;
                if !Capture::read()?.same_exact(&current) {
                    return Err("Displays changed during confirmation. Nothing was saved.".into());
                }
                Ok(current)
            },
            |current| {
                current.active.config.set(
                    SDC_APPLY | SDC_SAVE_TO_DATABASE,
                    "save the verified display topology",
                )
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn rid(id: u32) -> RouteId {
        RouteId {
            adapter_high: 0,
            adapter_low: 1,
            id,
        }
    }
    fn adapter() -> LUID {
        LUID {
            HighPart: 0,
            LowPart: 1,
        }
    }
    fn raw(source: u32, target: u32, enabled: bool) -> DISPLAYCONFIG_PATH_INFO {
        let mut p = DISPLAYCONFIG_PATH_INFO::default();
        p.sourceInfo.adapterId = adapter();
        p.sourceInfo.id = source;
        p.targetInfo.adapterId = adapter();
        p.targetInfo.id = target + 10;
        p.targetInfo.targetAvailable = 1;
        p.targetInfo.outputTechnology = DISPLAYCONFIG_OUTPUT_TECHNOLOGY_HDMI;
        p.targetInfo.rotation = DISPLAYCONFIG_ROTATION_IDENTITY;
        p.targetInfo.scaling = DISPLAYCONFIG_SCALING_IDENTITY;
        p.targetInfo.scanLineOrdering = DISPLAYCONFIG_SCANLINE_ORDERING_PROGRESSIVE;
        p.targetInfo.refreshRate = DISPLAYCONFIG_RATIONAL {
            Numerator: 60,
            Denominator: 1,
        };
        p.flags = if enabled {
            DISPLAYCONFIG_PATH_ACTIVE
        } else {
            0
        };
        p.sourceInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
        p.targetInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
        p
    }
    fn fixture(active_routes: &[(u32, u32)]) -> Capture {
        let mut config = Config {
            paths: vec![],
            modes: vec![],
        };
        let mut source_indices = BTreeMap::new();
        let mut fingerprint = vec![];
        let mut identities = BTreeMap::new();
        let mut devices = vec![];
        let mut available = BTreeMap::new();
        for target in 0..3 {
            let identity = Identity {
                id: format!("DISPLAY-{target}"),
                name: format!("Monitor {target}"),
                technology: DISPLAYCONFIG_OUTPUT_TECHNOLOGY_HDMI,
                internal: false,
            };
            identities.insert(rid(target + 10), identity.clone());
            devices.push(TopologyDevice {
                id: identity.id,
                name: identity.name,
                internal: false,
                target: rid(target + 10),
                active_source: active_routes
                    .iter()
                    .find(|(_, t)| *t == target)
                    .map(|(s, _)| rid(*s)),
                possible_sources: vec![rid(0), rid(1), rid(2)],
            });
            for source in 0..3 {
                let p = raw(source, target, false);
                available.insert(route(&p), p);
            }
        }
        for &(source, target) in active_routes {
            let mut p = raw(source, target, true);
            let idx = *source_indices.entry(source).or_insert_with(|| {
                let mut m = DISPLAYCONFIG_MODE_INFO {
                    adapterId: adapter(),
                    id: source,
                    infoType: DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE,
                    ..Default::default()
                };
                m.Anonymous.sourceMode = DISPLAYCONFIG_SOURCE_MODE {
                    width: 1920,
                    height: 1080,
                    pixelFormat: DISPLAYCONFIG_PIXELFORMAT_32BPP,
                    position: POINTL {
                        x: (source as i32) * 1920,
                        y: 0,
                    },
                };
                let i = config.modes.len() as u32;
                config.modes.push(m);
                i
            });
            p.sourceInfo.Anonymous.modeInfoIdx = idx;
            let mut m = DISPLAYCONFIG_MODE_INFO {
                adapterId: adapter(),
                id: target + 10,
                infoType: DISPLAYCONFIG_MODE_INFO_TYPE_TARGET,
                ..Default::default()
            };
            let mut t = DISPLAYCONFIG_TARGET_MODE::default();
            t.targetVideoSignalInfo.pixelRate = 148_500_000;
            t.targetVideoSignalInfo.hSyncFreq = DISPLAYCONFIG_RATIONAL {
                Numerator: 67500,
                Denominator: 1,
            };
            t.targetVideoSignalInfo.vSyncFreq = p.targetInfo.refreshRate;
            t.targetVideoSignalInfo.activeSize = DISPLAYCONFIG_2DREGION { cx: 1920, cy: 1080 };
            t.targetVideoSignalInfo.totalSize = DISPLAYCONFIG_2DREGION { cx: 2200, cy: 1125 };
            t.targetVideoSignalInfo.scanLineOrdering = DISPLAYCONFIG_SCANLINE_ORDERING_PROGRESSIVE;
            m.Anonymous.targetMode = t;
            p.targetInfo.Anonymous.modeInfoIdx = config.modes.len() as u32;
            config.modes.push(m);
            fingerprint.push(PathSignature {
                route: route(&p),
                identity: identities[&rid(target + 10)].clone(),
                source: source_signature(config.source(&p).unwrap()).unwrap(),
                signal: signal(&p, config.target(&p).unwrap()).unwrap(),
            });
            config.paths.push(p);
            available.insert(route(&p), p);
        }
        Capture {
            active: Active {
                config,
                fingerprint,
            },
            inventory: TopologyInventory { devices },
            available,
            identities,
        }
    }
    #[test]
    fn clone_shares_one_source_mode_keeps_original_signal_and_omits_new_target_mode() {
        let before = fixture(&[(0, 0), (1, 1)]);
        let plan = TopologyPlan {
            active: vec![("DISPLAY-0".into(), rid(0)), ("DISPLAY-1".into(), rid(0))],
        };
        let trial = proposal(&before, &plan, false).unwrap();
        assert_eq!(trial.paths.len(), 2);
        assert_eq!(trial.modes.len(), 2);
        assert_eq!(
            unsafe { trial.paths[0].sourceInfo.Anonymous.modeInfoIdx },
            unsafe { trial.paths[1].sourceInfo.Anonymous.modeInfoIdx }
        );
        assert_eq!(
            unsafe { trial.paths[1].targetInfo.Anonymous.modeInfoIdx },
            DISPLAYCONFIG_PATH_MODE_IDX_INVALID
        );
        assert_eq!(
            signal(&trial.paths[0], trial.target(&trial.paths[0]).unwrap()).unwrap(),
            before.active.fingerprint[0].signal
        );
        assert!(matches_supplied(&trial, &fixture(&[(0, 0), (0, 1)]).active).unwrap());
    }
    #[test]
    fn recycled_source_without_a_retained_physical_route_gets_no_foreign_mode() {
        let before = fixture(&[(0, 0), (1, 1)]);
        let plan = TopologyPlan {
            active: vec![("DISPLAY-0".into(), rid(1)), ("DISPLAY-1".into(), rid(0))],
        };
        let trial = proposal(&before, &plan, false).unwrap();
        assert!(trial.modes.is_empty());
        assert!(trial.paths.iter().all(|p| unsafe {
            p.sourceInfo.Anonymous.modeInfoIdx == DISPLAYCONFIG_PATH_MODE_IDX_INVALID
                && p.targetInfo.Anonymous.modeInfoIdx == DISPLAYCONFIG_PATH_MODE_IDX_INVALID
        }));
    }
    #[test]
    fn pause_primary_shifts_surviving_origin_but_preserves_physical_mode() {
        let before = fixture(&[(0, 0), (1, 1)]);
        let plan = TopologyPlan {
            active: vec![("DISPLAY-1".into(), rid(1))],
        };
        let trial = proposal(&before, &plan, false).unwrap();
        let mode = source_signature(trial.source(&trial.paths[0]).unwrap()).unwrap();
        assert_eq!((mode.0, mode.1), (0, 0));
        assert_eq!(
            signal(&trial.paths[0], trial.target(&trial.paths[0]).unwrap()).unwrap(),
            before.active.fingerprint[1].signal
        );
        assert!(proposal(&before, &TopologyPlan { active: vec![] }, false).is_err());
    }
    #[test]
    fn partial_rolls_back_only_known_routes_and_intact_common_modes() {
        let before = fixture(&[(0, 0), (1, 1), (2, 2)]);
        let plan = TopologyPlan {
            active: vec![
                ("DISPLAY-0".into(), rid(0)),
                ("DISPLAY-1".into(), rid(0)),
                ("DISPLAY-2".into(), rid(0)),
            ],
        };
        let trial = proposal(&before, &plan, false).unwrap();
        let actual = fixture(&[(0, 0), (0, 1), (2, 2)]);
        assert!(attributable_partial(&before, &trial, &actual));
        let unrelated = fixture(&[(0, 0), (2, 1), (2, 2)]);
        assert!(!attributable_partial(&before, &trial, &unrelated));
        let missing_common = fixture(&[(0, 1), (2, 2)]);
        assert!(!attributable_partial(&before, &trial, &missing_common));
        let mut changed_mode = actual.clone();
        changed_mode.active.fingerprint[0].signal.pixel_rate += 1;
        let idx = unsafe {
            changed_mode.active.config.paths[0]
                .targetInfo
                .Anonymous
                .modeInfoIdx
        } as usize;
        let mut native = unsafe { changed_mode.active.config.modes[idx].Anonymous.targetMode };
        native.targetVideoSignalInfo.pixelRate += 1;
        changed_mode.active.config.modes[idx].Anonymous.targetMode = native;
        assert!(!attributable_partial(&before, &trial, &changed_mode));
        let mut replacement = actual.clone();
        replacement.identities.get_mut(&rid(12)).unwrap().id = "REPLACEMENT".into();
        assert!(!attributable_partial(&before, &trial, &replacement));
        assert!(!attributable_partial(&before, &trial, &before));
    }
    #[test]
    fn rollback_matching_does_not_treat_caption_or_candidate_changes_as_new_hardware() {
        let before = fixture(&[(0, 0), (1, 1)]);
        let mut after = before.clone();
        after.identities.get_mut(&rid(10)).unwrap().name = "Renamed".into();
        after.active.fingerprint[0].identity.name = "Renamed".into();
        after.inventory.devices[0].name = "Renamed".into();
        assert!(before.same_exact(&after));
        after.inventory.devices[0].possible_sources.pop();
        assert!(before.same_active(&after));
        assert!(!before.same_exact(&after));
        after.active.fingerprint[0].source.2 += 1;
        assert!(!before.same_active(&after));
    }
    #[test]
    fn pause_waits_for_transient_old_and_incomplete_native_reads_without_reapplying() {
        let before = fixture(&[(0, 0), (1, 1), (2, 2)]);
        let plan = TopologyPlan {
            active: vec![("DISPLAY-0".into(), rid(0)), ("DISPLAY-2".into(), rid(2))],
        };
        let proposed = proposal(&before, &plan, false).unwrap();
        let final_state = fixture(&[(0, 0), (2, 2)]);
        let mut reads = 0;
        let mut waits = 0;
        let actual = observe_preview(
            &before,
            &plan,
            &proposed,
            || {
                reads += 1;
                match reads {
                    1 => Ok(before.clone()),
                    2 => Err("An active route is temporarily unavailable".into()),
                    3 => Ok(final_state.clone()),
                    _ => panic!("verified preview should stop reading"),
                }
            },
            || waits += 1,
        )
        .unwrap();
        assert_eq!((reads, waits), (3, 2));
        assert!(actual.requested(&plan));
        assert!(matches_supplied(&proposed, &actual.active).unwrap());
    }

    #[test]
    fn pause_observation_does_not_accept_foreign_hardware_or_mode_changes_early() {
        let before = fixture(&[(0, 0), (1, 1), (2, 2)]);
        let plan = TopologyPlan {
            active: vec![("DISPLAY-0".into(), rid(0)), ("DISPLAY-2".into(), rid(2))],
        };
        let proposed = proposal(&before, &plan, false).unwrap();
        let mut foreign = fixture(&[(0, 0), (2, 2)]);
        foreign.identities.get_mut(&rid(11)).unwrap().id = "NEW-MONITOR".into();
        let mut reads = 0;
        let mut waits = 0;
        let actual = observe_preview(
            &before,
            &plan,
            &proposed,
            || {
                reads += 1;
                Ok(foreign.clone())
            },
            || waits += 1,
        )
        .unwrap();
        assert_eq!(reads, PREVIEW_READ_ATTEMPTS);
        assert_eq!(waits, PREVIEW_READ_ATTEMPTS - 1);
        assert!(!actual.same_physical(&before));
        assert!(!attributable_partial(&before, &proposed, &actual));

        let mut bad_signal = fixture(&[(0, 0), (2, 2)]);
        let idx = unsafe {
            bad_signal.active.config.paths[0]
                .targetInfo
                .Anonymous
                .modeInfoIdx
        } as usize;
        let mut mode = unsafe { bad_signal.active.config.modes[idx].Anonymous.targetMode };
        mode.targetVideoSignalInfo.pixelRate += 1;
        bad_signal.active.config.modes[idx].Anonymous.targetMode = mode;
        let mut reads = 0;
        let actual = observe_preview(
            &before,
            &plan,
            &proposed,
            || {
                reads += 1;
                Ok(bad_signal.clone())
            },
            || {},
        )
        .unwrap();
        assert_eq!(reads, PREVIEW_READ_ATTEMPTS);
        assert!(!matches_supplied(&proposed, &actual.active).unwrap());
    }

    #[test]
    fn reject_missing_or_malformed_native_identity_and_forced_route() {
        assert_eq!(wide_identity(&[65, 0]), Some("A".into()));
        assert_eq!(wide_identity(&[65]), None);
        assert_eq!(wide_identity(&[0xD800, 0]), None);
        assert_eq!(wide_identity(&[10, 0]), None);
        let mut p = raw(0, 0, true);
        assert!(usable(&p));
        p.targetInfo.statusFlags = DISPLAYCONFIG_TARGET_FORCED_AVAILABILITY_PATH;
        assert!(!usable(&p));
        p.targetInfo.statusFlags = 0;
        p.targetInfo.targetAvailable = 0;
        assert!(!usable(&p));
    }
}
