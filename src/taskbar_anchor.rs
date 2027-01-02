//! Read-only main notification-area taskbar anchor. There is no supported API to pin a
//! notification icon at a chosen position. This module instead validates a
//! real, currently unoccupied gap next to the accessibility-reported caret
//! (or a corroborated notification region) for our OWN separate window.
//! https://learn.microsoft.com/en-us/windows/desktop/shell/abm-gettaskbarpos
//! https://learn.microsoft.com/en-us/windows/win32/shell/abm-getstate
//! https://learn.microsoft.com/en-us/windows/win32/winauto/uiauto-cachingforclients
//! https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getwindowrect
//! https://learn.microsoft.com/en-us/windows/desktop/WinAuto/uiauto-threading
//! https://devblogs.microsoft.com/oldnewthing/20250929-00/?p=111637
//! Shell class/automation names are implementation details, not guaranteed
//! identifiers. Unknown/ambiguous builds fail closed rather than guess.

use std::fmt;

/// Physical, signed screen coordinates (including negative desktop origins).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub fn width(self) -> i32 {
        self.right.saturating_sub(self.left).max(0)
    }
    pub fn height(self) -> i32 {
        self.bottom.saturating_sub(self.top).max(0)
    }
    pub fn valid(self) -> bool {
        self.left < self.right && self.top < self.bottom
    }
    pub fn contains(self, other: Self) -> bool {
        self.valid()
            && other.valid()
            && self.left <= other.left
            && self.top <= other.top
            && self.right >= other.right
            && self.bottom >= other.bottom
    }
    pub fn intersects(self, other: Self) -> bool {
        self.valid()
            && other.valid()
            && self.left < other.right
            && other.left < self.right
            && self.top < other.bottom
            && other.top < self.bottom
    }
}

/// Accept only small coordinate discrepancies between independent official
/// appbar and real window bounds. The usable area is their intersection,
/// clipped to the primary monitor; never extend beyond either observation.
fn corroborated_bar(official: Rect, window: Rect, monitor: Rect, tolerance: i32) -> Option<Rect> {
    if !official.valid() || !window.valid() || !monitor.valid() || tolerance < 0 {
        return None;
    }
    let near = |a: i32, b: i32| (i64::from(a) - i64::from(b)).abs() <= i64::from(tolerance);
    if !near(official.left, window.left)
        || !near(official.top, window.top)
        || !near(official.right, window.right)
        || !near(official.bottom, window.bottom)
        || !(near(official.top, monitor.top) || near(official.bottom, monitor.bottom))
    {
        return None;
    }
    let r = Rect {
        left: official.left.max(window.left).max(monitor.left),
        top: official.top.max(window.top).max(monitor.top),
        right: official.right.min(window.right).min(monitor.right),
        bottom: official.bottom.min(window.bottom).min(monitor.bottom),
    };
    r.valid().then_some(r)
}

/// A compositor-modified taskbar may have a Win32 window rectangle that
/// includes invisible frame pixels. Accept the DWM-visible rectangle as a
/// second independent observation ONLY when it is enclosed by the actual
/// shell HWND and agrees with the official appbar position. No arbitrary
/// tolerance expansion and no reliance on the composition effect's color,
/// opacity, HWND class name alone, or pixels sampled from the desktop.
fn corroborated_taskbar_bounds(
    official: Rect,
    window: Rect,
    dwm_visible: Option<Rect>,
    monitor: Rect,
    tolerance: i32,
) -> Option<(Rect, Option<Rect>)> {
    if let Some(rect) = corroborated_bar(official, window, monitor, tolerance) {
        return Some((rect, None));
    }
    let frame = dwm_visible.filter(|frame| window.contains(*frame))?;
    let rect = corroborated_bar(official, frame, monitor, tolerance)?;
    window.contains(rect).then_some((rect, Some(frame)))
}

/// The shell bar must also reserve space in its actual monitor's current
/// work area. Auto-hide or a work-area transition can leave a visible bar
/// window at its previous bounds; this independent read-back prevents a
/// cached placement from surviving that change. Allow only optical-frame
/// discrepancies within the same bounded tolerance as the appbar geometry.
fn work_area_corroborates(bar: Rect, monitor: Rect, work: Rect, tolerance: i32) -> bool {
    if !monitor.contains(bar)
        || !monitor.contains(work)
        || tolerance < 0
        || bar.left >= work.right
        || work.left >= bar.right
    {
        return false;
    }
    let tolerance = i64::from(tolerance);
    let near = |a: i32, b: i32| (i64::from(a) - i64::from(b)).abs() <= tolerance;
    (near(bar.top, monitor.top) && i64::from(work.top) + tolerance >= i64::from(bar.bottom))
        || (near(bar.bottom, monitor.bottom)
            && i64::from(work.bottom) <= i64::from(bar.top) + tolerance)
}

/// Use the actual visible physical frame, not Win32's invisible resize
/// borders. If the compositor cannot provide a valid frame, keep the
/// conservative Win32 rectangle rather than assuming no overlap.
fn visible_frame(extended_frame: Option<Rect>, window_rect: Option<Rect>) -> Option<Rect> {
    match (
        extended_frame.filter(|r| r.valid()),
        window_rect.filter(|r| r.valid()),
    ) {
        (Some(frame), Some(window)) if !window.contains(frame) => {
            // Noncorroborating observations can occur during a window
            // move/resize. Do not use an unrelated smaller frame to
            // waive an overlap: keep the conservative union.
            Some(Rect {
                left: frame.left.min(window.left),
                top: frame.top.min(window.top),
                right: frame.right.max(window.right),
                bottom: frame.bottom.max(window.bottom),
            })
        }
        (Some(frame), _) => Some(frame),
        (None, window) => window,
    }
}

fn foreground_conflict(
    frame: Option<Rect>,
    monitor: Rect,
    slot: Option<Rect>,
) -> Option<AnchorFailure> {
    let frame = frame?;
    if frame.contains(monitor) {
        Some(AnchorFailure::Fullscreen)
    } else if slot.is_some_and(|rect| frame.intersects(rect)) {
        Some(AnchorFailure::Obscured)
    } else {
        None
    }
}

