//! A separately owned native non-activating widget, never a shell child.
//! Placement is a fresh verified observation from taskbar_anchor; do not
//! manufacture a taskbar slot or move/reparent any shell HWND.
use crate::design_tokens as dt;
use crate::peripherals::DeviceCategory;
use std::time::{Duration, Instant};

// Compact category + numeric readback. Retain room for the widest ~100%
// estimate in the system value font; the redundant meter is omitted.
pub const WIDTH_DIP: i32 = 24 * dt::UNIT;
pub const MAX_VISIBLE: usize = 4;
pub const MORE_DIP: i32 = 12 * dt::UNIT;
pub const HEIGHT_DIP: i32 = 8 * dt::UNIT;
const GLYPH_DIP: i32 = 5 * dt::UNIT;
const READING_MAX_AGE: Duration = Duration::from_secs(180);
const ANCHOR_MAX_AGE: Duration = Duration::from_millis(2500);
const FALLBACK_PROBE_INTERVAL: Duration = Duration::from_secs(5);
// Retry a failed/unavailable inline slot less aggressively. Never lengthen
// an active strip's geometry evidence or defer an explicit invalidation.
fn unplaced_probe_delay(failures: u8) -> Duration {
    FALLBACK_PROBE_INTERVAL
        .saturating_mul(1 << failures.saturating_sub(1).min(3))
        .min(Duration::from_secs(30))
}

const FALLBACK_RETRY_INTERVAL: Duration = Duration::from_secs(2);
const FALLBACK_HEARTBEAT: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct StripLayout {
    visible: usize,
    show_more: bool,
    width: i32,
    height: i32,
}
fn scaled_dip(dip: i32, text_scale: u32) -> i32 {
    let scale = text_scale.clamp(100, 225) as i32;
    ((dip * scale + 100 * dt::UNIT - 1) / (100 * dt::UNIT)) * dt::UNIT
}
// Candidates are descending width, at most 8. Prefer more devices, then
// explicit overflow count. A narrower no-marker fallback still exposes the
// number hidden in the accessible caption and Devices availability label.
fn strip_options(total: usize, text_scale: u32) -> Vec<StripLayout> {
    let mut choices = Vec::new();
    for visible in (1..=total.min(MAX_VISIBLE)).rev() {
        for show_more in [true, false] {
            if show_more && visible == total {
                continue;
            }
            let width = visible as i32 * WIDTH_DIP + if show_more { MORE_DIP } else { 0 };
            choices.push(StripLayout {
                visible,
                show_more,
                width: scaled_dip(width, text_scale),
                height: scaled_dip(HEIGHT_DIP, text_scale),
            });
        }
    }
    choices
}
fn strip_status(visible: usize, total: usize) -> String {
    if total == 0 {
        "No devices selected for the taskbar.".into()
    } else if visible < total && visible == MAX_VISIBLE {
        format!("Showing {visible} of {total} selected; widget displays up to {MAX_VISIBLE}.")
    } else if visible < total {
        format!("Showing {visible} of {total} selected; not enough taskbar space.")
    } else {
        "Taskbar battery visible.".into()
    }
}
fn current_percent(p: Option<u8>, age: Option<Duration>) -> Option<u8> {
    p.filter(|n| *n <= 100 && age.is_some_and(|age| age < READING_MAX_AGE))
}
fn observation_is_fresh(epoch: u64, current: u64, age: Duration) -> bool {
    epoch == current && age < ANCHOR_MAX_AGE
}
fn percent_label(p: Option<u8>, estimated: bool) -> String {
    p.filter(|n| *n <= 100).map_or_else(
        || "?".into(),
        |n| format!("{}{n}%", if estimated { "~" } else { "" }),
    )
}

// Native notification-area presentation has one compact level glyph; exact
// device names/categories and percentages are always in its bounded tooltip.
#[derive(Clone, Debug, Eq, PartialEq)]
struct FallbackPresentation {
    level: Option<u8>,
    category: DeviceCategory,
    tooltip: String,
}

// A purpose-made 16px tray raster, not a scaled-down strip. The upper
// silhouette identifies the device; a high-contrast gauge below indicates
// the level. Exact/estimated readbacks remain in the native tooltip.
fn tray_pixels(category: DeviceCategory, level: Option<u8>) -> [u32; 256] {
    let rows: [u16; 10] = match category {
        DeviceCategory::Mouse => [
            0x03c0, 0x07e0, 0x0660, 0x0660, 0x07e0, 0x07e0, 0x07e0, 0x07e0, 0x03c0, 0x0180,
        ],
        DeviceCategory::Keyboard => [
            0, 0, 0x3ffc, 0x3ffc, 0x2924, 0x3ffc, 0x2924, 0x3ffc, 0x2814, 0x3ffc,
        ],
        DeviceCategory::Headset => [
            0x03c0, 0x0e70, 0x1830, 0x1010, 0x3018, 0x783c, 0x783c, 0x783c, 0x3018, 0x0038,
        ],
        DeviceCategory::Controller => [
            0, 0x0ff0, 0x1ff8, 0x372c, 0x23f4, 0x772e, 0x7ffe, 0x7ffe, 0x380c, 0x1008,
        ],
        DeviceCategory::Other => [
            0, 0x0ff0, 0x1998, 0x318c, 0x366c, 0x366c, 0x318c, 0x1998, 0x0ff0, 0,
        ],
    };
    let mut pixels = [0; 256];
    let ink = |x: i32, y: i32| {
        (0..16).contains(&x)
            && (1..11).contains(&y)
            && rows[(y - 1) as usize] & (1 << (15 - x)) != 0
    };
    // Leave a complete outline even on the first/last scanline.
    for y in 0..12 {
        for x in 0..16 {
            let near = (-1..=1).any(|dy| (-1..=1).any(|dx| ink(x + dx, y + dy)));
            pixels[(y * 16 + x) as usize] = if ink(x, y) {
                0xffffffff
            } else if near {
                0xff000000
            } else {
                0
            };
        }
    }
    for y in 12..16 {
        for x in 0..16 {
            // Opposite-polarity horizontal borders keep a visible gauge
            // even at 0% or 100% on both light and dark taskbars.
            pixels[y * 16 + x] = if y == 15 {
                0xffffffff
            } else if y == 12 || x == 0 || x == 15 {
                0xff000000
            } else {
                0xff202020
            };
        }
    }
    match level.filter(|&n| n <= 100) {
        Some(n) => {
            let filled = (14 * usize::from(n) + 50) / 100;
            for y in 13..15 {
                for x in 1..=14 {
                    pixels[y * 16 + x] = if x <= filled { 0xffffffff } else { 0xff202020 };
                }
            }
        }
        None => {
            for x in [5, 7, 9, 11] {
                pixels[13 * 16 + x] = 0xffffffff;
                pixels[14 * 16 + x] = 0xffffffff;
            }
        }
    }
    pixels
}

#[derive(Default)]
struct FallbackLifecycle {
    presented: Option<FallbackPresentation>,
    verified_at: Option<Instant>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FallbackAction {
    Add,
    Modify,
    Delete,
    None,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FallbackResult {
    Unchanged,
    Registered { added: bool },
    Removed,
    Failed,
}

impl FallbackLifecycle {
    fn action(&self, desired: Option<&FallbackPresentation>) -> FallbackAction {
        match (&self.presented, desired) {
            (None, Some(_)) => FallbackAction::Add,
            (Some(old), Some(next)) if old != next => FallbackAction::Modify,
            (Some(_), None) => FallbackAction::Delete,
            _ => FallbackAction::None,
        }
    }

    fn action_at(&self, desired: Option<&FallbackPresentation>, now: Instant) -> FallbackAction {
        let action = self.action(desired);
        if action == FallbackAction::None && desired.is_some() && self.heartbeat_due(now) {
            FallbackAction::Modify
        } else {
            action
        }
    }

    fn heartbeat_due(&self, now: Instant) -> bool {
        self.verified_at
            .is_none_or(|verified| now.saturating_duration_since(verified) >= FALLBACK_HEARTBEAT)
    }

    fn accepted(&mut self, desired: Option<FallbackPresentation>) {
        self.accepted_at(desired, Instant::now());
    }

    fn accepted_at(&mut self, desired: Option<FallbackPresentation>, now: Instant) {
        self.verified_at = desired.as_ref().map(|_| now);
        self.presented = desired;
    }

    fn restart(&mut self) {
        self.presented = None;
        self.verified_at = None;
    }

    // The same reconciliation logic drives actual Shell_NotifyIcon calls
    // and mock adapters. A false MODIFY can mean the registration vanished
    // (Explorer restart or notification-area reset), not that DELETE will
    // succeed. Retry ADD with the *same* HWND/uID. Conversely a false ADD
    // may be a still-existing registration; recover with MODIFY. Neither
    // operation targets a second identity. Only confirmed DELETE makes an
    // existing icon absent for overlay-placement purposes.
    fn reconcile(
        &mut self,
        desired: Option<FallbackPresentation>,
        now: Instant,
        mut call: impl FnMut(FallbackAction) -> bool,
    ) -> FallbackResult {
        let action = self.action_at(desired.as_ref(), now);
        match action {
            FallbackAction::None => FallbackResult::Unchanged,
            FallbackAction::Delete => {
                if call(action) {
                    self.accepted_at(None, now);
                    FallbackResult::Removed
                } else {
                    self.verified_at = None;
                    FallbackResult::Failed
                }
            }
            FallbackAction::Add | FallbackAction::Modify => {
                let other = if action == FallbackAction::Add {
                    FallbackAction::Modify
                } else {
                    FallbackAction::Add
                };
                let accepted = if call(action) {
                    Some(action)
                } else if call(other) {
                    Some(other)
                } else {
                    None
                };
                if let Some(accepted) = accepted {
                    self.accepted_at(desired, now);
                    FallbackResult::Registered {
                        added: accepted == FallbackAction::Add,
                    }
                } else {
                    // A previously registered icon may still exist. Keep
                    // its possible registration, but never claim verified.
                    self.verified_at = None;
                    FallbackResult::Failed
                }
            }
        }
    }
}

fn utf16_truncate(text: &str, limit: usize) -> String {
    if limit == 0 {
        return String::new();
    }
    // Do not let an embedded NUL or other control prematurely end a native
    // Shell tooltip. Production names are normalized earlier too.
    let cleaned: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if cleaned.encode_utf16().count() <= limit {
        return cleaned;
    }
    let mut units = 0;
    let mut result = String::new();
    for c in cleaned.chars() {
        if units + c.len_utf16() >= limit {
            break;
        }
        result.push(c);
        units += c.len_utf16();
    }
    result.push('…');
    result
}

#[cfg(windows)]
mod native {
    use super::*;
    use crate::display_map::{fill, rounded, text};
    use crate::peripherals::PeripheralSnapshot;
    use crate::taskbar_anchor::{self, Anchor, AnchorFailure};
    use crate::taskbar_selection::{Selection, WidgetEntry};
    use crate::theme;
    use std::cell::{Cell, RefCell};
    use std::ptr::{null, null_mut};
    use std::sync::mpsc::{self, Receiver, SyncSender};
    use std::thread;
    use windows_sys::Win32::{
        Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::*,
            HiDpi::SystemParametersInfoForDpi,
            Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent},
            Shell::{
                DefSubclassProc, NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE,
                NIM_MODIFY, NIM_SETVERSION, NIN_SELECT, NINF_KEY, NOTIFYICON_VERSION_4,
                NOTIFYICONDATAW, NOTIFYICONIDENTIFIER, RemoveWindowSubclass, SetWindowSubclass,
                Shell_NotifyIconGetRect, Shell_NotifyIconW,
            },
            WindowsAndMessaging::*,
        },
    };
    use windows_sys::core::w;