// Explicitly opted-in independent overlay. Never covers the taskbar,
// reserves desktop space, or modifies notification-area settings.
fn floating_slot(
    bar: Rect,
    work: Rect,
    monitor: Rect,
    sizes: &[(i32, i32)],
    gap: i32,
    optical_tolerance: i32,
) -> Option<(Rect, usize)> {
    if gap < 0
        || !work_area_corroborates(bar, monitor, work, optical_tolerance)
        || bar.width() <= bar.height()
    {
        return None;
    }
    // The already corroborated intersection can stop one optical frame
    // pixel short of the actual monitor edge. Respect that tolerance here
    // too; never mistake a centered or unreserved bar for an edge bar.
    let near = |a: i32, b: i32| (i64::from(a) - i64::from(b)).abs() <= i64::from(optical_tolerance);
    let bottom_bar = near(bar.bottom, monitor.bottom)
        && i64::from(work.bottom) <= i64::from(bar.top) + i64::from(optical_tolerance);
    let top_bar = near(bar.top, monitor.top)
        && i64::from(work.top) + i64::from(optical_tolerance) >= i64::from(bar.bottom);
    if bottom_bar == top_bar {
        return None;
    }
    let right = work.right.min(bar.right).checked_sub(gap)?;
    sizes.iter().enumerate().find_map(|(index, &(w, h))| {
        if w <= 0 || h <= 0 {
            return None;
        }
        let (top, bottom) = if bottom_bar {
            let bottom = bar.top.min(work.bottom).checked_sub(gap)?;
            (bottom.checked_sub(h)?, bottom)
        } else {
            let top = bar.bottom.max(work.top).checked_add(gap)?;
            (top, top.checked_add(h)?)
        };
        let rect = Rect {
            left: right.checked_sub(w)?,
            right,
            top,
            bottom,
        };
        (work.contains(rect) && !bar.intersects(rect)).then_some((rect, index))
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Anchor {
    pub rect: Rect,
    pub dpi: u32,
    pub taskbar_hwnd: usize,
    pub floating: bool,
    shell_pid: u32,
    // Store the actual window (not its clipped/corroborated intersection)
    // and monitor observed alongside the accessibility snapshot. Geometry
    // changes invalidate occupancy evidence even if the old gap still lies
    // wholly inside a resized bar's bounds.
    taskbar_window: Rect,
    // If official bounds only corroborated against the DWM-visible frame,
    // re-read exactly that frame before each placement as well as the HWND.
    taskbar_visible_frame: Option<Rect>,
    monitor: Rect,
    work_area: Rect,
}
impl Anchor {
    fn same_shell(self, hwnd: usize, taskbar_pid: Option<u32>, shell_pid: Option<u32>) -> bool {
        self.taskbar_hwnd == hwnd
            && self.shell_pid != 0
            && taskbar_pid == Some(self.shell_pid)
            && shell_pid == taskbar_pid
    }
    fn same_geometry(
        self,
        taskbar_window: Rect,
        taskbar_visible_frame: Option<Rect>,
        monitor: Rect,
        work_area: Rect,
    ) -> bool {
        self.taskbar_window == taskbar_window
            && self.taskbar_visible_frame == taskbar_visible_frame
            && self.monitor == monitor
            && self.work_area == work_area
            && monitor.contains(self.rect)
            && if self.floating {
                work_area.contains(self.rect) && !taskbar_window.intersects(self.rect)
            } else {
                taskbar_window.contains(self.rect)
                    && self
                        .taskbar_visible_frame
                        .is_none_or(|frame| frame.contains(self.rect))
            }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AnchorFailure {
    TaskbarUnavailable,
    AutoHide,
    UnsupportedOrientation,
    Fullscreen,
    Obscured,
    AccessibilityUnavailable,
    MissingTarget,
    AmbiguousTarget,
    IncompleteEvidence,
    InvalidGeometry,
    NoAvailableGap,
}

impl fmt::Display for AnchorFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::TaskbarUnavailable => "Main notification-area taskbar unavailable.",
            Self::AutoHide => "Taskbar is set to automatically hide.",
            Self::UnsupportedOrientation => "No horizontal notification-area taskbar is available.",
            Self::Fullscreen => "Taskbar widget is hidden during fullscreen activity.",
            Self::Obscured => "Taskbar widget is hidden behind foreground activity.",
            Self::AccessibilityUnavailable => {
                "Windows taskbar accessibility information is unavailable."
            }
            Self::MissingTarget => {
                "The taskbar notification region could not be identified safely."
            }
            Self::AmbiguousTarget => "The taskbar notification-region location is ambiguous.",
            Self::IncompleteEvidence => {
                "Windows taskbar controls or their containers could not be verified; the strip is withheld."
            }
            Self::InvalidGeometry => "Taskbar geometry is unavailable or changed.",
            Self::NoAvailableGap => {
                "No verified gap immediately before the notification controls."
            }
        })
    }
}

impl std::error::Error for AnchorFailure {}

/// Place exactly to the left of the verified target, with fixed clearance
/// around the placement. Do not shift over other controls, shrink the
/// requested width, or guess at another position when it does not fit.
pub fn layout_anchor(
    taskbar: Rect,
    monitor: Rect,
    target: Rect,
    occupied: &[Rect],
    desired_width_px: i32,
    desired_height_px: i32,
    gap_px: i32,
) -> Result<Rect, AnchorFailure> {
    if !monitor.contains(taskbar)
        || !taskbar.contains(target)
        || desired_width_px <= 0
        || desired_height_px <= 0
        || gap_px < 0
    {
        return Err(AnchorFailure::InvalidGeometry);
    }
    if taskbar.width() <= taskbar.height() {
        return Err(AnchorFailure::UnsupportedOrientation);
    }
    // At least one visible control outside and left of the target provides
    // positive evidence that the accessibility snapshot is not tray-only.
    if !occupied
        .iter()
        .any(|r| taskbar.intersects(*r) && r.right <= target.left)
    {
        return Err(AnchorFailure::IncompleteEvidence);
    }
    let left_bound = i64::from(taskbar.left);
    let top_bound = i64::from(taskbar.top);
    let bottom_bound = i64::from(taskbar.bottom);
    let width = i64::from(desired_width_px);
    let height = i64::from(desired_height_px);
    let gap = i64::from(gap_px);
    let right = i64::from(target.left) - gap;
    let left = right - width;
    if left - gap < left_bound || height > bottom_bound - top_bound {
        return Err(AnchorFailure::NoAvailableGap);
    }
    let y = ((i64::from(target.top) + i64::from(target.bottom) - height) / 2)
        .clamp(top_bound, bottom_bound - height);
    let result = Rect {
        left: left as i32,
        top: y as i32,
        right: right as i32,
        bottom: (y + height) as i32,
    };
    // Horizontal clearance protects adjacent taskbar hit areas; target
    // itself is half-open and may begin at the rightmost boundary.
    let clearance = Rect {
        left: (left - gap) as i32,
        right: (right + gap) as i32,
        ..result
    };
    if !taskbar.contains(result) || occupied.iter().any(|r| clearance.intersects(*r)) {
        return Err(AnchorFailure::NoAvailableGap);
    }
    Ok(result)
}

/// The chosen candidate is the first in the caller's preference order.
/// Dimensions are already physical pixels. All validation is performed
/// against one confirmed taskbar observation and its occupied rectangles.
/// Only insufficient available space permits trying a smaller alternative.
pub const MAX_ANCHOR_OPTIONS: usize = 8;

pub fn layout_anchor_options(
    taskbar: Rect,
    monitor: Rect,
    target: Rect,
    occupied: &[Rect],
    sizes_px: &[(i32, i32)],
    gap_px: i32,
) -> Result<(Rect, usize), AnchorFailure> {
    if sizes_px.is_empty()
        || sizes_px.len() > MAX_ANCHOR_OPTIONS
        || sizes_px.iter().any(|&(w, h)| w <= 0 || h <= 0)
    {
        return Err(AnchorFailure::InvalidGeometry);
    }
    for (index, &(width, height)) in sizes_px.iter().enumerate() {
        match layout_anchor(taskbar, monitor, target, occupied, width, height, gap_px) {
            Ok(rect) => return Ok((rect, index)),
            Err(AnchorFailure::NoAvailableGap) => continue,
            Err(other) => return Err(other),
        }
    }
    Err(AnchorFailure::NoAvailableGap)
}

/// Match only known class/automation identities or an exact English
/// accessibility name on a verified shell button. The names are not a
/// public Shell contract, so unsupported/localized providers can use the
/// separately validated region fallback, never a loose substring match.
fn caret_identity(class: &str, id: &str, name: &str, button: bool, shell_process: bool) -> bool {
    if !button || !shell_process {
        return false;
    }
    let known_class = ["ChevronIconView", "SystemTray.ChevronIconView"]
        .iter()
        .any(|value| class.eq_ignore_ascii_case(value));
    let known_id = [
        "ChevronIconView",
        "SystemTrayOverflowButton",
        "NotificationOverflowButton",
    ]
    .iter()
    .any(|value| id.eq_ignore_ascii_case(value));
    known_class || known_id || name.eq_ignore_ascii_case("Show hidden icons")
}

// Windows shell's overflow affordance can be exposed as a custom UIA
// control rather than Button on a provider build. Accept only an interactive
// custom control with BOTH exact shell identity tokens. A localized name
// alone, a foreign process, or an arbitrary custom widget is not evidence.
fn custom_caret_identity(class: &str, id: &str, focusable: bool, shell_process: bool) -> bool {
    focusable
        && shell_process
        && ["ChevronIconView", "SystemTray.ChevronIconView"]
            .iter()
            .any(|c| class.eq_ignore_ascii_case(c))
        && [
            "ChevronIconView",
            "SystemTrayOverflowButton",
            "NotificationOverflowButton",
            "SystemTrayIcon",
        ]
        .iter()
        .any(|i| id.eq_ignore_ascii_case(i))
}

/// Recognize actual interactive notification icons, not arbitrary
/// Buttons named like tray controls. UIA class and AutomationId are two
/// narrow tokens and both must match on the genuine Shell provider. These
/// identities describe observed Windows 11 accessibility/XAML peers; they
/// are not a public positioning contract.
fn tray_item_identity(
    class: &str,
    id: &str,
    button_or_interactive_custom: bool,
    shell_process: bool,
) -> bool {
    button_or_interactive_custom
        && shell_process
        && [
            "SystemTray.IconView",
            "IconView",
            "SystemTray.NotifyIconView",
            "NotifyIconView",
            "SystemTray.OmniButton",
            "OmniButton",
        ]
        .iter()
        .any(|value| class.eq_ignore_ascii_case(value))
        && [
            "SystemTrayIcon",
            "NotifyItemIcon",
            "ControlCenterButton",
            "NotificationCenterButton",
        ]
        .iter()
        .any(|value| id.eq_ignore_ascii_case(value))
}

/// If the Shell provider exposes a caret but no enclosing notification
/// region, contiguous verified tray item rectangles can establish the
/// immediately preceding tray-control edge. Never hop across an
/// arbitrary empty interval, unknown control, or task-list button. The
/// result is only a proposed target; normal layout still checks every
/// occupied rectangle and positive left-side evidence.
fn adjacent_tray_cluster(
    bar: Rect,
    caret: Rect,
    tray_items: &[Rect],
    spacing_px: i32,
) -> Option<Rect> {
    if !bar.contains(caret) || spacing_px < 0 {
        return None;
    }
    let mut cluster = caret;
    loop {
        let prior = cluster;
        for &item in tray_items {
            if !bar.contains(item)
                || item.left >= cluster.left
                // A sibling must intersect the same horizontal tray row
                // (not a popup or another vertically independent control).
                || item.top >= caret.bottom
                || item.bottom <= caret.top
                || i64::from(item.right) + i64::from(spacing_px) < i64::from(cluster.left)
            {
                continue;
            }
            // Don't interpret a broad wrapper covering the caret as a
            // notification sibling. Only adjacent or slightly overlapping
            // interactive icon hitboxes are allowed.
            if i64::from(item.right) > i64::from(cluster.left) + i64::from(spacing_px) {
                continue;
            }
            let extended = Rect {
                left: item.left,
                top: cluster.top.min(item.top),
                right: cluster.right,
                bottom: cluster.bottom.max(item.bottom),
            };
            if extended.width() >= bar.width() / 2 {
                return None;
            }
            cluster = extended;
        }
        if prior == cluster {
            break;
        }
    }
    (cluster.left < caret.left).then_some(cluster)
}

/// A caret with adjacent occupied tray controls may leave no free space at
/// its exact left edge even though a corroborated enclosing notification
/// region begins farther left. In that case try the verified region edge,
/// never search arbitrary gaps elsewhere in the taskbar.
fn layout_preferred_anchors(
    taskbar: Rect,
    monitor: Rect,
    target: Rect,
    region: Option<Rect>,
    occupied: &[Rect],
    sizes_px: &[(i32, i32)],
    gap_px: i32,
) -> Result<(Rect, usize), AnchorFailure> {
    let first = layout_anchor_options(taskbar, monitor, target, occupied, sizes_px, gap_px);
    if first != Err(AnchorFailure::NoAvailableGap) {
        return first;
    }
    let Some(region) = region.filter(|region| {
        region.left < target.left
            && taskbar.contains(*region)
            && region.contains(target)
            && region.width() < taskbar.width() / 2
            && occupied.iter().any(|r| region.contains(*r) && *r != target)
    }) else {
        return first;
    };
    layout_anchor_options(taskbar, monitor, region, occupied, sizes_px, gap_px)
}

/// Conservative structural identities observed in Windows 11 UIA trees.
/// Require a matching shell process and actual cached children before
/// treating one as a container rather than an interactive custom control.
fn region_identity(class: &str, id: &str) -> bool {
    [
        "SystemTrayFrame",
        "SystemTray.SystemTrayFrame",
        "TrayNotifyWnd",
    ]
    .iter()
    .any(|x| class.eq_ignore_ascii_case(x) || id.eq_ignore_ascii_case(x))
}

fn structural_identity(class: &str, id: &str) -> bool {
    region_identity(class, id)
        || [
            "TaskbarFrame",
            "Taskbar.TaskbarFrame",
            // In UI Automation, some Windows 11 builds expose an
            // AutomationPeer class rather than the XAML frame name.
            // Still requires the same genuine shell PID, nonfocusable
            // state and actual cached child evidence below.
            "Taskbar.TaskbarFrameAutomationPeer",
            "Taskbar.TaskList",
            "TaskList",
        ]
        .iter()
        .any(|x| class.eq_ignore_ascii_case(x) || id.eq_ignore_ascii_case(x))
}

// UIA's group-role alone is not evidence that a region is empty. An
// unknown leaf pane, toolbar, or disabled menu may still occupy the gap;
// allow only actual grouping containers with a visible contained shell
// child, never focusable or foreign controls.
fn confirmed_structural(
    focusable: bool,
    shell_process: bool,
    group_role_or_known_identity: bool,
    visible_contained_shell_child: bool,
) -> bool {
    !focusable && shell_process && group_role_or_known_identity && visible_contained_shell_child
}

/// A child can extend a pixel beyond the parent or shell bar after
/// compositor clipping. Corroborate only the visible intersection with
/// the *already independently verified* taskbar, not an approximate or
/// extrapolated rectangle. This still requires actual child ancestry;
/// a separate overlapping UIA entry is never enough.
fn contained_visible_child(parent: Rect, child: Rect, bar: Rect) -> bool {
    if !bar.intersects(child) {
        return false;
    }
    let clipped = Rect {
        left: child.left.max(bar.left),
        top: child.top.max(bar.top),
        right: child.right.min(bar.right),
        bottom: child.bottom.min(bar.bottom),
    };
    parent.contains(clipped)
}

/// Diagnose a gap blocked only by an unverified broad shell wrapper.
/// The hypothetical layout is NEVER shown: it isolates inadequate
/// accessibility evidence from a truly occupied tray-side gap.
fn layout_with_evidence_diagnostic(
    taskbar: Rect,
    monitor: Rect,
    target: Rect,
    region: Option<Rect>,
    occupied: &[Rect],
    uncertain_wrappers: &[Rect],
    sizes_px: &[(i32, i32)],
    gap_px: i32,
) -> Result<(Rect, usize), AnchorFailure> {
    let result =
        layout_preferred_anchors(taskbar, monitor, target, region, occupied, sizes_px, gap_px);
    if result != Err(AnchorFailure::NoAvailableGap) || uncertain_wrappers.is_empty() {
        return result;
    }
    let controls: Vec<_> = occupied
        .iter()
        .copied()
        .filter(|r| !uncertain_wrappers.contains(r))
        .collect();
    if layout_preferred_anchors(
        taskbar, monitor, target, region, &controls, sizes_px, gap_px,
    )
    .is_ok()
    {
        Err(AnchorFailure::IncompleteEvidence)
    } else {
        result
    }
}

fn choose_target(
    taskbar: Rect,
    carets: &[Rect],
    region: Option<Rect>,
    occupied: &[Rect],
) -> Result<Rect, AnchorFailure> {
    let mut unique = Vec::new();
    for &rect in carets {
        if !taskbar.contains(rect) {
            continue;
        }
        if !unique.contains(&rect) {
            unique.push(rect);
        }
    }
    match unique.as_slice() {
        [only] => return Ok(*only),
        [] => {}
        _ => return Err(AnchorFailure::AmbiguousTarget),
    }
    // A native notification-region window corroborates actual UIA controls
    // inside it; reject a whole-bar or empty placeholder container.
    if let Some(region) = region.filter(|r| {
        taskbar.contains(*r)
            && r.width() < taskbar.width() / 2
            && occupied.iter().any(|control| r.contains(*control))
    }) {
        return Ok(region);
    }
    Err(AnchorFailure::MissingTarget)
}

#[cfg(windows)]
mod native {
    use super::*;
    use crate::design_tokens;
    use std::{
        mem::size_of,
        ptr::null_mut,
        time::{Duration, Instant},
    };
    use windows::{
        Win32::{
            Foundation::HWND as UiaHwnd,
            System::Com::{
                CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
                CoUninitialize,
            },
            UI::Accessibility::*,
        },
        core::Interface,
    };
    use windows_sys::{
        Win32::{
            Foundation::{HWND, RECT},
            Graphics::{
                Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
                Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromWindow},
            },
            UI::{
                HiDpi::GetDpiForWindow,
                Shell::{
                    ABM_GETSTATE, ABM_GETTASKBARPOS, ABS_AUTOHIDE, APPBARDATA, SHAppBarMessage,
                },
                WindowsAndMessaging::{
                    FindWindowExW, FindWindowW, GetClassNameW, GetForegroundWindow, GetShellWindow,
                    GetWindowRect, GetWindowThreadProcessId, IsWindowVisible,
                },
            },
        },
        w,
    };

    const MAX_CONTROLS: i32 = 512;
    const MAX_QUERY_AGE: Duration = Duration::from_millis(1400);

    struct ComApartment;
    impl ComApartment {
        fn enter() -> Result<Self, AnchorFailure> {
            unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok() }
                .map_err(|_| AnchorFailure::AccessibilityUnavailable)?;
            Ok(Self)
        }
    }
    impl Drop for ComApartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    struct Taskbar {
        hwnd: HWND,
        pid: u32,
        rect: Rect,
        window: Rect,
        visible_frame: Option<Rect>,
        monitor: Rect,
        work_area: Rect,
        dpi: u32,
    }

    fn win_rect(r: RECT) -> Rect {
        Rect {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        }
    }

    fn window_rect(hwnd: HWND) -> Option<Rect> {
        if hwnd.is_null() {
            return None;
        }
        let mut r = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut r) } == 0 {
            return None;
        }
        let r = win_rect(r);
        r.valid().then_some(r)
    }

    fn window_pid(hwnd: HWND) -> Option<u32> {
        if hwnd.is_null() {
            return None;
        }
        let mut pid = 0;
        if unsafe { GetWindowThreadProcessId(hwnd, &mut pid) } == 0 || pid == 0 {
            None
        } else {
            Some(pid)
        }
    }

    fn dwm_visible_frame(hwnd: HWND) -> Option<Rect> {
        let mut frame = RECT::default();
        let extended = unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS as u32,
                (&mut frame as *mut RECT).cast(),
                size_of::<RECT>() as u32,
            )
        };
        let rect = win_rect(frame);
        (extended >= 0 && rect.valid()).then_some(rect)
    }

    fn foreground_frame(taskbar: HWND, shell: HWND) -> Option<Rect> {
        let foreground = unsafe { GetForegroundWindow() };
        if foreground.is_null() || foreground == taskbar || foreground == shell {
            return None;
        }
        // Desktop WorkerW can fill the monitor after Show Desktop. It is
        // not a game/fullscreen app: require the same Shell process and
        // exact known desktop class before exempting it.
        if window_pid(foreground).is_some_and(|pid| Some(pid) == window_pid(shell)) {
            let mut name = [0u16; 64];
            let n = unsafe { GetClassNameW(foreground, name.as_mut_ptr(), name.len() as i32) };
            if n > 0
                && matches!(
                    String::from_utf16_lossy(&name[..n as usize]).as_str(),
                    "Progman" | "WorkerW"
                )
            {
                return None;
            }
        }
        visible_frame(dwm_visible_frame(foreground), window_rect(foreground))
    }

    /// Read-only taskbar geometry, corroborated by the genuine Shell window,
    /// official appbar position and its actual monitor bounds (the main
    /// shell bar can be moved to another display). Never register
    /// an appbar or send a state/position change to Windows.
    fn taskbar() -> Result<Taskbar, AnchorFailure> {
        let mut appbar = APPBARDATA {
            cbSize: size_of::<APPBARDATA>() as u32,
            ..Default::default()
        };
        if unsafe { SHAppBarMessage(ABM_GETSTATE, &mut appbar) } & ABS_AUTOHIDE as usize != 0 {
            return Err(AnchorFailure::AutoHide);
        }
        if unsafe { SHAppBarMessage(ABM_GETTASKBARPOS, &mut appbar) } == 0 {
            return Err(AnchorFailure::TaskbarUnavailable);
        }
        let rect = win_rect(appbar.rc);
        if !rect.valid() {
            return Err(AnchorFailure::InvalidGeometry);
        }
        if rect.width() <= rect.height() {
            return Err(AnchorFailure::UnsupportedOrientation);
        }
        let hwnd = unsafe { FindWindowW(w!("Shell_TrayWnd"), std::ptr::null()) };
        let shell = unsafe { GetShellWindow() };
        let pid = window_pid(hwnd).ok_or(AnchorFailure::TaskbarUnavailable)?;
        if window_pid(shell) != Some(pid) || unsafe { IsWindowVisible(hwnd) } == 0 {
            return Err(AnchorFailure::TaskbarUnavailable);
        }
        let actual = window_rect(hwnd).ok_or(AnchorFailure::InvalidGeometry)?;
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        if !(48..=768).contains(&dpi) {
            return Err(AnchorFailure::InvalidGeometry);
        }
        let mut monitor = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let mon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL) };
        if mon.is_null() || unsafe { GetMonitorInfoW(mon, &mut monitor) } == 0 {
            return Err(AnchorFailure::TaskbarUnavailable);
        }
        let work_area = win_rect(monitor.rcWork);
        let monitor = win_rect(monitor.rcMonitor);
        // A small per-monitor-aware frame difference is acceptable only
        // within both the official and actual taskbar rectangle.
        let tolerance = dpi_px(2, dpi);
        let (rect, visible_frame) = corroborated_taskbar_bounds(
            rect,
            actual,
            // The common path needs no extra compositor query.
            if corroborated_bar(rect, actual, monitor, tolerance).is_none() {
                dwm_visible_frame(hwnd)
            } else {
                None
            },
            monitor,
            tolerance,
        )
        .ok_or(AnchorFailure::InvalidGeometry)?;
        if !work_area_corroborates(rect, monitor, work_area, dpi_px(2, dpi)) {
            return Err(AnchorFailure::InvalidGeometry);
        }
        // A real foreground window filling the monitor takes priority over
        // the widget, including borderless games. Never force an overlay.
        if let Some(conflict) = foreground_conflict(foreground_frame(hwnd, shell), monitor, None) {
            return Err(conflict);
        }
        Ok(Taskbar {
            hwnd,
            pid,
            rect,
            window: actual,
            visible_frame,
            monitor,
            work_area,
            dpi,
        })
    }

    fn region(bar: Taskbar) -> Option<Rect> {
        // Legacy class is only corroboration; unknown builds must fail
        // closed if UIA doesn't expose the actual overflow caret.
        let hwnd =
            unsafe { FindWindowExW(bar.hwnd, null_mut(), w!("TrayNotifyWnd"), std::ptr::null()) };
        if window_pid(hwnd) != Some(bar.pid) || unsafe { IsWindowVisible(hwnd) } == 0 {
            return None;
        }
        window_rect(hwnd).filter(|r| bar.rect.contains(*r))
    }

    fn uia<T>(result: windows::core::Result<T>) -> Result<T, AnchorFailure> {
        result.map_err(|_| AnchorFailure::AccessibilityUnavailable)
    }

    struct ControlSnapshot {
        carets: Vec<Rect>,
        occupied: Vec<Rect>,
        regions: Vec<Rect>,
        uncertain_wrappers: Vec<Rect>,
        tray_items: Vec<Rect>,
    }

    fn controls(bar: Taskbar) -> Result<ControlSnapshot, AnchorFailure> {
        let _com = ComApartment::enter()?;
        let start = Instant::now();
        unsafe {
            let automation: IUIAutomation = uia(CoCreateInstance(
                &CUIAutomation8,
                None,
                CLSCTX_INPROC_SERVER,
            ))?;
            let limits: IUIAutomation2 = uia(automation.cast())?;
            uia(limits.SetConnectionTimeout(300))?;
            uia(limits.SetTransactionTimeout(750))?;
            let root = uia(automation.ElementFromHandle(UiaHwnd(bar.hwnd)))?;
            let condition = uia(automation.ControlViewCondition())?;
            let cache = uia(automation.CreateCacheRequest())?;
            uia(cache.SetAutomationElementMode(AutomationElementMode_None))?;
            // Match the same control view when obtaining cached children.
            uia(cache.SetTreeFilter(&condition))?;
            uia(cache.SetTreeScope(TreeScope(TreeScope_Element.0 | TreeScope_Children.0)))?;
            for id in [
                UIA_BoundingRectanglePropertyId,
                UIA_ControlTypePropertyId,
                UIA_IsOffscreenPropertyId,
                UIA_IsKeyboardFocusablePropertyId,
                UIA_AutomationIdPropertyId,
                UIA_ClassNamePropertyId,
                UIA_NamePropertyId,
                UIA_ProcessIdPropertyId,
            ] {
                uia(cache.AddProperty(id))?;
            }
            let elements = uia(root.FindAllBuildCache(TreeScope_Descendants, &condition, &cache))?;
            let count = uia(elements.Length())?;
            if count <= 0 || count > MAX_CONTROLS {
                return Err(AnchorFailure::IncompleteEvidence);
            }
            let mut carets = Vec::new();
            let mut occupied = Vec::new();
            let mut regions = Vec::new();
            let mut uncertain_wrappers = Vec::new();
            let mut tray_items = Vec::new();
            for i in 0..count {
                if start.elapsed() > MAX_QUERY_AGE {
                    return Err(AnchorFailure::AccessibilityUnavailable);
                }
                let element = uia(elements.GetElement(i))?;
                // Optional metadata may be unavailable on otherwise valid
                // Windows 11 provider elements. Missing offscreen proof is
                // treated conservatively as visible; missing bounds still
                // invalidate the whole occupancy observation.
                if element
                    .CachedIsOffscreen()
                    .is_ok_and(|hidden| hidden.as_bool())
                {
                    continue;
                }
                let r = uia(element.CachedBoundingRectangle())?;
                let rect = Rect {
                    left: r.left,
                    top: r.top,
                    right: r.right,
                    bottom: r.bottom,
                };
                if !bar.rect.intersects(rect) {
                    continue;
                }
                let role = element.CachedControlType().ok();
                let class = element
                    .CachedClassName()
                    .map(|s| s.to_string())
                    .unwrap_or_default();
                let id = element
                    .CachedAutomationId()
                    .map(|s| s.to_string())
                    .unwrap_or_default();
                let name = element
                    .CachedName()
                    .map(|s| s.to_string())
                    .unwrap_or_default();
                let shell_process = element.CachedProcessId().ok() == Some(bar.pid as i32);
                let focusable = element
                    .CachedIsKeyboardFocusable()
                    .ok()
                    .map(|value| value.as_bool());
                if caret_identity(
                    &class,
                    &id,
                    &name,
                    role == Some(UIA_ButtonControlTypeId),
                    shell_process,
                ) || (role == Some(UIA_CustomControlTypeId)
                    && custom_caret_identity(&class, &id, focusable == Some(true), shell_process))
                {
                    carets.push(rect);
                }
                if tray_item_identity(
                    &class,
                    &id,
                    role == Some(UIA_ButtonControlTypeId)
                        || (role == Some(UIA_CustomControlTypeId) && focusable == Some(true)),
                    shell_process,
                ) && bar.rect.contains(rect)
                {
                    tray_items.push(rect);
                }
                // Missing focus metadata cannot prove noninteractive space.
                let focusable = focusable.unwrap_or(true);
                let known_group = structural_identity(&class, &id);
                let grouping = known_group
                    || [
                        UIA_PaneControlTypeId,
                        UIA_GroupControlTypeId,
                        UIA_ToolBarControlTypeId,
                        UIA_ListControlTypeId,
                        UIA_WindowControlTypeId,
                        UIA_TreeControlTypeId,
                        UIA_TabControlTypeId,
                        UIA_MenuControlTypeId,
                    ]
                    .iter()
                    .any(|value| role == Some(*value));
                let child_evidence = if !focusable && shell_process && grouping {
                    // Cached children, not another remote provider query.
                    element.GetCachedChildren().ok().is_some_and(|children| {
                        children.Length().ok().is_some_and(|count| {
                            (1..=MAX_CONTROLS).contains(&count)
                                && (0..count).any(|i| {
                                    let Ok(child) = children.GetElement(i) else {
                                        return false;
                                    };
                                    let Ok(hidden) = child.CachedIsOffscreen() else {
                                        return false;
                                    };
                                    let Ok(r) = child.CachedBoundingRectangle() else {
                                        return false;
                                    };
                                    !hidden.as_bool()
                                        // A named shell structural container
                                        // can legitimately host task buttons
                                        // for separate application processes.
                                        // For an otherwise unknown grouping,
                                        // require a corroborating shell child.
                                        && (known_group || child.CachedProcessId().ok() == Some(bar.pid as i32))
                                        && contained_visible_child(rect, Rect {
                                            left: r.left,
                                            top: r.top,
                                            right: r.right,
                                            bottom: r.bottom,
                                        }, bar.rect)
                                })
                        })
                    })
                } else {
                    false
                };
                let structural =
                    confirmed_structural(focusable, shell_process, grouping, child_evidence);
                if structural && region_identity(&class, &id) && bar.rect.contains(rect) {
                    regions.push(rect);
                }
                // Unproven containers (including nonfocusable leaf panes,
                // lists and toolbars) are uncertain occupied space. Never
                // expose a guessed gap inside them.
                if !structural {
                    occupied.push(rect);
                    // A broad unclassified grouping may simply be a
                    // compositor wrapper; don't assume it has no hit area.
                    // Record its bounds only for fail-closed diagnostics,
                    // never to clear occupancy in a successful placement.
                    if shell_process
                        && !focusable
                        && grouping
                        && rect.width() >= bar.rect.width() / 2
                    {
                        uncertain_wrappers.push(rect);
                    }
                }
            }
            Ok(ControlSnapshot {
                carets,
                occupied,
                regions,
                uncertain_wrappers,
                tray_items,
            })
        }
    }

    /// Fast read-only Win32 check usable immediately before positioning our
    /// own window. Full background probing still verifies auto-hide state
    /// and accessibility occupancy. No cross-process provider or appbar
    /// message is issued here.
    pub fn anchor_still_safe(anchor: Anchor) -> bool {
        let hwnd = unsafe { FindWindowW(w!("Shell_TrayWnd"), std::ptr::null()) };
        let shell = unsafe { GetShellWindow() };
        if hwnd.is_null()
            || !anchor.same_shell(hwnd as usize, window_pid(hwnd), window_pid(shell))
            || unsafe { IsWindowVisible(hwnd) } == 0
            || unsafe { GetDpiForWindow(hwnd) } != anchor.dpi
        {
            return false;
        }
        let Some(window) = window_rect(hwnd) else {
            return false;
        };
        let mon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL) };
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if mon.is_null()
            || unsafe { GetMonitorInfoW(mon, &mut info) } == 0
            || !anchor.same_geometry(
                window,
                anchor
                    .taskbar_visible_frame
                    .and_then(|_| dwm_visible_frame(hwnd)),
                win_rect(info.rcMonitor),
                win_rect(info.rcWork),
            )
        {
            return false;
        }
        let slot = if anchor.floating
            && window_pid(unsafe { GetForegroundWindow() }) != Some(anchor.shell_pid)
        {
            None
        } else {
            Some(anchor.rect)
        };
        foreground_conflict(
            foreground_frame(hwnd, shell),
            win_rect(info.rcMonitor),
            slot,
        )
        .is_none()
    }

    fn dpi_px(dip: i32, dpi: u32) -> i32 {
        ((i64::from(dip) * i64::from(dpi) + 48) / 96).clamp(0, i64::from(i32::MAX)) as i32
    }

    /// UI Automation providers can block. Call on a dedicated background
    /// worker, never on a dashboard/UI/polling/rollback thread. No focus,
    /// invoke, click, event registration or foreign window mutation.
    pub fn find_anchor(
        desired_width_dip: i32,
        desired_height_dip: i32,
    ) -> Result<Anchor, AnchorFailure> {
        find_anchor_options(&[(desired_width_dip, desired_height_dip)]).map(|(anchor, _)| anchor)
    }

    // A separate opt-in fallback uses fresh official geometry, independently
    // of the accessibility tree. It stays within the existing work area.
    pub fn find_floating_anchor(sizes: &[(i32, i32)]) -> Result<(Anchor, usize), AnchorFailure> {
        if sizes.is_empty()
            || sizes.len() > MAX_ANCHOR_OPTIONS
            || sizes
                .iter()
                .any(|&(w, h)| !(1..=2048).contains(&w) || !(1..=512).contains(&h))
        {
            return Err(AnchorFailure::InvalidGeometry);
        }
        let bar = taskbar()?;
        let sizes_px: Vec<_> = sizes
            .iter()
            .map(|&(w, h)| (dpi_px(w, bar.dpi), dpi_px(h, bar.dpi)))
            .collect();
        // Use actual window geometry for clipping; don't cover even an
        // optical frame difference in the corroborated shell rectangle.
        let (rect, index) = floating_slot(
            bar.rect,
            bar.work_area,
            bar.monitor,
            &sizes_px,
            dpi_px(8, bar.dpi),
            dpi_px(2, bar.dpi),
        )
        .ok_or(AnchorFailure::NoAvailableGap)?;
        let anchor = Anchor {
            rect,
            dpi: bar.dpi,
            taskbar_hwnd: bar.hwnd as usize,
            floating: true,
            shell_pid: bar.pid,
            taskbar_window: bar.window,
            taskbar_visible_frame: bar.visible_frame,
            monitor: bar.monitor,
            work_area: bar.work_area,
        };
        if !anchor_still_safe(anchor) {
            return Err(AnchorFailure::Obscured);
        }
        Ok((anchor, index))
    }

    /// Try ordered size alternatives against one cached UIA snapshot, not
    /// multiple potentially inconsistent queries. The caller controls
    /// preference order (normally largest device strip to smallest).
    pub fn find_anchor_options(sizes: &[(i32, i32)]) -> Result<(Anchor, usize), AnchorFailure> {
        if sizes.is_empty()
            || sizes.len() > MAX_ANCHOR_OPTIONS
            || sizes
                .iter()
                .any(|&(w, h)| !(1..=2048).contains(&w) || !(1..=512).contains(&h))
        {
            return Err(AnchorFailure::InvalidGeometry);
        }
        let start = Instant::now();
        let bar = taskbar()?;
        let ControlSnapshot {
            carets,
            occupied,
            mut regions,
            uncertain_wrappers,
            tray_items,
        } = controls(bar)?;
        if let Some(legacy) = region(bar) {
            regions.push(legacy);
        }
        // Prefer the outer corroborated region if nested, rather than risk
        // sitting inside a larger notification area. Disjoint plausible
        // regions are ambiguous; a verified caret still takes precedence.
        regions.retain(|r| {
            bar.rect.contains(*r)
                && r.width() < bar.rect.width() / 2
                && occupied.iter().any(|c| r.contains(*c))
        });
        let fallback = regions
            .iter()
            .copied()
            .find(|r| regions.iter().all(|other| r.contains(*other)));
        if carets.is_empty() && !regions.is_empty() && fallback.is_none() {
            return Err(AnchorFailure::AmbiguousTarget);
        }
        let target = choose_target(bar.rect, &carets, fallback, &occupied)?;
        // If a genuine enclosing region was exposed, preserve its bounds;
        // never substitute a smaller guessed edge inside it. Only on a
        // caret-only provider may the verified adjacent icon cluster supply
        // the region fallback.
        let fallback = if regions.is_empty() && !carets.is_empty() {
            adjacent_tray_cluster(
                bar.rect,
                target,
                &tray_items,
                dpi_px(design_tokens::RELATED, bar.dpi),
            )
        } else {
            fallback
        };
        let sizes_px: Vec<_> = sizes
            .iter()
            .map(|&(w, h)| (dpi_px(w, bar.dpi), dpi_px(h, bar.dpi)))
            .collect();
        let (rect, index) = layout_with_evidence_diagnostic(
            bar.rect,
            bar.monitor,
            target,
            fallback,
            &occupied,
            &uncertain_wrappers,
            &sizes_px,
            dpi_px(design_tokens::MICRO, bar.dpi),
        )?;
        // Invalidate results if Explorer, monitor, DPI, appbar or foreground
        // changed while the cached accessibility query was in flight.
        if taskbar()? != bar || start.elapsed() > MAX_QUERY_AGE {
            return Err(AnchorFailure::InvalidGeometry);
        }
        if let Some(conflict) = foreground_conflict(
            foreground_frame(bar.hwnd, unsafe { GetShellWindow() }),
            bar.monitor,
            Some(rect),
        ) {
            return Err(conflict);
        }
        Ok((
            Anchor {
                rect,
                dpi: bar.dpi,
                taskbar_hwnd: bar.hwnd as usize,
                floating: false,
                shell_pid: bar.pid,
                taskbar_window: bar.window,
                taskbar_visible_frame: bar.visible_frame,
                monitor: bar.monitor,
                work_area: bar.work_area,
            },
            index,
        ))
    }
}

#[cfg(windows)]
pub use native::{anchor_still_safe, find_anchor, find_anchor_options, find_floating_anchor};

#[cfg(test)]
mod tests {
    use super::*;
    fn r(l: i32, t: i32, x: i32, b: i32) -> Rect {
        Rect {
            left: l,
            top: t,
            right: x,
            bottom: b,
        }
    }
    const MON: Rect = Rect {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1080,
    };
    const WORK: Rect = Rect {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1032,
    };
    const BAR: Rect = Rect {
        left: 0,
        top: 1032,
        right: 1920,
        bottom: 1080,
    };

    #[test]
    fn independent_bar_bounds_may_disagree_only_within_small_tolerance() {
        assert_eq!(
            corroborated_bar(BAR, r(-1, 1033, 1921, 1081), MON, 2),
            Some(r(0, 1033, 1920, 1080))
        );
        assert_eq!(corroborated_bar(BAR, r(0, 1000, 1920, 1080), MON, 2), None);
        assert_eq!(corroborated_bar(BAR, r(0, 1078, 1920, 1126), MON, 2), None);
        assert_eq!(
            corroborated_bar(r(0, 1000, 1920, 1048), r(0, 1000, 1920, 1048), MON, 2),
            None
        );
        assert!(structural_identity("Taskbar.TaskbarFrame", ""));
        assert!(region_identity("", "SystemTrayFrame"));
        assert!(!structural_identity("Custom", "OverflowButton"));
    }