    const CLASS: windows_sys::core::PCWSTR = w!("KaijuBatteryTaskbarWidget");
    const TRAY_CLASS: windows_sys::core::PCWSTR = w!("KaijuBatteryNotificationHost");
    const BUTTON_ID: usize = 1;
    const FALLBACK_ID: u32 = 1;
    const FALLBACK_MESSAGE: u32 = WM_APP + 0x41;
    const WS_EX: u32 = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;

    trait NotificationShell {
        fn notify(&mut self, operation: u32, data: &NOTIFYICONDATAW) -> bool;
        fn has_reported_rect(&mut self, hwnd: HWND, id: u32) -> bool;
    }

    struct PlatformShell;
    impl NotificationShell for PlatformShell {
        fn notify(&mut self, operation: u32, data: &NOTIFYICONDATAW) -> bool {
            // Tests always use the injected adapter or this non-operating
            // platform default; never register real notification icons.
            !cfg!(test) && unsafe { Shell_NotifyIconW(operation, data) != 0 }
        }

        fn has_reported_rect(&mut self, hwnd: HWND, id: u32) -> bool {
            if cfg!(test) {
                return false;
            }
            let identity = NOTIFYICONIDENTIFIER {
                cbSize: std::mem::size_of::<NOTIFYICONIDENTIFIER>() as u32,
                hWnd: hwnd,
                uID: id,
                ..Default::default()
            };
            let mut rect = RECT::default();
            let reported = unsafe { Shell_NotifyIconGetRect(&identity, &mut rect) == 0 };
            reported && rect.right > rect.left && rect.bottom > rect.top
        }
    }

    #[cfg(test)]
    #[derive(Default)]
    struct MockShellState {
        registered: bool,
        rect: bool,
        calls: Vec<u32>,
        reject: std::collections::VecDeque<u32>,
        host: Option<usize>,
    }

    #[cfg(test)]
    #[derive(Clone, Default)]
    struct MockShell(std::rc::Rc<RefCell<MockShellState>>);

    #[cfg(test)]
    impl NotificationShell for MockShell {
        fn notify(&mut self, operation: u32, data: &NOTIFYICONDATAW) -> bool {
            let mut state = self.0.borrow_mut();
            assert_eq!(data.cbSize as usize, std::mem::size_of::<NOTIFYICONDATAW>());
            assert_eq!(data.uID, FALLBACK_ID);
            assert!(!data.hWnd.is_null());
            let host = state.host.get_or_insert(data.hWnd as usize);
            assert_eq!(*host, data.hWnd as usize, "native icon identity changed");
            state.calls.push(operation);
            if matches!(operation, NIM_ADD | NIM_MODIFY) {
                assert_eq!(data.uCallbackMessage, FALLBACK_MESSAGE);
                assert_ne!(data.uFlags & NIF_MESSAGE, 0);
                assert_ne!(data.uFlags & NIF_ICON, 0);
                assert_ne!(data.uFlags & NIF_TIP, 0);
                assert!(!data.hIcon.is_null());
                assert_eq!(data.szTip[127], 0);
            }
            if state.reject.front() == Some(&operation) {
                state.reject.pop_front();
                return false;
            }
            match operation {
                NIM_ADD if !state.registered => {
                    state.registered = true;
                    true
                }
                NIM_MODIFY | NIM_SETVERSION => state.registered,
                NIM_DELETE if state.registered => {
                    state.registered = false;
                    true
                }
                _ => false,
            }
        }

        fn has_reported_rect(&mut self, hwnd: HWND, id: u32) -> bool {
            let state = self.0.borrow();
            assert_eq!(id, FALLBACK_ID);
            assert_eq!(state.host, Some(hwnd as usize));
            state.registered && state.rect
        }
    }

    struct Reading {
        entries: Vec<WidgetEntry>,
        scanned: Option<Instant>,
        source_deadline: Option<Instant>,
        summary: String,
    }
    impl Default for Reading {
        fn default() -> Self {
            Self {
                entries: vec![WidgetEntry {
                    name: "Peripheral battery".into(),
                    category: DeviceCategory::Other,
                    percent: None,
                    estimated: false,
                }],
                scanned: None,
                source_deadline: None,
                summary: "Peripheral batteries not checked".into(),
            }
        }
    }
    fn selected_summary(entries: &[WidgetEntry]) -> String {
        if entries.is_empty() {
            return "No devices selected for the taskbar".into();
        }
        entries
            .iter()
            .map(|entry| {
                format!(
                    "{}: {}{}",
                    entry.name,
                    if entry.estimated && entry.percent.is_some() {
                        "Estimated "
                    } else {
                        ""
                    },
                    percent_label(entry.percent, entry.estimated)
                )
            })
            .collect::<Vec<_>>()
            .join("; ")
    }
    fn fallback_presentation(reading: &Reading) -> FallbackPresentation {
        let expired = reading
            .source_deadline
            .is_some_and(|deadline| Instant::now() >= deadline);
        let age = reading.scanned.map(|time| time.elapsed());
        let current = |entry: &WidgetEntry| {
            if expired {
                None
            } else {
                current_percent(entry.percent, age)
            }
        };
        let lowest = reading
            .entries
            .iter()
            .filter_map(|entry| current(entry).map(|n| (n, entry.estimated, entry.category)))
            .min();
        let level = lowest.map(|(n, _, _)| n);
        let category = lowest
            .map(|(_, _, category)| category)
            .or_else(|| reading.entries.first().map(|entry| entry.category))
            .unwrap_or(DeviceCategory::Other);
        let total = reading.entries.len();
        let mut tooltip = if total > 1 {
            match lowest {
                Some((n, true, _)) => format!("Kaiju battery, lowest ~{n}% estimated: "),
                Some((n, false, _)) => format!("Kaiju battery, lowest {n}%: "),
                None => "Kaiju battery, all unknown: ".to_owned(),
            }
        } else {
            String::from("Kaiju battery: ")
        };
        let mut included = 0;
        for entry in &reading.entries {
            let value = match current(entry) {
                Some(n) if entry.estimated => format!("~{n}% estimated"),
                Some(n) => format!("{n}%"),
                None => "unknown".to_owned(),
            };
            let piece = format!(
                "{} {}: {}",
                entry.category.label(),
                utf16_truncate(&entry.name, 24),
                value,
            );
            // Keep room for a concise count of the devices not shown.
            let separator = if included == 0 { "" } else { "; " };
            if tooltip.encode_utf16().count() + separator.len() + piece.encode_utf16().count() > 108
            {
                break;
            }
            tooltip.push_str(separator);
            tooltip.push_str(&piece);
            included += 1;
        }
        if included < total {
            tooltip.push_str(&format!("; +{} more", total - included));
        }
        FallbackPresentation {
            level,
            category,
            tooltip: utf16_truncate(&tooltip, 127),
        }
    }