    #[test]
    fn compositor_frame_can_corroborate_official_bar_without_relaxing_geometry() {
        let window = r(-8, 1024, 1928, 1088);
        assert_eq!(
            corroborated_taskbar_bounds(BAR, window, Some(BAR), MON, 2),
            Some((BAR, Some(BAR)))
        );
        // A frame outside the genuine shell window or disagreeing with the
        // independently observed appbar is never evidence.
        assert_eq!(
            corroborated_taskbar_bounds(BAR, r(0, 1040, 1920, 1080), Some(BAR), MON, 2),
            None
        );
        assert_eq!(
            corroborated_taskbar_bounds(BAR, window, Some(r(0, 1048, 1920, 1080)), MON, 2),
            None
        );
        assert_eq!(corroborated_taskbar_bounds(BAR, window, None, MON, 2), None);
        // Preserve cheaper direct corroboration where it already works.
        assert_eq!(
            corroborated_taskbar_bounds(BAR, BAR, None, MON, 2),
            Some((BAR, None))
        );
        let anchor = Anchor {
            rect: r(1498, 1040, 1586, 1072),
            dpi: 96,
            taskbar_hwnd: 1,
            floating: false,
            shell_pid: 42,
            taskbar_window: window,
            taskbar_visible_frame: Some(BAR),
            monitor: MON,
            work_area: WORK,
        };
        assert!(anchor.same_geometry(window, Some(BAR), MON, WORK));
        assert!(!anchor.same_geometry(window, None, MON, WORK));
        assert!(!anchor.same_geometry(window, Some(r(0, 1034, 1920, 1080)), MON, WORK));
    }