    // A neutral black/white outlined 16-unit battery glyph remains readable
    // against light, dark and high contrast shell backgrounds. No number is
    // invented for unknown data; use an open slash instead. The Shell tooltip
    // carries exact/estimated percentages and actual device identities.
    fn fallback_icon(category: DeviceCategory, level: Option<u8>) -> HICON {
        let size = unsafe { GetSystemMetrics(SM_CXSMICON) }.clamp(16, 64);
        let mut info = BITMAPINFO::default();
        info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = size;
        info.bmiHeader.biHeight = -size;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        info.bmiHeader.biCompression = BI_RGB;
        unsafe {
            let mut bits = null_mut();
            let color =
                CreateDIBSection(null_mut(), &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if color.is_null() || bits.is_null() {
                if !color.is_null() {
                    DeleteObject(color);
                }
                return null_mut();
            }
            let pixels = std::slice::from_raw_parts_mut(bits.cast::<u32>(), (size * size) as usize);
            let raster = tray_pixels(category, level);
            for y in 0..size {
                for x in 0..size {
                    pixels[(y * size + x) as usize] =
                        raster[((y * 16 / size) * 16 + x * 16 / size) as usize];
                }
            }
            // Per-pixel alpha is the transparency authority. Initialize a
            // monochrome AND mask too, including row padding.
            let mut mask_bits = vec![0_u8; (((size as usize + 15) / 16) * 2) * size as usize];
            for y in 0..size as usize {
                for x in 0..size as usize {
                    if pixels[y * size as usize + x] == 0 {
                        let stride = ((size as usize + 15) / 16) * 2;
                        mask_bits[y * stride + x / 8] |= 0x80 >> (x % 8);
                    }
                }
            }
            let mask = CreateBitmap(size, size, 1, 1, mask_bits.as_ptr().cast());
            let icon = if mask.is_null() {
                null_mut()
            } else {
                CreateIconIndirect(&ICONINFO {
                    fIcon: 1,
                    xHotspot: 0,
                    yHotspot: 0,
                    hbmMask: mask,
                    hbmColor: color,
                })
            };
            DeleteObject(color);
            if !mask.is_null() {
                DeleteObject(mask);
            }
            icon
        }
    }

    #[cfg(test)]
    pub(crate) fn capture_tray_icons_for_test(path: &std::path::Path) -> Result<(), String> {
        const W: i32 = 240;
        const H: i32 = 96;
        unsafe {
            let mut info = BITMAPINFO::default();
            info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = W;
            info.bmiHeader.biHeight = -H;
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            info.bmiHeader.biCompression = BI_RGB;
            let dc = CreateCompatibleDC(null_mut());
            if dc.is_null() {
                return Err("Could not allocate icon preview DC".into());
            }
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bitmap.is_null() || bits.is_null() {
                if !bitmap.is_null() {
                    DeleteObject(bitmap);
                }
                DeleteDC(dc);
                return Err("Could not allocate icon preview bitmap".into());
            }
            let old = SelectObject(dc, bitmap);
            let pixels = std::slice::from_raw_parts_mut(bits.cast::<u32>(), (W * H) as usize);
            for y in 0..H {
                let color = if y < H / 2 { 0xfff0f0f0 } else { 0xff202020 };
                pixels[(y * W) as usize..((y + 1) * W) as usize].fill(color);
            }
            let categories = [
                DeviceCategory::Mouse,
                DeviceCategory::Keyboard,
                DeviceCategory::Headset,
                DeviceCategory::Controller,
                DeviceCategory::Other,
            ];
            let mut ok = true;
            for (i, cat) in categories.into_iter().enumerate() {
                let icon = fallback_icon(cat, Some([64, 85, 42, 20, 100][i]));
                if icon.is_null() {
                    ok = false;
                    continue;
                }
                for y in [0, H / 2] {
                    let x = i as i32 * 48;
                    ok &=
                        DrawIconEx(dc, x + 16, y + 3, icon, 16, 16, 0, null_mut(), DI_NORMAL) != 0;
                    ok &=
                        DrawIconEx(dc, x + 12, y + 22, icon, 24, 24, 0, null_mut(), DI_NORMAL) != 0;
                }
                DestroyIcon(icon);
            }
            GdiFlush();
            let mut bmp = Vec::new();
            bmp.extend(b"BM");
            bmp.extend((54u32 + W as u32 * H as u32 * 4).to_le_bytes());
            bmp.extend([0u8; 4]);
            bmp.extend(54u32.to_le_bytes());
            bmp.extend(40u32.to_le_bytes());
            bmp.extend(W.to_le_bytes());
            bmp.extend((-H).to_le_bytes());
            bmp.extend(1u16.to_le_bytes());
            bmp.extend(32u16.to_le_bytes());
            bmp.extend([0u8; 24]);
            for pixel in pixels.iter() {
                bmp.extend(pixel.to_le_bytes());
            }
            SelectObject(dc, old);
            DeleteObject(bitmap);
            DeleteDC(dc);
            if !ok {
                return Err("Native icon preview draw failed".into());
            }
            std::fs::write(path, bmp).map_err(|e| e.to_string())
        }
    }

    struct State {
        owner: HWND,
        open_message: u32,
        button: Cell<HWND>,
        dpi: Cell<u32>,
        text_scale: Cell<u32>,
        reading: RefCell<Reading>,
        font: Cell<HFONT>,
        visible: Cell<usize>,
        show_more: Cell<bool>,
        fallback_active: Cell<bool>,
        fallback_v4: Cell<bool>,
    }
    impl State {
        fn font(&self) {
            // Measure and own the same system font even in a memory-DC
            // test without a button HWND. Production shell-only mode
            // simply never calls this helper.
            unsafe {
                let mut metrics = NONCLIENTMETRICSW {
                    cbSize: std::mem::size_of::<NONCLIENTMETRICSW>() as u32,
                    ..Default::default()
                };
                // Keep the actual Windows message face and bold data role.
                let mut lf = if SystemParametersInfoForDpi(
                    SPI_GETNONCLIENTMETRICS,
                    metrics.cbSize,
                    (&mut metrics as *mut NONCLIENTMETRICSW).cast(),
                    0,
                    self.dpi.get(),
                ) != 0
                {
                    metrics.lfMessageFont
                } else {
                    let mut lf = LOGFONTW::default();
                    for (dst, src) in lf.lfFaceName.iter_mut().zip("Segoe UI".encode_utf16()) {
                        *dst = src;
                    }
                    lf
                };
                lf.lfHeight = -px(
                    (dt::VALUE.size + 2) * self.text_scale.get() as i32 / 100,
                    self.dpi.get(),
                );
                lf.lfWeight = FW_SEMIBOLD as i32;
                let font = CreateFontIndirectW(&lf);
                if !font.is_null() {
                    let old = self.font.replace(font);
                    if !self.button.get().is_null() {
                        SendMessageW(self.button.get(), WM_SETFONT, font as usize, 0);
                    }
                    if !old.is_null() {
                        DeleteObject(old);
                    }
                }
            }
        }
        fn caption(&self) {
            if self.button.get().is_null() {
                return;
            }
            let reading = self.reading.borrow();
            let total = reading.entries.len();
            let visible = self.visible.get().min(total);
            let suffix = if visible < total {
                format!(". {}", strip_status(visible, total))
            } else {
                String::new()
            };
            let wide: Vec<u16> = format!("Open Devices: {}{suffix}", reading.summary)
                .encode_utf16()
                .filter(|c| *c != 0)
                .chain([0])
                .collect();
            drop(reading);
            unsafe {
                SetWindowTextW(self.button.get(), wide.as_ptr());
                InvalidateRect(self.button.get(), null(), 0);
            }
        }
    }
    impl Drop for State {
        fn drop(&mut self) {
            if !self.font.get().is_null() {
                unsafe {
                    DeleteObject(self.font.get());
                }
            }
        }
    }

    struct Request {
        epoch: u64,
        options: Vec<StripLayout>,
        allow_floating: bool,
        prefer_floating: bool,
    }
    struct Observation {
        epoch: u64,
        at: Instant,
        anchor: Result<(Anchor, StripLayout), AnchorFailure>,
    }
    struct Probe {
        tx: SyncSender<Request>,
        rx: Receiver<Observation>,
    }
    impl Probe {
        fn new() -> Self {
            let (tx, requests) = mpsc::sync_channel::<Request>(1);
            let (observed, rx) = mpsc::channel();
            // Only one explicit outstanding probe; closure owns no app HWND.
            // Drop never joins a potentially blocked shell/UIA provider.
            thread::spawn(move || {
                // An opted-out widget never needs to retain a sleeping COM
                // worker indefinitely. Active retries are at most 30 seconds.
                while let Ok(r) = requests.recv_timeout(Duration::from_secs(60)) {
                    // A shell query can take a meaningful fraction of the
                    // anchor lifetime. Age the evidence from the beginning,
                    // not from the time its potentially stale snapshot returns.
                    let mut at = Instant::now();
                    let sizes: Vec<_> = r.options.iter().map(|o| (o.width, o.height)).collect();
                    let result = if r.allow_floating && r.prefer_floating {
                        taskbar_anchor::find_floating_anchor(&sizes)
                    } else {
                        let inline = taskbar_anchor::find_anchor_options(&sizes);
                        if r.allow_floating
                            && matches!(
                                inline,
                                Err(AnchorFailure::NoAvailableGap
                                    | AnchorFailure::MissingTarget
                                    | AnchorFailure::AmbiguousTarget
                                    | AnchorFailure::IncompleteEvidence
                                    | AnchorFailure::AccessibilityUnavailable
                                    | AnchorFailure::Obscured
                                    | AnchorFailure::InvalidGeometry)
                            )
                        {
                            at = Instant::now();
                            taskbar_anchor::find_floating_anchor(&sizes)
                        } else {
                            inline
                        }
                    };
                    let anchor = result.and_then(|(anchor, index)| {
                        r.options
                            .get(index)
                            .copied()
                            .map(|layout| (anchor, layout))
                            .ok_or(AnchorFailure::InvalidGeometry)
                    });
                    if observed
                        .send(Observation {
                            epoch: r.epoch,
                            at,
                            anchor,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            });
            Self { tx, rx }
        }
    }

    pub struct TaskbarWidget {
        hwnd: HWND,
        tray_hwnd: HWND,
        state: Box<State>,
        shell: Box<dyn NotificationShell>,
        probe: Option<Probe>,
        inflight: bool,
        enabled: bool,
        strip_preferred: bool,
        floating_preferred: bool,
        floating_active: bool,
        epoch: u64,
        observation: Option<(Anchor, StripLayout, Instant)>,
        placed: Option<(i32, i32, i32, i32, u32, usize)>,
        status: String,
        anchor_reason: String,
        shell_rect_reported: bool,
        shell_error: Option<&'static str>,
        fallback: FallbackLifecycle,
        fallback_icon: HICON,
        fallback_icon_actual: bool,
        fallback_dirty: bool,
        fallback_retry_at: Instant,
        next_probe_at: Instant,
        unplaced_failures: u8,
    }
    impl TaskbarWidget {
        pub fn new(owner: HWND, open_message: u32) -> Result<Self, String> {
            let hinstance = unsafe { GetModuleHandleW(null()) };
            let wc = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: hinstance,
                hCursor: unsafe { LoadCursorW(null_mut(), IDC_ARROW) },
                lpszClassName: CLASS,
                ..Default::default()
            };
            unsafe {
                RegisterClassW(&wc);
            } // repeated fixtures can reuse class
            let state = Box::new(State {
                owner,
                open_message,
                button: Cell::new(null_mut()),
                dpi: Cell::new(96),
                text_scale: Cell::new(theme::text_scale_percent().clamp(100, 225)),
                reading: RefCell::new(Reading::default()),
                font: Cell::new(null_mut()),
                visible: Cell::new(1),
                show_more: Cell::new(false),
                fallback_active: Cell::new(false),
                fallback_v4: Cell::new(false),
            });
            let tray_class = WNDCLASSW {
                lpfnWndProc: Some(tray_window_proc),
                hInstance: hinstance,
                lpszClassName: TRAY_CLASS,
                ..Default::default()
            };
            unsafe {
                RegisterClassW(&tray_class);
            }
            // Durable, hidden and *unowned*: the Shell callback identity
            // is independent of dashboard hide/minimize and of whether the
            // separate overlay can be created or is temporarily withdrawn.
            let tray_hwnd = unsafe {
                CreateWindowExW(
                    WS_EX,
                    TRAY_CLASS,
                    w!("Kaiju battery notification area"),
                    WS_POPUP,
                    0,
                    0,
                    0,
                    0,
                    null_mut(),
                    null_mut(),
                    hinstance,
                    (&*state as *const State).cast(),
                )
            };
            if tray_hwnd.is_null() {
                return Err(format!(
                    "Could not create battery notification host: {}",
                    std::io::Error::last_os_error()
                ));
            }
            let mut hwnd = unsafe {
                CreateWindowExW(
                    WS_EX,
                    CLASS,
                    w!("Kaiju peripheral battery"),
                    WS_POPUP,
                    0,
                    0,
                    0,
                    0,
                    null_mut(),
                    null_mut(),
                    hinstance,
                    (&*state as *const State).cast(),
                )
            };
            let anchor_reason = if hwnd.is_null() || state.button.get().is_null() {
                if !hwnd.is_null() {
                    unsafe {
                        DestroyWindow(hwnd);
                    }
                    hwnd = null_mut();
                }
                state.button.set(null_mut());
                "Separate strip window could not be created; using notification icon.".to_owned()
            } else {
                state.font();
                state.caption();
                "Waiting for verified taskbar geometry.".to_owned()
            };
            Ok(Self {
                hwnd,
                tray_hwnd,
                state,
                shell: Box::new(PlatformShell),
                probe: None,
                inflight: false,
                enabled: false,
                strip_preferred: true,
                floating_preferred: false,
                floating_active: false,
                epoch: 0,
                observation: None,
                placed: None,
                status: "Taskbar battery widget off.".into(),
                anchor_reason,
                shell_rect_reported: false,
                shell_error: None,
                fallback: FallbackLifecycle::default(),
                fallback_icon: null_mut(),
                fallback_icon_actual: false,
                fallback_dirty: true,
                fallback_retry_at: Instant::now(),
                next_probe_at: Instant::now(),
                unplaced_failures: 0,
            })
        }

        #[cfg_attr(not(test), allow(dead_code))]
        pub fn update(&mut self, snapshot: &PeripheralSnapshot) {
            self.update_selection(snapshot, &Selection::default(), true);
        }
        pub fn update_selection(
            &mut self,
            snapshot: &PeripheralSnapshot,
            selection: &Selection,
            fresh: bool,
        ) {
            let entries = selection.entries(snapshot, fresh);
            let count = entries.len();
            let old_count = self.state.reading.borrow().entries.len();
            let summary = if matches!(selection, Selection::Auto) && fresh {
                snapshot.summary()
            } else {
                selected_summary(&entries)
            };
            let (values_changed, caption_changed) = {
                let old = self.state.reading.borrow();
                // Include freshness transitions even when percentages match.
                let old_fresh = old
                    .scanned
                    .is_some_and(|when| when.elapsed() < READING_MAX_AGE)
                    && old
                        .source_deadline
                        .is_none_or(|deadline| Instant::now() < deadline);
                let new_fresh = fresh
                    && snapshot
                        .source_deadline
                        .is_none_or(|deadline| Instant::now() < deadline);
                (
                    old.entries != entries || old_fresh != new_fresh,
                    old.summary != summary,
                )
            };
            self.state.reading.replace(Reading {
                entries,
                scanned: fresh.then(Instant::now),
                source_deadline: snapshot.source_deadline,
                summary,
            });
            self.fallback_dirty |= values_changed;
            if old_count != count {
                self.taskbar_created();
                self.state.visible.set(count.min(MAX_VISIBLE));
                self.state.show_more.set(count > MAX_VISIBLE);
            }
            if count == 0 {
                self.withdraw();
                self.state.fallback_active.set(false);
                self.fallback_retry_at = Instant::now();
                self.clear_disabled_fallback();
                if self.fallback.presented.is_none() {
                    self.status = strip_status(0, 0);
                }
            }
            if values_changed || caption_changed || old_count != count {
                self.state.caption();
            }
            if count > 0 && self.enabled && self.fallback_dirty && self.fallback.presented.is_some()
            {
                self.fallback_retry_at = Instant::now();
                self.show_fallback();
            }
        }

        pub fn invalidate_reading(&mut self) {
            let mut reading = self.state.reading.borrow_mut();
            // The UI timer uses the authoritative checked_at freshness. Once
            // all displayed readings have been invalidated, a later tick
            // must not send WM_SETTEXT/InvalidateRect again.
            if reading.scanned.is_none()
                && reading.entries.iter().all(|entry| entry.percent.is_none())
            {
                return;
            }
            reading.scanned = None;
            reading.source_deadline = None;
            for entry in &mut reading.entries {
                entry.percent = None;
                entry.estimated = false;
            }
            reading.summary = format!(
                "Peripheral batteries: refresh needed. {}",
                selected_summary(&reading.entries)
            );
            drop(reading);
            self.fallback_dirty = true;
            self.state.caption();
            if self.enabled && self.fallback.presented.is_some() {
                self.fallback_retry_at = Instant::now();
                self.show_fallback();
            }
        }

        pub fn refresh_theme(&self) {
            unsafe {
                InvalidateRect(self.state.button.get(), null(), 0);
            }
        }
        pub fn availability(&self) -> &str {
            &self.status
        }

        pub fn diagnostics(&self) -> String {
            let registration = if self.fallback.verified_at.is_some() {
                if self.shell_rect_reported {
                    "Native icon: registered, location reported."
                } else {
                    "Native icon: registered, location unknown."
                }
            } else if let Some(error) = self.shell_error {
                error
            } else if self.fallback.presented.is_some() {
                "Native icon: unverified, retry/removal pending."
            } else if self.enabled {
                "Native icon: registration unconfirmed."
            } else {
                "Native icon: off."
            };
            let strip = if self.hwnd.is_null() {
                "Strip window unavailable."
            } else if !self.strip_preferred {
                "Separate strip not requested."
            } else if self.placed.is_some() {
                if self.floating_active {
                    "Floating strip active above/below taskbar."
                } else {
                    "Safe compact strip active."
                }
            } else {
                self.anchor_reason.as_str()
            };
            utf16_truncate(&format!("{registration} {strip}"), 120)
        }

        /// The separate verified strip is supplementary and optional.
        /// Disabling it never removes the normal native notification icon
        /// that the user may have manually promoted.
        #[allow(dead_code)]
        pub fn set_strip_preferred(&mut self, prefer: bool) {
            if self.strip_preferred != prefer {
                self.strip_preferred = prefer;
                self.taskbar_created();
            }
        }

        pub fn set_floating_preferred(&mut self, prefer: bool) {
            if self.floating_preferred != prefer {
                self.floating_preferred = prefer;
                self.taskbar_created();
            }
        }

        fn fallback_data(&self) -> NOTIFYICONDATAW {
            // Use HWND + a stable application ID rather than a GUID whose
            // Shell registration is bound to the unsigned portable exe path.
            NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: self.tray_hwnd,
                uID: FALLBACK_ID,
                ..Default::default()
            }
        }

        fn release_fallback_icon(&mut self) {
            if !self.fallback_icon.is_null() {
                unsafe { DestroyIcon(self.fallback_icon) };
                self.fallback_icon = null_mut();
            }
            self.fallback_icon_actual = false;
        }

        fn remove_fallback(&mut self) -> bool {
            let data = self.fallback_data();
            let shell = &mut self.shell;
            let removed = self.fallback.reconcile(None, Instant::now(), |action| {
                debug_assert_eq!(action, FallbackAction::Delete);
                shell.notify(NIM_DELETE, &data)
            });
            if matches!(removed, FallbackResult::Unchanged | FallbackResult::Removed) {
                self.state.fallback_active.set(false);
                self.state.fallback_v4.set(false);
                self.shell_rect_reported = false;
                self.shell_error = None;
                self.release_fallback_icon();
                true
            } else {
                self.shell_rect_reported = false;
                self.shell_error = Some("Native icon: Windows refused deletion; retrying.");
                false
            }
        }

        fn show_fallback(&mut self) {
            let now = Instant::now();
            // No tooltip format or GDI work per steady timer tick.
            if !self.fallback_dirty
                && self.state.fallback_active.get()
                && !self.fallback.heartbeat_due(now)
            {
                return;
            }
            let presentation = fallback_presentation(&self.state.reading.borrow());
            if self.fallback.action_at(Some(&presentation), now) == FallbackAction::None
                && self.state.fallback_active.get()
            {
                self.fallback_dirty = false;
                self.update_fallback_status();
                return;
            }
            if now < self.fallback_retry_at {
                return;
            }
            self.fallback_retry_at = now + FALLBACK_RETRY_INTERVAL;
            let reuse = self.fallback_icon_actual
                && !self.fallback_icon.is_null()
                && self.fallback.presented.as_ref().is_some_and(|previous| {
                    previous.category == presentation.category
                        && previous.level == presentation.level
                });
            let mut icon = if reuse {
                self.fallback_icon
            } else {
                fallback_icon(presentation.category, presentation.level)
            };
            let actual = !icon.is_null();
            if icon.is_null() {
                // A graphics allocation fault should not prevent a useful
                // native notification icon and its truthful battery tooltip.
                // Copy the shared system icon so our lifetime remains owned.
                icon = unsafe { CopyIcon(LoadIconW(null_mut(), IDI_APPLICATION)) };
            }
            if icon.is_null() {
                self.fallback.verified_at = None;
                self.shell_error = Some("Native icon: glyph allocation failed; retrying.");
                self.status = "Battery icon unavailable. Retrying notification area.".into();
                return;
            }
            let mut data = self.fallback_data();
            data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
            data.uCallbackMessage = FALLBACK_MESSAGE;
            data.hIcon = icon;
            for (slot, unit) in data
                .szTip
                .iter_mut()
                .zip(presentation.tooltip.encode_utf16())
            {
                *slot = unit;
            }
            if !self.state.fallback_active.get() {
                self.fallback.verified_at = None;
            }
            let shell = &mut self.shell;
            let result = self.fallback.reconcile(Some(presentation), now, |action| {
                shell.notify(
                    if action == FallbackAction::Add {
                        NIM_ADD
                    } else {
                        NIM_MODIFY
                    },
                    &data,
                )
            });
            match result {
                FallbackResult::Registered { added } => {
                    if added || !self.state.fallback_active.get() {
                        data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
                        self.state
                            .fallback_v4
                            .set(self.shell.notify(NIM_SETVERSION, &data));
                    }
                    self.state.fallback_active.set(true);
                    self.shell_error = None;
                    self.shell_rect_reported =
                        self.shell.has_reported_rect(self.tray_hwnd, FALLBACK_ID);
                    if !reuse {
                        self.release_fallback_icon();
                        self.fallback_icon = icon;
                        self.fallback_icon_actual = actual;
                    }
                    self.fallback_dirty = false;
                    self.update_fallback_status();
                }
                FallbackResult::Unchanged => {
                    if !reuse {
                        unsafe {
                            DestroyIcon(icon);
                        }
                    }
                    self.fallback_dirty = false;
                    self.update_fallback_status();
                }
                _ => {
                    if !reuse {
                        unsafe {
                            DestroyIcon(icon);
                        }
                    }
                    self.fallback_dirty = true;
                    self.state.fallback_active.set(false);
                    self.shell_rect_reported = false;
                    self.shell_error = Some("Native icon: Windows rejected add/update; retrying.");
                    // Do not force-delete the presumed old icon here. The
                    // next heartbeat retries MODIFY and ADD with the same key.
                    self.status =
                        "Windows did not accept the battery icon update. Retrying.".into();
                }
            }
        }

        fn update_fallback_status(&mut self) {
            let native = if self.fallback.verified_at.is_some() {
                if self.shell_rect_reported {
                    "Native battery icon registered."
                } else {
                    "Native battery icon registered; location unknown."
                }
            } else if let Some(error) = self.shell_error {
                error
            } else {
                "Native battery icon unconfirmed; retrying."
            };
            let strip = if self.placed.is_some() {
                let total = self.state.reading.borrow().entries.len();
                let visible = self.state.visible.get().min(total);
                format!(
                    " {}{}",
                    if self.floating_active {
                        format!("Floating battery strip · {visible}/{total} selected. ")
                    } else {
                        strip_status(visible, total)
                    },
                    if self.fallback.verified_at.is_some() {
                        " Native icon can remain in overflow."
                    } else {
                        ""
                    }
                )
            } else if self.fallback.verified_at.is_some() {
                " Pin it in Windows tray settings. Strip not verified.".into()
            } else {
                " Separate strip unavailable.".into()
            };
            self.status = format!("{native}{strip}");
        }

        pub fn explorer_restarted(&mut self) {
            // Explorer destroyed its prior notification-area registration.
            // Re-add on the next refresh if a safe separate strip is absent.
            self.fallback.restart();
            self.fallback_dirty = true;
            self.shell_rect_reported = false;
            self.shell_error = None;
            self.state.fallback_active.set(false);
            self.state.fallback_v4.set(false);
            self.release_fallback_icon();
            self.fallback_retry_at = Instant::now();
            self.taskbar_created();
        }

        fn withdraw(&mut self) {
            self.placed = None;
            self.floating_active = false;
            if !self.hwnd.is_null() && unsafe { IsWindowVisible(self.hwnd) } != 0 {
                unsafe {
                    ShowWindow(self.hwnd, SW_HIDE);
                }
            }
        }

        /// A failed NIM_DELETE does not prove the icon is gone. Keep the
        /// UI timer alive until removal or an actual Explorer restart; this
        /// never authorizes further battery reads or accessibility probes.
        pub fn cleanup_pending(&self) -> bool {
            !self.enabled && self.fallback.presented.is_some()
        }

        fn clear_disabled_fallback(&mut self) {
            self.state.fallback_active.set(false);
            if self.fallback.presented.is_some() && Instant::now() >= self.fallback_retry_at {
                self.fallback_retry_at = Instant::now() + FALLBACK_RETRY_INTERVAL;
                let _ = self.remove_fallback();
            }
            if self.fallback.presented.is_some() {
                self.status =
                    "Battery icon removal pending. Retrying Windows notification area.".into();
            }
        }

        pub fn hide(&mut self) {
            if self.enabled {
                self.fallback_retry_at = Instant::now();
            }
            self.enabled = false;
            self.epoch = self.epoch.wrapping_add(1);
            self.observation = None;
            self.withdraw();
            // Drop a truly idle worker immediately. Do not spawn overlapping
            // UIA threads when the user toggles while a provider is blocked.
            if self.inflight
                && self.probe.as_ref().is_some_and(|probe| {
                    !matches!(probe.rx.try_recv(), Err(mpsc::TryRecvError::Empty))
                })
            {
                self.inflight = false;
            }
            if !self.inflight {
                self.probe = None;
            }
            self.clear_disabled_fallback();
            if self.fallback.presented.is_none() {
                self.status = "Taskbar battery widget off.".into();
            }
        }

        pub fn taskbar_created(&mut self) {
            self.epoch = self.epoch.wrapping_add(1);
            self.observation = None;
            self.withdraw();
            self.next_probe_at = Instant::now();
            self.unplaced_failures = 0;
            self.anchor_reason = if self.hwnd.is_null() {
                "Separate strip window unavailable.".into()
            } else if !self.strip_preferred {
                "Separate strip not requested.".into()
            } else {
                "Waiting for verified taskbar geometry.".into()
            };
            if self.fallback.verified_at.is_some() {
                self.update_fallback_status();
            } else {
                self.status = "Waiting for battery notification registration.".into();
            }
        }

        // Call only from UI timer/notifications. No UIA or driver call here.
        // A stale observation is hidden and a failed probe is never replaced
        // by guessed screen-edge geometry. No repeated SetWindowPos if stable.
        pub fn refresh_anchor(&mut self, enabled: bool) {
            if !enabled {
                if self.enabled || self.fallback.presented.is_some() {
                    self.hide();
                }
                return;
            }
            if !self.enabled {
                self.enabled = true;
                self.epoch = self.epoch.wrapping_add(1);
                self.status = "Waiting for battery notification registration.".into();
                self.next_probe_at = Instant::now();
                self.unplaced_failures = 0;
                self.fallback_dirty = true;
                self.fallback_retry_at = Instant::now();
            }
            let (count, expired) = {
                let reading = self.state.reading.borrow();
                (
                    reading.entries.len(),
                    reading.scanned.is_some_and(|t| {
                        t.elapsed() >= READING_MAX_AGE
                            || reading
                                .source_deadline
                                .is_some_and(|deadline| Instant::now() >= deadline)
                    }),
                )
            };
            if count == 0 {
                self.hide();
                if self.fallback.presented.is_none() {
                    self.status = strip_status(0, 0);
                }
                return;
            }
            if expired {
                self.invalidate_reading();
            }
            // Persistent native icon is independent of separate overlay
            // placement. Never delete/re-add just to move to a verified gap:
            // that would discard the user's shell-managed visibility choice.
            self.show_fallback();
            if self.hwnd.is_null() || !self.strip_preferred {
                self.withdraw();
                self.update_fallback_status();
                return;
            }
            let scale = theme::text_scale_percent().clamp(100, 225);
            if scale != self.state.text_scale.get() {
                self.state.text_scale.set(scale);
                self.state.font();
                self.taskbar_created();
            }
            if self.probe.is_none() {
                self.probe = Some(Probe::new());
            }
            let mut ended = false;
            let result = {
                let probe = self.probe.as_ref().expect("started");
                match probe.rx.try_recv() {
                    Ok(observation) => {
                        self.inflight = false;
                        Some(observation)
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        ended = true;
                        None
                    }
                    Err(mpsc::TryRecvError::Empty) => None,
                }
            };
            if ended {
                self.probe = None;
                self.inflight = false;
                self.observation = None;
                self.anchor_reason = "Taskbar placement worker unavailable.".into();
                self.status = self.anchor_reason.clone();
            }
            if let Some(observation) = result.filter(|r| r.epoch == self.epoch) {
                let fresh =
                    observation_is_fresh(observation.epoch, self.epoch, observation.at.elapsed());
                match (fresh, observation.anchor) {
                    (true, Ok((anchor, layout))) => {
                        self.unplaced_failures = 0;
                        self.observation = Some((anchor, layout, observation.at));
                        self.anchor_reason = if anchor.floating {
                            "Opted-in floating placement verified."
                        } else {
                            "A safe taskbar gap was verified."
                        }
                        .into();
                        self.status = strip_status(layout.visible, count);
                    }
                    (_, outcome) => {
                        self.observation = None;
                        self.anchor_reason = match outcome {
                            Err(failure) => failure.to_string(),
                            Ok(_) => {
                                "Taskbar geometry probe expired before it could be verified.".into()
                            }
                        };
                        self.status = self.anchor_reason.clone();
                        self.unplaced_failures = self.unplaced_failures.saturating_add(1);
                        self.next_probe_at =
                            Instant::now() + unplaced_probe_delay(self.unplaced_failures);
                    }
                }
            }
            let valid = self.observation.filter(|(a, _, at)| {
                at.elapsed() < ANCHOR_MAX_AGE && taskbar_anchor::anchor_still_safe(*a)
            });
            let place = valid.map(|(a, _, _)| {
                (
                    a.rect.left,
                    a.rect.top,
                    a.rect.width(),
                    a.rect.height(),
                    a.dpi,
                    a.taskbar_hwnd,
                )
            });
            if let Some(place) = place.filter(|p| p.2 > 0 && p.3 > 0) {
                let (anchor, layout, _) = valid.expect("verified placement");
                let layout_changed = self.state.visible.get() != layout.visible
                    || self.state.show_more.get() != layout.show_more;
                let changed = self.placed != Some(place)
                    || layout_changed
                    || self.floating_active != anchor.floating;
                if layout_changed {
                    self.state.visible.set(layout.visible);
                    self.state.show_more.set(layout.show_more);
                    self.state.caption();
                }
                if changed || !overlay_visible_at(self.hwnd, place.0, place.1, place.2, place.3) {
                    let (x, y, w, h, dpi, _) = place;
                    if self.state.dpi.get() != dpi {
                        self.state.dpi.set(dpi);
                        self.state.font();
                    }
                    // Do not affect the shell's own windows, or activate ours.
                    unsafe {
                        MoveWindow(self.state.button.get(), 0, 0, w, h, 0);
                        if SetWindowPos(
                            self.hwnd,
                            HWND_TOPMOST,
                            x,
                            y,
                            w,
                            h,
                            SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW,
                        ) != 0
                            && overlay_visible_at(self.hwnd, x, y, w, h)
                        {
                            // Once a strip is shown, keep proof fresh at
                            // the active one-second cadence, not the slower
                            // no-gap probe interval.
                            if self.placed.is_none() {
                                self.next_probe_at = Instant::now();
                            }
                            self.placed = Some(place);
                            self.unplaced_failures = 0;
                            self.floating_active = anchor.floating;
                            InvalidateRect(self.state.button.get(), null(), 0);
                        } else {
                            self.observation = None;
                            self.withdraw();
                            self.anchor_reason =
                                "Separate strip could not be made visible at verified geometry."
                                    .into();
                            self.status = self.anchor_reason.clone();
                            self.unplaced_failures = self.unplaced_failures.saturating_add(1);
                            self.next_probe_at =
                                Instant::now() + unplaced_probe_delay(self.unplaced_failures);
                        }
                    }
                }
            } else {
                if self.observation.is_some() && place.is_none() {
                    self.observation = None;
                    self.anchor_reason = "Verified taskbar geometry expired or changed.".into();
                    self.status = self.anchor_reason.clone();
                    self.unplaced_failures = 0;
                    self.next_probe_at = Instant::now();
                }
                self.withdraw();
            }
            self.update_fallback_status();
            if !self.inflight && Instant::now() >= self.next_probe_at {
                let options = strip_options(count, self.state.text_scale.get());
                if let Some(probe) = &self.probe {
                    self.inflight = probe
                        .tx
                        .try_send(Request {
                            epoch: self.epoch,
                            options,
                            allow_floating: self.floating_preferred,
                            prefer_floating: self.floating_active,
                        })
                        .is_ok();
                    if self.inflight && self.placed.is_none() {
                        self.next_probe_at =
                            Instant::now() + unplaced_probe_delay(self.unplaced_failures);
                    }
                }
            }
        }

        #[cfg(test)]
        pub(crate) fn new_mock_for_test(owner: HWND, open_message: u32) -> Result<Self, String> {
            let mut widget = Self::new(owner, open_message)?;
            widget.shell = Box::new(MockShell::default());
            // The actual native registration lifecycle runs against the
            // injected Shell mock; no real shell UIA query is required.
            widget.strip_preferred = false;
            Ok(widget)
        }

        #[cfg(test)]
        pub(crate) fn mock_native_registered_for_test(&self) -> bool {
            self.fallback.verified_at.is_some() && self.state.fallback_active.get()
        }

        #[cfg(test)]
        pub(crate) fn preview_for_test(
            owner: HWND,
            open_message: u32,
            snapshot: &PeripheralSnapshot,
            dpi: u32,
        ) -> Result<Self, String> {
            Self::preview_for_test_selection(
                owner,
                open_message,
                snapshot,
                &Selection::default(),
                dpi,
            )
        }
        #[cfg(test)]
        pub(crate) fn preview_for_test_selection(
            owner: HWND,
            open_message: u32,
            snapshot: &PeripheralSnapshot,
            selection: &Selection,
            dpi: u32,
        ) -> Result<Self, String> {
            Self::preview_for_test_selection_with_limit(
                owner,
                open_message,
                snapshot,
                selection,
                dpi,
                MAX_VISIBLE,
            )
        }
        #[cfg(test)]
        pub(crate) fn preview_for_test_selection_with_limit(
            owner: HWND,
            open_message: u32,
            snapshot: &PeripheralSnapshot,
            selection: &Selection,
            dpi: u32,
            max_visible: usize,
        ) -> Result<Self, String> {
            let mut widget = Self::new(owner, open_message)?;
            if widget.hwnd.is_null() {
                return Err("Could not create native strip preview.".into());
            }
            widget.state.dpi.set(dpi.max(96));
            widget.state.text_scale.set(100);
            widget.state.font();
            widget.update_selection(snapshot, selection, true);
            let count = widget.state.reading.borrow().entries.len();
            let Some(layout) = strip_options(count, 100)
                .into_iter()
                .find(|o| o.visible <= max_visible)
            else {
                return Ok(widget);
            };
            widget.state.visible.set(layout.visible);
            widget.state.show_more.set(layout.show_more);
            widget.state.caption();
            widget.status = strip_status(layout.visible, count);
            let w = px(layout.width, widget.state.dpi.get());
            let h = px(layout.height, widget.state.dpi.get());
            unsafe {
                SetWindowPos(
                    widget.hwnd,
                    null_mut(),
                    0,
                    0,
                    w,
                    h,
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
                MoveWindow(widget.state.button.get(), 0, 0, w, h, 1);
            }
            Ok(widget)
        }
        #[cfg(test)]
        pub(crate) fn hwnd_for_test(&self) -> HWND {
            self.hwnd
        }
        #[cfg(test)]
        pub(crate) fn button_for_test(&self) -> HWND {
            self.state.button.get()
        }
    }
    impl Drop for TaskbarWidget {
        fn drop(&mut self) {
            self.hide();
            // Best-effort final removal on normal shutdown, even if the
            // retry interval has not elapsed.
            let _ = self.remove_fallback();
            self.release_fallback_icon();
            self.probe.take();
            unsafe {
                if IsWindow(self.hwnd) != 0 {
                    DestroyWindow(self.hwnd);
                }
                if IsWindow(self.tray_hwnd) != 0 {
                    DestroyWindow(self.tray_hwnd);
                }
            }
        }
    }

    fn overlay_visible_at(hwnd: HWND, x: i32, y: i32, width: i32, height: i32) -> bool {
        let mut rect = RECT::default();
        unsafe {
            !hwnd.is_null()
                && IsWindowVisible(hwnd) != 0
                && IsIconic(hwnd) == 0
                && GetWindowRect(hwnd, &mut rect) != 0
                && (rect.left, rect.top, rect.right, rect.bottom)
                    == (x, y, x.saturating_add(width), y.saturating_add(height))
        }
    }

    fn px(dip: i32, dpi: u32) -> i32 {
        ((i64::from(dip) * i64::from(dpi.clamp(48, 768)) + 48) / 96) as i32
    }
    fn draw(state: &State, dc: HDC, bounds: RECT, pressed: bool) {
        let palette = theme::current();
        let p = |dip| px(dip, state.dpi.get());
        let saved = unsafe { SaveDC(dc) };
        if saved == 0 {
            return;
        }
        fill(dc, bounds, palette.background);
        let stroke = p(dt::BORDER).max(1);
        let card = RECT {
            left: bounds.left + stroke,
            top: bounds.top + stroke,
            right: bounds.right - stroke,
            bottom: bounds.bottom - stroke,
        };
        let surface = if pressed {
            palette.pressed
        } else {
            palette.surface
        };
        rounded(
            dc,
            card,
            p(dt::CONTROL_RADIUS),
            surface,
            palette.border,
            stroke,
        );
        let reading = state.reading.borrow();
        let visible = state.visible.get().min(reading.entries.len());
        if visible == 0 {
            unsafe {
                RestoreDC(dc, saved);
            }
            return;
        }
        let more_width = if state.show_more.get() {
            p(scaled_dip(MORE_DIP, state.text_scale.get()))
        } else {
            0
        };
        let usable = (card.right - card.left - more_width).max(0);
        unsafe {
            if !state.font.get().is_null() {
                SelectObject(dc, state.font.get());
            }
        }
        for (index, entry) in reading.entries.iter().take(visible).enumerate() {
            let left = card.left + usable * index as i32 / visible as i32;
            let right = card.left + usable * (index + 1) as i32 / visible as i32;
            if index > 0 {
                fill(
                    dc,
                    RECT {
                        left,
                        right: left + stroke,
                        top: card.top + p(dt::RELATED),
                        bottom: card.bottom - p(dt::RELATED),
                    },
                    palette.separator,
                );
            }
            let percent = if reading
                .source_deadline
                .is_some_and(|deadline| Instant::now() >= deadline)
            {
                None
            } else {
                current_percent(entry.percent, reading.scanned.map(|t| t.elapsed()))
            };
            let glyph_x = left + p(dt::MICRO);
            let glyph_y = card.top + (card.bottom - card.top - p(GLYPH_DIP)) / 2;
            draw_category(
                dc,
                entry.category,
                glyph_x,
                glyph_y,
                state.dpi.get(),
                surface,
                palette.text,
            );
            text(
                dc,
                RECT {
                    left: glyph_x + p(GLYPH_DIP + dt::MICRO),
                    right: right - p(dt::MICRO),
                    top: card.top,
                    bottom: card.bottom,
                },
                &percent_label(percent, entry.estimated),
                palette.text,
                DT_SINGLELINE | DT_VCENTER | DT_CENTER | DT_NOPREFIX,
            );
        }
        if more_width > 0 {
            let left = card.right - more_width;
            fill(
                dc,
                RECT {
                    left,
                    right: left + stroke,
                    top: card.top + p(dt::RELATED),
                    bottom: card.bottom - p(dt::RELATED),
                },
                palette.separator,
            );
            text(
                dc,
                RECT {
                    left: left + p(dt::MICRO),
                    right: card.right - p(dt::MICRO),
                    top: card.top,
                    bottom: card.bottom,
                },
                &format!("+{}", reading.entries.len().saturating_sub(visible)),
                palette.text,
                DT_SINGLELINE | DT_VCENTER | DT_CENTER | DT_NOPREFIX,
            );
        }
        unsafe {
            RestoreDC(dc, saved);
        }
    }
    fn line(dc: HDC, x: i32, y: i32, x2: i32, y2: i32, color: u32, stroke: i32) {
        let pen = unsafe { CreatePen(PS_SOLID, stroke.max(1), color) };
        if !pen.is_null() {
            unsafe {
                let old = SelectObject(dc, pen);
                MoveToEx(dc, x, y, null_mut());
                LineTo(dc, x2, y2);
                SelectObject(dc, old);
                DeleteObject(pen);
            }
        }
    }
    // Original monochrome device pictograms use the same 16-DIP slot.
    // Sub-grid strokes/key dots are intentional optical glyph detail.
    fn draw_category(
        dc: HDC,
        category: DeviceCategory,
        left: i32,
        top: i32,
        dpi: u32,
        surface: u32,
        ink: u32,
    ) {
        let p = |n| px((n * GLYPH_DIP + 8) / 16, dpi);
        let r = |x, y, w, h| RECT {
            left: left + p(x),
            top: top + p(y),
            right: left + p(x + w),
            bottom: top + p(y + h),
        };
        let stroke = p(dt::BORDER).max(1);
        let draw_line = |x, y, x2, y2| {
            line(
                dc,
                left + p(x),
                top + p(y),
                left + p(x2),
                top + p(y2),
                ink,
                stroke,
            )
        };
        match category {
            DeviceCategory::Mouse => {
                rounded(dc, r(3, 0, 10, 16), p(5), surface, ink, stroke);
                draw_line(3, 6, 13, 6);
                draw_line(8, 1, 8, 6);
                fill(dc, r(7, 2, 2, 3), ink);
            }
            DeviceCategory::Keyboard => {
                rounded(dc, r(0, 3, 16, 11), p(2), surface, ink, stroke);
                for y in [5, 8] {
                    for x in [2, 5, 8, 11, 14] {
                        fill(dc, r(x, y, 1, 1), ink);
                    }
                }
                fill(dc, r(4, 11, 8, 1), ink);
            }
            DeviceCategory::Headset => {
                // Open-bottom band and two earcups, unlike closed mouse outline.
                draw_line(2, 10, 2, 5);
                draw_line(2, 5, 5, 2);
                draw_line(5, 2, 11, 2);
                draw_line(11, 2, 14, 5);
                draw_line(14, 5, 14, 10);
                rounded(dc, r(0, 8, 5, 7), p(2), surface, ink, stroke);
                rounded(dc, r(11, 8, 5, 7), p(2), surface, ink, stroke);
                draw_line(12, 15, 9, 15);
            }
            DeviceCategory::Controller => {
                rounded(dc, r(0, 4, 16, 10), p(4), surface, ink, stroke);
                fill(dc, r(3, 6, 2, 6), ink);
                fill(dc, r(1, 8, 6, 2), ink);
                fill(dc, r(10, 6, 2, 2), ink);
                fill(dc, r(13, 9, 2, 2), ink);
            }
            DeviceCategory::Other => {
                rounded(dc, r(2, 2, 12, 12), p(3), surface, ink, stroke);
                rounded(dc, r(6, 6, 4, 4), p(1), ink, ink, stroke);
            }
        }
    }

    unsafe extern "system" fn button_proc(
        hwnd: HWND,
        msg: u32,
        wp: WPARAM,
        lp: LPARAM,
        id: usize,
        _data: usize,
    ) -> LRESULT {
        unsafe {
            match msg {
                WM_MOUSEACTIVATE => return MA_NOACTIVATE as LRESULT,
                WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                    // Native button accessibility remains; intercept mouse
                    // focus acquisition so an ordinary click-down never
                    // activates this tool window.
                    SetPropW(hwnd, w!("KaijuWidgetPressed"), 1usize as _);
                    let mut track = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    TrackMouseEvent(&mut track);
                    InvalidateRect(hwnd, null(), 0);
                    return 0;
                }
                WM_LBUTTONUP => {
                    if !RemovePropW(hwnd, w!("KaijuWidgetPressed")).is_null() {
                        SendMessageW(GetParent(hwnd), WM_COMMAND, BUTTON_ID, hwnd as isize);
                        InvalidateRect(hwnd, null(), 0);
                    }
                    return 0;
                }
                WM_MOUSELEAVE | WM_CANCELMODE | WM_CAPTURECHANGED => {
                    if !RemovePropW(hwnd, w!("KaijuWidgetPressed")).is_null() {
                        InvalidateRect(hwnd, null(), 0);
                    }
                }
                WM_NCDESTROY => {
                    RemovePropW(hwnd, w!("KaijuWidgetPressed"));
                    RemoveWindowSubclass(hwnd, Some(button_proc), id);
                }
                _ => {}
            }
            DefSubclassProc(hwnd, msg, wp, lp)
        }
    }

    #[cfg(test)]
    #[test]
    fn native_notification_host_uses_stable_identity_recovers_and_never_deletes_for_strip() {
        let owner = unsafe {
            CreateWindowExW(
                WS_EX,
                w!("STATIC"),
                w!("Mock dashboard owner"),
                WS_POPUP,
                0,
                0,
                120,
                80,
                null_mut(),
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            )
        };
        assert!(!owner.is_null());
        let mut widget = TaskbarWidget::new_mock_for_test(owner, WM_APP + 0x71).unwrap();
        let mock = MockShell::default();
        widget.shell = Box::new(mock.clone());
        assert_ne!(widget.tray_hwnd, widget.hwnd);
        unsafe {
            assert!(GetWindow(widget.tray_hwnd, GW_OWNER).is_null());
            assert_eq!(IsWindowVisible(widget.tray_hwnd), 0);
            if !widget.hwnd.is_null() {
                assert!(GetWindow(widget.hwnd, GW_OWNER).is_null());
            }
        }
        // Deny the startup registration. It must retry without UIA or
        // requiring any actual device scan or currently displayed reading.
        mock.0.borrow_mut().reject.extend([NIM_ADD, NIM_MODIFY]);
        widget.refresh_anchor(true);
        assert_eq!(mock.0.borrow().calls, [NIM_ADD, NIM_MODIFY]);
        assert!(!widget.mock_native_registered_for_test());
        assert!(widget.diagnostics().contains("rejected"));
        widget.refresh_anchor(true);
        assert_eq!(mock.0.borrow().calls, [NIM_ADD, NIM_MODIFY]);
        widget.fallback_retry_at = Instant::now();
        widget.refresh_anchor(true);
        assert!(widget.mock_native_registered_for_test());
        assert_eq!(&mock.0.borrow().calls[2..], [NIM_ADD, NIM_SETVERSION]);
        assert!(widget.diagnostics().contains("location unknown"));
        assert!(widget.probe.is_none());
        // Routine refresh and hide/minimize of the actual owner are not
        // registrations, removals, or changes in callback identity.
        unsafe {
            ShowWindow(owner, SW_HIDE);
            ShowWindow(owner, SW_MINIMIZE);
            ShowWindow(owner, SW_HIDE);
        }
        widget.refresh_anchor(true);
        let accepted = mock.0.borrow().calls.len();
        let cached_icon = widget.fallback_icon;
        assert!(widget.fallback_icon_actual);
        widget.placed = Some((10, 10, 88, 32, 96, 0));
        widget.update_fallback_status();
        assert!(widget.availability().contains("registered"));
        widget.taskbar_created();
        widget.refresh_anchor(true);
        assert_eq!(mock.0.borrow().calls.len(), accepted);
        assert!(widget.mock_native_registered_for_test());
        // Simulate a silent notification-area reset with no TaskbarCreated
        // broadcast. Same-key MODIFY fails, ADD recovers the icon.
        mock.0.borrow_mut().registered = false;
        widget.fallback.verified_at = Some(Instant::now() - FALLBACK_HEARTBEAT);
        widget.fallback_retry_at = Instant::now();
        widget.refresh_anchor(true);
        assert_eq!(
            &mock.0.borrow().calls[accepted..],
            [NIM_MODIFY, NIM_ADD, NIM_SETVERSION]
        );
        assert!(widget.mock_native_registered_for_test());
        assert_eq!(
            widget.fallback_icon, cached_icon,
            "steady heartbeat allocated a different icon"
        );
        // Only our correct v4 ID and activation may open Devices.
        unsafe {
            let mut msg = MSG::default();
            SendMessageW(
                widget.tray_hwnd,
                FALLBACK_MESSAGE,
                0,
                ((FALLBACK_ID + 1) << 16 | NIN_SELECT) as isize,
            );
            assert_eq!(
                PeekMessageW(&mut msg, owner, WM_APP + 0x71, WM_APP + 0x71, PM_REMOVE),
                0
            );
            SendMessageW(
                widget.tray_hwnd,
                FALLBACK_MESSAGE,
                0,
                (FALLBACK_ID << 16 | NIN_SELECT) as isize,
            );
            assert_ne!(
                PeekMessageW(&mut msg, owner, WM_APP + 0x71, WM_APP + 0x71, PM_REMOVE),
                0
            );
        }
        // Explicit Explorer recreation re-registers, but geometry-only
        // invalidation above did not remove the user's native icon.
        mock.0.borrow_mut().registered = false;
        let before = mock.0.borrow().calls.len();
        widget.explorer_restarted();
        widget.refresh_anchor(true);
        assert_eq!(&mock.0.borrow().calls[before..], [NIM_ADD, NIM_SETVERSION]);
        mock.0.borrow_mut().reject.push_back(NIM_DELETE);
        widget.refresh_anchor(false);
        assert!(widget.cleanup_pending());
        assert!(!widget.mock_native_registered_for_test());
        let before = mock.0.borrow().calls.len();
        widget.refresh_anchor(false);
        assert_eq!(mock.0.borrow().calls.len(), before);
        widget.fallback_retry_at = Instant::now();
        widget.refresh_anchor(false);
        assert!(!widget.cleanup_pending());
        assert!(!mock.0.borrow().registered);
        assert!(widget.probe.is_none());
        let host = widget.tray_hwnd;
        drop(widget);
        unsafe {
            assert_eq!(IsWindow(host), 0);
            DestroyWindow(owner);
        }
    }

    #[cfg(test)]
    #[test]
    fn native_shell_only_registration_does_not_require_a_strip_window() {
        let mut widget = TaskbarWidget::new_mock_for_test(null_mut(), WM_APP + 0x72).unwrap();
        if !widget.hwnd.is_null() {
            unsafe {
                DestroyWindow(widget.hwnd);
            }
        }
        widget.hwnd = null_mut();
        widget.state.button.set(null_mut());
        widget.strip_preferred = true;
        widget.refresh_anchor(true);
        assert!(widget.mock_native_registered_for_test());
        assert!(widget.probe.is_none());
        assert!(widget.diagnostics().contains("Strip window unavailable"));
        widget.refresh_anchor(false);
        assert!(!widget.mock_native_registered_for_test());
    }

    #[cfg(test)]
    #[test]
    fn native_disabled_icon_removal_stays_pending_until_explorer_restart() {
        // Mock registration only. cfg(test) prevents every shell icon call.
        let mut widget = TaskbarWidget::new(null_mut(), WM_APP + 0x71).unwrap();
        widget.enabled = true;
        widget.fallback.accepted(Some(FallbackPresentation {
            level: Some(50),
            category: DeviceCategory::Mouse,
            tooltip: "50% mock".into(),
        }));
        widget.state.fallback_active.set(true);
        widget.hide();
        assert!(widget.cleanup_pending());
        assert!(!widget.state.fallback_active.get());
        let retry = widget.fallback_retry_at;
        assert!(widget.availability().contains("removal pending"));
        widget.refresh_anchor(false);
        assert!(widget.cleanup_pending());
        assert_eq!(widget.fallback_retry_at, retry);
        assert!(widget.probe.is_none());
        widget.explorer_restarted();
        widget.refresh_anchor(false);
        assert!(!widget.cleanup_pending());
        assert!(widget.fallback.presented.is_none());
        assert!(widget.probe.is_none());
    }

    #[cfg(test)]
    #[test]
    fn native_fallback_glyph_and_tooltip_report_exact_estimated_and_expired_readings() {
        let mut reading = Reading {
            entries: vec![
                WidgetEntry {
                    name: "Mouse\0long long long name with 😀 emoji".into(),
                    category: DeviceCategory::Mouse,
                    percent: Some(50),
                    estimated: true,
                },
                WidgetEntry {
                    name: "Headset".into(),
                    category: DeviceCategory::Headset,
                    percent: Some(90),
                    estimated: false,
                },
            ],
            scanned: Some(Instant::now()),
            source_deadline: None,
            summary: String::new(),
        };
        let first = fallback_presentation(&reading);
        assert_eq!(first.level, Some(50));
        assert_eq!(first.category, DeviceCategory::Mouse);
        assert!(first.tooltip.contains("lowest ~50% estimated"));
        assert!(first.tooltip.contains("Mouse"));
        assert!(!first.tooltip.contains('\0'));
        assert!(first.tooltip.encode_utf16().count() <= 127);
        reading.entries.remove(0);
        let exact = fallback_presentation(&reading);
        assert_eq!(exact.level, Some(90));
        assert_eq!(exact.category, DeviceCategory::Headset);
        assert!(exact.tooltip.contains("Headset") && exact.tooltip.contains("90%"));
        reading.source_deadline = Some(Instant::now());
        let expired = fallback_presentation(&reading);
        assert_eq!(expired.level, None);
        assert!(expired.tooltip.contains("unknown") && !expired.tooltip.contains("90"));
        for level in [Some(0), Some(50), Some(100), None] {
            let icon = fallback_icon(DeviceCategory::Mouse, level);
            assert!(!icon.is_null(), "native fallback icon allocation failed");
            unsafe { DestroyIcon(icon) };
        }
    }

    // Measure the actual system message font on a memory DC only. At large
    // accessibility scale the anchor may be unavailable (correctly hidden),
    // but the rendered candidate must still accommodate all text if it fits.
    #[cfg(test)]
    #[test]
    fn measured_widget_badge_and_percentage_fit_at_dpi_and_text_scale() {
        use windows_sys::Win32::Foundation::SIZE;
        for dpi in [96, 144, 192] {
            for scale in [100, 225] {
                let state = State {
                    owner: null_mut(),
                    open_message: 0,
                    button: Cell::new(null_mut()),
                    dpi: Cell::new(dpi),
                    text_scale: Cell::new(scale),
                    reading: RefCell::new(Reading::default()),
                    font: Cell::new(null_mut()),
                    visible: Cell::new(1),
                    show_more: Cell::new(false),
                    fallback_active: Cell::new(false),
                    fallback_v4: Cell::new(false),
                };
                state.font();
                assert!(
                    !state.font.get().is_null(),
                    "system widget font unavailable"
                );
                unsafe {
                    let dc = CreateCompatibleDC(null_mut());
                    assert!(!dc.is_null(), "GDI memory DC unavailable");
                    let old = SelectObject(dc, state.font.get());
                    assert!(!old.is_null() && old as isize != -1);
                    let measure = |text: &str| {
                        let chars: Vec<u16> = text.encode_utf16().collect();
                        let mut size = SIZE::default();
                        assert_ne!(
                            GetTextExtentPoint32W(
                                dc,
                                chars.as_ptr(),
                                chars.len() as i32,
                                &mut size
                            ),
                            0
                        );
                        size
                    };
                    let percent = measure("~100%");
                    let badge = measure("+11");
                    SelectObject(dc, old);
                    DeleteDC(dc);
                    for layout in strip_options(12, scale) {
                        let stroke = px(dt::BORDER, dpi).max(1);
                        let card_width = px(layout.width, dpi) - 2 * stroke;
                        let card_height = px(layout.height, dpi) - 2 * stroke;
                        let more_width = if layout.show_more {
                            px(scaled_dip(MORE_DIP, scale), dpi)
                        } else {
                            0
                        };
                        let slot = (card_width - more_width) / layout.visible as i32;
                        let content_width = slot
                            - px(dt::MICRO, dpi)
                            - px(GLYPH_DIP + dt::MICRO, dpi)
                            - px(dt::MICRO, dpi);
                        assert!(
                            percent.cx <= content_width && percent.cy <= card_height,
                            "~100% does not fit: {dpi} DPI/{scale}% measured {}x{}, available {content_width}x{card_height}",
                            percent.cx,
                            percent.cy
                        );
                        if layout.show_more {
                            let badge_width = more_width - 2 * px(dt::MICRO, dpi);
                            assert!(
                                badge.cx <= badge_width && badge.cy <= card_height,
                                "+11 does not fit: {dpi} DPI/{scale}% measured {}x{}, available {badge_width}x{card_height}",
                                badge.cx,
                                badge.cy
                            );
                        }
                    }
                }
            }
        }
    }

    unsafe extern "system" fn tray_window_proc(
        hwnd: HWND,
        msg: u32,
        wp: WPARAM,
        lp: LPARAM,
    ) -> LRESULT {
        unsafe {
            if msg == WM_NCCREATE {
                let create = &*(lp as *const CREATESTRUCTW);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
                return 1;
            }
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const State;
            if ptr.is_null() {
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
            let state = &*ptr;
            match msg {
                FALLBACK_MESSAGE => {
                    let version4 = state.fallback_v4.get();
                    let (id, event) = if version4 {
                        ((lp as u32) >> 16, lp as u32 & 0xffff)
                    } else {
                        (wp as u32, lp as u32)
                    };
                    if state.fallback_active.get()
                        && id == FALLBACK_ID
                        && (event == NIN_SELECT
                            || event == (NIN_SELECT | NINF_KEY)
                            || (!version4 && event == WM_LBUTTONUP))
                    {
                        PostMessageW(state.owner, state.open_message, 0, 0);
                    }
                    0
                }
                WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
                WM_NCDESTROY => {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    DefWindowProcW(hwnd, msg, wp, lp)
                }
                _ => DefWindowProcW(hwnd, msg, wp, lp),
            }
        }
    }

    unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        unsafe {
            if msg == WM_NCCREATE {
                let create = &*(lp as *const CREATESTRUCTW);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
                return 1;
            }
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const State;
            if ptr.is_null() {
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
            let state = &*ptr;
            match msg {
                WM_CREATE => {
                    state.button.set(CreateWindowExW(
                        0,
                        w!("BUTTON"),
                        w!("Open Devices"),
                        WS_CHILD | WS_VISIBLE | BS_OWNERDRAW as u32,
                        0,
                        0,
                        0,
                        0,
                        hwnd,
                        BUTTON_ID as _,
                        GetModuleHandleW(null()),
                        null(),
                    ));
                    if state.button.get().is_null() {
                        return -1;
                    }
                    if SetWindowSubclass(state.button.get(), Some(button_proc), 1, 0) == 0 {
                        return -1;
                    }
                    0
                }
                WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
                WM_ERASEBKGND => 1,
                WM_DRAWITEM => {
                    let item = &*(lp as *const DRAWITEMSTRUCT);
                    if item.hwndItem == state.button.get() {
                        draw(
                            state,
                            item.hDC,
                            item.rcItem,
                            item.itemState & ODS_SELECTED != 0
                                || !GetPropW(item.hwndItem, w!("KaijuWidgetPressed")).is_null(),
                        );
                        1
                    } else {
                        0
                    }
                }
                WM_PRINTCLIENT | WM_PRINT => {
                    let mut bounds = RECT::default();
                    GetClientRect(hwnd, &mut bounds);
                    draw(state, wp as HDC, bounds, false);
                    0
                }
                WM_PAINT => {
                    let mut ps = PAINTSTRUCT::default();
                    BeginPaint(hwnd, &mut ps);
                    EndPaint(hwnd, &ps);
                    0
                }
                WM_COMMAND
                    if wp & 0xffff == BUTTON_ID && (wp >> 16) & 0xffff == BN_CLICKED as usize =>
                {
                    PostMessageW(state.owner, state.open_message, 0, 0);
                    0
                }
                WM_NCDESTROY => {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    DefWindowProcW(hwnd, msg, wp, lp)
                }
                _ => DefWindowProcW(hwnd, msg, wp, lp),
            }
        }
    }
}
#[cfg(windows)]
pub use native::TaskbarWidget;
#[cfg(all(windows, test))]
pub(crate) use native::capture_tray_icons_for_test;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_numbers_and_unknown_age_are_distinct() {
        assert_eq!(percent_label(Some(0), false), "0%");
        assert_eq!(percent_label(Some(100), false), "100%");
        assert_eq!(percent_label(Some(100), true), "~100%");
        assert_eq!(percent_label(None, true), "?");
        assert_eq!(percent_label(None, false), "?");
        assert_eq!(percent_label(Some(255), false), "?");
        assert_eq!(
            current_percent(Some(42), Some(Duration::from_secs(179))),
            Some(42)
        );
        assert_eq!(current_percent(Some(42), Some(READING_MAX_AGE)), None);
        assert_eq!(current_percent(Some(42), None), None);
    }
    #[test]
    fn canceled_or_expired_anchor_observation_is_rejected() {
        assert!(observation_is_fresh(4, 4, Duration::from_millis(2_499)));
        assert!(!observation_is_fresh(4, 4, ANCHOR_MAX_AGE));
        assert!(!observation_is_fresh(4, 5, Duration::ZERO));
        assert!(!observation_is_fresh(5, 4, Duration::ZERO));
    }

    #[test]
    fn bounded_fallbacks_preserve_order_and_disclose_partial() {
        assert!(strip_options(0, 100).is_empty());
        let one = strip_options(1, 100);
        assert_eq!(one.len(), 1);
        assert!(!one[0].show_more);
        let many = strip_options(12, 100);
        assert_eq!(many.len(), 8);
        assert_eq!(many[0].visible, MAX_VISIBLE);
        assert!(many[0].show_more);
        assert_eq!(many.last().unwrap().visible, 1);
        assert!(!many.last().unwrap().show_more);
        assert!(many.windows(2).all(|pair| pair[0].width > pair[1].width));
        assert_eq!(
            strip_status(2, 5),
            "Showing 2 of 5 selected; not enough taskbar space."
        );
        assert_eq!(
            strip_status(4, 6),
            "Showing 4 of 6 selected; widget displays up to 4."
        );
        assert!(strip_status(0, 0).contains("No devices"));
    }

    #[test]
    fn category_tray_rasters_are_distinct_and_battery_gauge_handles_unknown() {
        let categories = [
            DeviceCategory::Mouse,
            DeviceCategory::Keyboard,
            DeviceCategory::Headset,
            DeviceCategory::Controller,
            DeviceCategory::Other,
        ];
        let icons: Vec<_> = categories
            .iter()
            .map(|c| tray_pixels(*c, Some(50)))
            .collect();
        for i in 0..icons.len() {
            for j in 0..i {
                assert_ne!(icons[i], icons[j]);
            }
        }
        for c in categories {
            let empty = tray_pixels(c, Some(0));
            let full = tray_pixels(c, Some(100));
            let unknown = tray_pixels(c, None);
            assert_eq!(&empty[..192], &full[..192]);
            assert_ne!(empty, full);
            assert_ne!(unknown, empty);
            assert_ne!(unknown, full);
            assert_eq!(empty[12 * 16 + 8], 0xff000000);
            assert_eq!(empty[15 * 16 + 8], 0xffffffff);
            assert_eq!(empty[13 * 16 + 8], 0xff202020);
            assert_eq!(full[13 * 16 + 8], 0xffffffff);
        }
    }

    #[test]
    fn unplaced_taskbar_probes_back_off_without_increasing_active_evidence_age() {
        assert_eq!(
            (0..=5)
                .map(|n| unplaced_probe_delay(n).as_secs())
                .collect::<Vec<_>>(),
            vec![5, 5, 10, 20, 30, 30]
        );
        assert_eq!(unplaced_probe_delay(u8::MAX), Duration::from_secs(30));
        assert_eq!(ANCHOR_MAX_AGE, Duration::from_millis(2500));
    }

    #[test]
    fn fallback_registration_retries_fails_closed_and_restarts_after_explorer() {
        let first = FallbackPresentation {
            level: Some(56),
            category: DeviceCategory::Mouse,
            tooltip: "G903: ~56% estimated".into(),
        };
        let unknown = FallbackPresentation {
            level: None,
            category: DeviceCategory::Mouse,
            tooltip: "G903: unknown".into(),
        };
        let mut lifecycle = FallbackLifecycle::default();
        assert_eq!(lifecycle.action(None), FallbackAction::None);
        assert_eq!(lifecycle.action(Some(&first)), FallbackAction::Add);
        // Failed add is not a claimed registered icon; retry.
        assert_eq!(lifecycle.action(Some(&first)), FallbackAction::Add);
        lifecycle.accepted(Some(first.clone()));
        assert_eq!(lifecycle.action(Some(&first)), FallbackAction::None);
        assert_eq!(lifecycle.action(Some(&unknown)), FallbackAction::Modify);
        // Failed modify remains pending. Successful unknown replacement
        // does not keep the old level or cause repeat modify calls.
        assert_eq!(lifecycle.action(Some(&unknown)), FallbackAction::Modify);
        lifecycle.accepted(Some(unknown.clone()));
        assert_eq!(lifecycle.action(Some(&unknown)), FallbackAction::None);
        assert_eq!(lifecycle.action(None), FallbackAction::Delete);
        // Failed delete retains registration and blocks overlay transition.
        assert_eq!(lifecycle.action(None), FallbackAction::Delete);
        lifecycle.accepted(None);
        assert_eq!(lifecycle.action(None), FallbackAction::None);
        lifecycle.accepted(Some(first.clone()));
        lifecycle.restart();
        assert_eq!(lifecycle.action(Some(&first)), FallbackAction::Add);
        assert_eq!(lifecycle.action(None), FallbackAction::None);
    }

    #[test]
    fn reconcile_drives_same_identity_add_modify_heartbeat_and_delete_recovery() {
        let now = Instant::now();
        let presentation = FallbackPresentation {
            level: None,
            category: DeviceCategory::Mouse,
            tooltip: "unknown".into(),
        };
        let mut lifecycle = FallbackLifecycle::default();
        let mut operations = Vec::new();
        assert_eq!(
            lifecycle.reconcile(Some(presentation.clone()), now, |op| {
                operations.push(op);
                false
            }),
            FallbackResult::Failed
        );
        assert_eq!(operations, [FallbackAction::Add, FallbackAction::Modify]);
        assert!(lifecycle.presented.is_none());
        operations.clear();
        assert_eq!(
            lifecycle.reconcile(Some(presentation.clone()), now, |op| {
                operations.push(op);
                true
            }),
            FallbackResult::Registered { added: true }
        );
        assert_eq!(operations, [FallbackAction::Add]);
        operations.clear();
        assert_eq!(
            lifecycle.reconcile(Some(presentation.clone()), now, |_| panic!(
                "unchanged must not call shell"
            )),
            FallbackResult::Unchanged
        );
        assert_eq!(
            lifecycle.reconcile(Some(presentation.clone()), now + FALLBACK_HEARTBEAT, |op| {
                operations.push(op);
                op == FallbackAction::Add
            }),
            FallbackResult::Registered { added: true }
        );
        assert_eq!(operations, [FallbackAction::Modify, FallbackAction::Add]);
        operations.clear();
        assert_eq!(
            lifecycle.reconcile(None, now + FALLBACK_HEARTBEAT, |op| {
                operations.push(op);
                false
            }),
            FallbackResult::Failed
        );
        assert_eq!(operations, [FallbackAction::Delete]);
        assert!(lifecycle.presented.is_some());
        assert!(lifecycle.verified_at.is_none());
        assert_eq!(
            lifecycle.reconcile(None, now, |_| true),
            FallbackResult::Removed
        );
        assert!(lifecycle.presented.is_none());
    }

    #[test]
    fn fallback_tooltip_truncates_without_splitting_utf16_or_embedding_controls() {
        assert_eq!(utf16_truncate("A\0B\nC", 30), "A B C");
        assert_eq!(utf16_truncate("😀😀😀", 5), "😀😀…");
        assert_eq!(utf16_truncate("a", 0), "");
        assert_eq!(utf16_truncate("😀", 1), "…");
    }

    #[test]
    fn taskbar_widget_remains_on_shared_grid_at_text_scale() {
        assert_eq!(
            (
                strip_options(1, 100)[0].width,
                strip_options(1, 100)[0].height
            ),
            (96, 32)
        );
        for scale in [100, 125, 150, 175, 200, 225] {
            let layout = strip_options(1, scale)[0];
            let (w, h) = (layout.width, layout.height);
            assert!(w >= WIDTH_DIP && h >= HEIGHT_DIP && w % dt::UNIT == 0 && h % dt::UNIT == 0);
        }
        let layout = strip_options(1, 225)[0];
        assert_eq!((layout.width, layout.height), (216, 72));
    }
}