    #[test]
    fn optical_bar_clipping_does_not_disable_valid_floating_fallback() {
        let clipped = r(0, 1033, 1920, 1079);
        assert_eq!(
            floating_slot(clipped, WORK, MON, &[(96, 36)], 8, 2),
            Some((r(1816, 988, 1912, 1024), 0))
        );
        assert!(floating_slot(clipped, MON, MON, &[(96, 36)], 8, 2).is_none());
        assert!(floating_slot(r(0, 1000, 1920, 1048), WORK, MON, &[(96, 36)], 8, 2).is_none());
    }

    #[test]
    fn clipped_child_requires_real_visible_containment_and_peer_identity() {
        let parent = BAR;
        assert!(contained_visible_child(parent, r(-1, 1031, 120, 1081), BAR));
        assert!(!contained_visible_child(
            r(90, 1032, 200, 1080),
            r(60, 1032, 120, 1080),
            BAR
        ));
        assert!(!contained_visible_child(parent, r(0, 900, 100, 1000), BAR));
        assert!(structural_identity(
            "Taskbar.TaskbarFrameAutomationPeer",
            ""
        ));
        assert!(!structural_identity(
            "Unknown.TaskbarFrameAutomationPeer",
            ""
        ));
        assert!(!confirmed_structural(false, true, true, false));
        assert!(!confirmed_structural(false, false, true, true));
    }

    #[test]
    fn broad_uncertain_wrapper_is_not_an_available_gap() {
        let caret = r(1590, 1038, 1630, 1074);
        let left = r(800, 1034, 1400, 1078);
        let wrapper = r(0, 1032, 1800, 1080);
        assert_eq!(
            layout_with_evidence_diagnostic(
                BAR,
                MON,
                caret,
                None,
                &[left, caret, wrapper],
                &[wrapper],
                &[(88, 32)],
                4
            ),
            Err(AnchorFailure::IncompleteEvidence)
        );
        let actual_blocker = r(1490, 1034, 1550, 1078);
        assert_eq!(
            layout_with_evidence_diagnostic(
                BAR,
                MON,
                caret,
                None,
                &[left, caret, wrapper, actual_blocker],
                &[wrapper],
                &[(88, 32)],
                4
            ),
            Err(AnchorFailure::NoAvailableGap)
        );
    }

    #[test]
    fn adjacent_tray_peer_cluster_establishes_left_edge_without_frame() {
        let caret = r(1590, 1038, 1630, 1074);
        let sibling = r(1530, 1038, 1588, 1074);
        let sibling2 = r(1490, 1038, 1528, 1074);
        let far = r(1390, 1038, 1430, 1074);
        let cluster = adjacent_tray_cluster(BAR, caret, &[sibling2, far, sibling], 8).unwrap();
        assert_eq!(cluster, r(1490, 1038, 1630, 1074));
        assert!(adjacent_tray_cluster(BAR, caret, &[far], 8).is_none());
        assert!(adjacent_tray_cluster(BAR, caret, &[BAR], 8).is_none());
        assert!(adjacent_tray_cluster(BAR, caret, &[r(1530, 1032, 1588, 1037)], 8).is_none());
        let left = r(700, 1034, 1350, 1078);
        let occupied = [left, sibling2, sibling, caret];
        assert_eq!(
            layout_preferred_anchors(BAR, MON, caret, None, &occupied, &[(88, 32)], 4),
            Err(AnchorFailure::NoAvailableGap)
        );
        assert_eq!(
            layout_preferred_anchors(BAR, MON, caret, Some(cluster), &occupied, &[(88, 32)], 4),
            Ok((r(1398, 1040, 1486, 1072), 0))
        );
        // Every unknown control remains an obstruction even though an
        // independently recognized cluster establishes a candidate edge.
        assert_eq!(
            layout_preferred_anchors(
                BAR,
                MON,
                caret,
                Some(cluster),
                &[left, sibling2, sibling, caret, far],
                &[(88, 32)],
                4
            ),
            Err(AnchorFailure::NoAvailableGap)
        );
        assert!(tray_item_identity(
            "SystemTray.NotifyIconView",
            "NotifyItemIcon",
            true,
            true
        ));
        assert!(!tray_item_identity("Button", "NotifyItemIcon", true, true));
        assert!(!tray_item_identity(
            "SystemTray.NotifyIconView",
            "Other",
            true,
            true
        ));
        assert!(!tray_item_identity(
            "SystemTray.NotifyIconView",
            "NotifyItemIcon",
            true,
            false
        ));
        assert!(!tray_item_identity(
            "SystemTray.NotifyIconView",
            "NotifyItemIcon",
            false,
            true
        ));
    }

    #[test]
    fn actual_monitor_and_reserved_work_area_are_independent_evidence() {
        assert!(work_area_corroborates(BAR, MON, WORK, 2));
        assert!(work_area_corroborates(BAR, MON, r(0, 0, 1920, 1034), 2));
        assert!(!work_area_corroborates(BAR, MON, r(0, 0, 1920, 1035), 2));
        assert!(!work_area_corroborates(BAR, MON, MON, 2)); // auto-hide
        // Main notification bar may live on a non-primary, negative-origin
        // display. Only actual HWND/appbar/monitor agreement matters.
        let monitor = r(-2560, -1440, 0, 0);
        let bar = r(-2560, -1440, 0, -1380);
        let work = r(-2560, -1380, 0, 0);
        assert_eq!(corroborated_bar(bar, bar, monitor, 2), Some(bar));
        assert!(work_area_corroborates(bar, monitor, work, 2));
        assert!(!work_area_corroborates(bar, monitor, monitor, 2));
        assert!(!work_area_corroborates(bar, monitor, WORK, 2));
    }

    #[test]
    fn foreground_visible_frame_ignores_invisible_resize_border_not_fullscreen() {
        let thin_bar = r(0, 1076, 1920, 1080);
        let real_maximized = r(0, 0, 1920, 1076);
        let invisible_border = r(-8, -8, 1928, 1084);
        assert!(invisible_border.contains(MON));
        let frame = visible_frame(Some(real_maximized), Some(invisible_border)).unwrap();
        assert!(!frame.contains(MON));
        assert!(!frame.intersects(thin_bar));
        assert!(
            visible_frame(Some(MON), Some(invisible_border))
                .unwrap()
                .contains(MON)
        );
        assert!(
            visible_frame(None, Some(invisible_border))
                .unwrap()
                .contains(MON)
        );
        assert_eq!(
            visible_frame(Some(Rect::default()), Some(invisible_border)),
            Some(invisible_border)
        );
        // A shell popup or other foreground app overlapping only the widget
        // should still suppress it, even if it isn't fullscreen.
        let slot = Some(r(1498, 1040, 1586, 1072));
        assert_eq!(
            foreground_conflict(Some(r(1500, 900, 1900, 1080)), MON, slot),
            Some(AnchorFailure::Obscured)
        );
        assert_eq!(
            foreground_conflict(Some(r(0, 0, 1920, 1032)), MON, slot),
            None
        );
        assert_eq!(
            foreground_conflict(Some(MON), MON, slot),
            Some(AnchorFailure::Fullscreen)
        );
        assert_eq!(foreground_conflict(None, MON, slot), None);
        assert_eq!(
            visible_frame(Some(r(2500, 0, 2600, 100)), Some(invisible_border)),
            Some(r(-8, -8, 2600, 1084))
        );
    }

    #[test]
    fn floating_fallback_stays_in_work_area_and_tries_smaller_sizes() {
        let (slot, i) = floating_slot(BAR, WORK, MON, &[(3000, 32), (96, 36)], 8, 2).unwrap();
        assert_eq!(i, 1);
        assert_eq!(slot, r(1816, 988, 1912, 1024));
        assert!(WORK.contains(slot) && !BAR.intersects(slot));
        let top = r(0, 0, 1920, 48);
        let work = r(0, 48, 1920, 1080);
        assert_eq!(
            floating_slot(top, work, MON, &[(96, 36)], 8, 2),
            Some((r(1816, 56, 1912, 92), 0))
        );
        assert!(floating_slot(BAR, WORK, MON, &[(1920, 36)], 8, 2).is_none());
        assert!(
            floating_slot(
                r(0, 0, 48, 1080),
                r(48, 0, 1920, 1080),
                MON,
                &[(96, 36)],
                8,
                2
            )
            .is_none()
        );
    }

    #[test]
    fn a_moved_or_resized_bar_invalidates_cached_gap_even_when_it_contains_it() {
        let anchor = Anchor {
            rect: r(1498, 1040, 1586, 1072),
            dpi: 96,
            taskbar_hwnd: 1,
            floating: false,
            shell_pid: 42,
            taskbar_window: BAR,
            taskbar_visible_frame: None,
            monitor: MON,
            work_area: WORK,
        };
        assert!(anchor.same_geometry(BAR, None, MON, WORK));
        assert!(!anchor.same_geometry(BAR, None, MON, MON)); // auto-hide/work-area change
        // All three changed geometries still contain the old overlay.
        for changed in [
            r(0, 1024, 1920, 1080),
            r(8, 1032, 1920, 1080),
            r(0, 1032, 1916, 1080),
        ] {
            assert!(changed.contains(anchor.rect));
            assert!(!anchor.same_geometry(changed, None, MON, WORK));
        }
        let larger_monitor = r(0, 0, 1920, 1200);
        assert!(larger_monitor.contains(anchor.rect));
        assert!(!anchor.same_geometry(BAR, None, larger_monitor, WORK));
    }

    #[test]
    fn cached_placement_rejects_reused_taskbar_handle_after_shell_restart() {
        let anchor = Anchor {
            rect: r(1498, 1040, 1586, 1072),
            dpi: 96,
            taskbar_hwnd: 1,
            floating: false,
            shell_pid: 42,
            taskbar_window: BAR,
            taskbar_visible_frame: None,
            monitor: MON,
            work_area: WORK,
        };
        assert!(anchor.same_shell(1, Some(42), Some(42)));
        assert!(!anchor.same_shell(1, Some(43), Some(43)));
        assert!(!anchor.same_shell(1, Some(42), Some(43)));
        assert!(!anchor.same_shell(2, Some(42), Some(42)));
        assert!(!anchor.same_shell(1, None, None));
    }

    #[test]
    fn unknown_leaf_group_blocks_gap_instead_of_implying_space() {
        let caret = r(1590, 1038, 1630, 1074);
        let leaf_group = r(1510, 1038, 1550, 1074);
        assert!(!confirmed_structural(false, true, true, false));
        let occupied = [r(800, 1034, 1400, 1078), caret, leaf_group];
        assert_eq!(
            layout_anchor(BAR, MON, caret, &occupied, 88, 32, 4),
            Err(AnchorFailure::NoAvailableGap)
        );
        assert!(confirmed_structural(false, true, true, true));
        assert!(!confirmed_structural(true, true, true, true));
        assert!(!confirmed_structural(false, false, true, true));
        assert!(!confirmed_structural(false, true, false, true));
    }

    #[test]
    fn left_of_actual_caret_not_screen_edge() {
        let caret = r(1590, 1038, 1630, 1074);
        let occupied = [r(800, 1034, 1480, 1078), caret, r(1640, 1034, 1900, 1078)];
        assert_eq!(
            layout_anchor(BAR, MON, caret, &occupied, 88, 32, 4),
            Ok(r(1498, 1040, 1586, 1072))
        );
        let moved = r(1710, 1038, 1750, 1074);
        let occupied = [r(800, 1034, 1480, 1078), moved];
        assert_eq!(
            layout_anchor(BAR, MON, moved, &occupied, 88, 32, 4),
            Ok(r(1618, 1040, 1706, 1072))
        );
    }

    #[test]
    fn one_observation_prefers_first_fitting_device_strip() {
        let caret = r(1590, 1038, 1630, 1074);
        let occupied = [r(800, 1034, 1480, 1078), caret];
        // Only 106 pixels immediately left of the verified caret fit,
        // including both clearances. The first alternative fits exactly.
        assert_eq!(
            layout_anchor_options(
                BAR,
                MON,
                caret,
                &occupied,
                &[(240, 32), (102, 32), (88, 32)],
                4
            ),
            Ok((r(1484, 1040, 1586, 1072), 1))
        );
        assert_eq!(
            layout_anchor_options(BAR, MON, caret, &occupied, &[(88, 64), (88, 32)], 4),
            Ok((r(1498, 1040, 1586, 1072), 1))
        );
        assert_eq!(
            layout_anchor_options(BAR, MON, caret, &occupied, &[(88, 32), (102, 32)], 4),
            Ok((r(1498, 1040, 1586, 1072), 0))
        );
        assert_eq!(
            layout_anchor_options(BAR, MON, caret, &occupied, &[(240, 32), (120, 32)], 4),
            Err(AnchorFailure::NoAvailableGap)
        );
    }

    #[test]
    fn caret_can_use_corroborated_enclosing_region_when_adjacent_icons_fill_its_gap() {
        let caret = r(1590, 1038, 1630, 1074);
        let region = r(1500, 1032, 1910, 1080);
        let sibling = r(1530, 1038, 1588, 1074);
        let occupied = [
            r(800, 1034, 1400, 1078),
            sibling,
            caret,
            r(1640, 1034, 1900, 1078),
        ];
        assert_eq!(
            layout_preferred_anchors(BAR, MON, caret, Some(region), &occupied, &[(84, 32)], 4),
            Ok((r(1412, 1040, 1496, 1072), 0))
        );
        for invalid in [None, Some(r(1490, 1032, 1550, 1080)), Some(BAR)] {
            assert_eq!(
                layout_preferred_anchors(BAR, MON, caret, invalid, &occupied, &[(84, 32)], 4),
                Err(AnchorFailure::NoAvailableGap)
            );
        }
        let blocked = [
            occupied[0],
            occupied[1],
            occupied[2],
            occupied[3],
            r(1450, 1034, 1480, 1078),
        ];
        assert_eq!(
            layout_preferred_anchors(BAR, MON, caret, Some(region), &blocked, &[(84, 32)], 4),
            Err(AnchorFailure::NoAvailableGap)
        );
    }

    #[test]
    fn custom_caret_requires_two_exact_independent_identity_fields_and_interactive_shell_role() {
        assert!(custom_caret_identity(
            "SystemTray.ChevronIconView",
            "SystemTrayIcon",
            true,
            true
        ));
        assert!(!custom_caret_identity(
            "SystemTray.ChevronIconView",
            "SystemTrayIcon",
            false,
            true
        ));
        assert!(!custom_caret_identity(
            "SystemTray.ChevronIconView",
            "SystemTrayIcon",
            true,
            false
        ));
        assert!(!custom_caret_identity(
            "SystemTray.ChevronIconView",
            "Other",
            true,
            true
        ));
        assert!(!custom_caret_identity(
            "Other",
            "SystemTrayIcon",
            true,
            true
        ));
    }

    #[test]
    fn smaller_sizes_cannot_bypass_invalid_or_incomplete_evidence() {
        let caret = r(1590, 1038, 1630, 1074);
        let occupied = [r(800, 1034, 1480, 1078), caret];
        assert_eq!(
            layout_anchor_options(BAR, MON, caret, &[caret], &[(240, 32), (88, 32)], 4),
            Err(AnchorFailure::IncompleteEvidence)
        );
        assert_eq!(
            layout_anchor_options(
                BAR,
                MON,
                r(1900, 1038, 1930, 1074),
                &occupied,
                &[(240, 32), (88, 32)],
                4
            ),
            Err(AnchorFailure::InvalidGeometry)
        );
        assert_eq!(
            layout_anchor_options(BAR, MON, caret, &occupied, &[(88, 32), (-1, 32)], 4),
            Err(AnchorFailure::InvalidGeometry)
        );
        assert_eq!(
            layout_anchor_options(
                BAR,
                MON,
                caret,
                &occupied,
                &[(88, 32); MAX_ANCHOR_OPTIONS + 1],
                4
            ),
            Err(AnchorFailure::InvalidGeometry)
        );
        assert_eq!(
            layout_anchor_options(BAR, MON, caret, &occupied, &[], 4),
            Err(AnchorFailure::InvalidGeometry)
        );
    }

    #[test]
    fn refuses_overlaps_and_incomplete_evidence() {
        let caret = r(1590, 1038, 1630, 1074);
        for blocked in [
            r(1490, 1036, 1510, 1076),
            r(1494, 1036, 1497, 1076),
            r(1587, 1036, 1590, 1076),
        ] {
            assert_eq!(
                layout_anchor(
                    BAR,
                    MON,
                    caret,
                    &[r(800, 1034, 1400, 1078), blocked, caret],
                    88,
                    32,
                    4
                ),
                Err(AnchorFailure::NoAvailableGap)
            );
        }
        assert_eq!(
            layout_anchor(BAR, MON, caret, &[caret], 88, 32, 4),
            Err(AnchorFailure::IncompleteEvidence)
        );
    }

    #[test]
    fn negative_desktop_coordinates_top_taskbar_and_resize_are_preserved() {
        let mon = r(-2560, -1440, 0, 0);
        let bar = r(-2560, -1440, 0, -1380);
        let caret = r(-400, -1433, -360, -1387);
        let occupied = [r(-2500, -1440, -650, -1380), caret];
        assert_eq!(
            layout_anchor(bar, mon, caret, &occupied, 132, 48, 6),
            Ok(r(-538, -1434, -406, -1386))
        );
        let narrow = r(-480, -1440, 0, -1380);
        assert_eq!(
            layout_anchor(narrow, mon, caret, &occupied, 132, 48, 6),
            Err(AnchorFailure::IncompleteEvidence)
        );
    }

    #[test]
    fn bad_dimensions_clipping_vertical_and_extreme_inputs_fail_closed() {
        let caret = r(1590, 1038, 1630, 1074);
        let busy = [r(800, 1034, 1400, 1078), caret];
        assert_eq!(
            layout_anchor(BAR, MON, caret, &busy, 88, 64, 4),
            Err(AnchorFailure::NoAvailableGap)
        );
        assert_eq!(
            layout_anchor(BAR, MON, r(1900, 1038, 1930, 1074), &busy, 88, 32, 4),
            Err(AnchorFailure::InvalidGeometry)
        );
        let bar = r(0, 0, 48, 1080);
        assert_eq!(
            layout_anchor(bar, MON, r(6, 400, 42, 440), &[], 88, 32, 4),
            Err(AnchorFailure::UnsupportedOrientation)
        );
        assert_eq!(
            layout_anchor(BAR, MON, caret, &busy, i32::MAX, 32, i32::MAX),
            Err(AnchorFailure::NoAvailableGap)
        );
        assert_eq!(
            layout_anchor(BAR, MON, caret, &busy, -88, 32, 4),
            Err(AnchorFailure::InvalidGeometry)
        );
    }

    #[test]
    fn identity_is_narrow_and_does_not_need_english_when_class_is_known() {
        assert!(caret_identity(
            "SystemTray.ChevronIconView",
            "SystemTrayIcon",
            "非表示のインジケーター",
            true,
            true
        ));
        assert!(caret_identity(
            "Button",
            "SystemTrayIcon",
            "Show hidden icons",
            true,
            true
        ));
        assert!(!caret_identity(
            "Button",
            "OverflowButton",
            "Overflow",
            true,
            true
        ));
        assert!(!caret_identity(
            "Button",
            "SystemTrayIcon",
            "Show hidden icons fake",
            true,
            true
        ));
        assert!(!caret_identity("ChevronIconView", "", "", true, false));
        assert!(!caret_identity("ChevronIconView", "", "", false, true));
    }

    #[test]
    fn fallback_region_requires_positive_evidence_and_ambiguity_refuses() {
        let region = r(1600, 1032, 1920, 1080);
        let item = r(1700, 1036, 1760, 1076);
        let caret = r(1603, 1036, 1640, 1076);
        assert_eq!(choose_target(BAR, &[], Some(region), &[item]), Ok(region));
        assert_eq!(
            choose_target(BAR, &[], Some(region), &[]),
            Err(AnchorFailure::MissingTarget)
        );
        assert_eq!(
            choose_target(BAR, &[], Some(BAR), &[item]),
            Err(AnchorFailure::MissingTarget)
        );
        assert_eq!(
            choose_target(BAR, &[caret, caret], Some(region), &[item]),
            Ok(caret)
        );
        assert_eq!(
            choose_target(BAR, &[caret, item], Some(region), &[item]),
            Err(AnchorFailure::AmbiguousTarget)
        );
    }
}
