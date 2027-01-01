//! A separately owned native non-activating widget, never a shell child.
//! Placement is a fresh verified observation from taskbar_anchor; do not
//! manufacture a taskbar slot or move/reparent any shell HWND.
use crate::design_tokens as dt;
use std::time::{Duration, Instant};

// Compact category + numeric readback. Retain room for the widest ~100%
// estimate in the system value font; the redundant meter is omitted.
pub const WIDTH_DIP: i32 = 21 * dt::UNIT;
pub const MAX_VISIBLE: usize = 4;
pub const MORE_DIP: i32 = 10 * dt::UNIT;
pub const HEIGHT_DIP: i32 = 8 * dt::UNIT;
const READING_MAX_AGE: Duration = Duration::from_secs(180);
const ANCHOR_MAX_AGE: Duration = Duration::from_millis(2500);
const FALLBACK_PROBE_INTERVAL: Duration = Duration::from_secs(5);
const FALLBACK_RETRY_INTERVAL: Duration = Duration::from_secs(2);
const FALLBACK_RECOVERY_BACKOFF: Duration = Duration::from_secs(30);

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
    tooltip: String,
}

#[derive(Default)]
struct FallbackLifecycle {
    presented: Option<FallbackPresentation>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FallbackAction {
    Add,
    Modify,
    Delete,
    None,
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

    fn accepted(&mut self, desired: Option<FallbackPresentation>) {
        self.presented = desired;
    }

    fn restart(&mut self) {
        self.presented = None;
    }
}

// Require two independent matching shell observations before removing a
// working fallback. A failed fresh recheck after removal backs off for 30s;
// routine probes never cause a five-second disappearing/reappearing loop.
struct FallbackRecovery<T> {
    previous: Option<(T, Instant)>,
    confirmed: bool,
    retry_at: Instant,
}

impl<T: Copy + Eq> FallbackRecovery<T> {
    fn new(now: Instant) -> Self {
        Self {
            previous: None,
            confirmed: false,
            retry_at: now,
        }
    }

    fn observe(&mut self, candidate: Option<T>, at: Instant) {
        self.confirmed = candidate.is_some_and(|next| {
            self.previous.is_some_and(|(old, earlier)| {
                old == next
                    && at > earlier
                    && at.duration_since(earlier) <= FALLBACK_PROBE_INTERVAL + ANCHOR_MAX_AGE
            })
        });
        self.previous = candidate.map(|value| (value, at));
    }

    fn may_switch(&self, now: Instant) -> bool {
        self.confirmed && now >= self.retry_at
    }

    fn invalidate(&mut self) {
        self.previous = None;
        self.confirmed = false;
    }

    fn backoff(&mut self, now: Instant) {
        self.invalidate();
        self.retry_at = now + FALLBACK_RECOVERY_BACKOFF;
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
    use crate::peripherals::{DeviceCategory, PeripheralSnapshot};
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
                NOTIFYICONDATAW, RemoveWindowSubclass, SetWindowSubclass, Shell_NotifyIconW,
            },
            WindowsAndMessaging::*,
        },
    };
    use windows_sys::core::w;

    const CLASS: windows_sys::core::PCWSTR = w!("KaijuBatteryTaskbarWidget");
    const BUTTON_ID: usize = 1;
    const FALLBACK_ID: u32 = 1;
    const FALLBACK_MESSAGE: u32 = WM_APP + 0x41;
    const WS_EX: u32 = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;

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
            .filter_map(|entry| current(entry).map(|n| (n, entry.estimated)))
            .min();
        let level = lowest.map(|(n, _)| n);
        let total = reading.entries.len();
        let mut tooltip = if total > 1 {
            match lowest {
                Some((n, true)) => format!("Kaiju battery, lowest ~{n}% estimated: "),
                Some((n, false)) => format!("Kaiju battery, lowest {n}%: "),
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
            tooltip: utf16_truncate(&tooltip, 127),
        }
    }

    // A neutral black/white outlined 16-unit battery glyph remains readable
    // against light, dark and high contrast shell backgrounds. No number is
    // invented for unknown data; use an open slash instead. The Shell tooltip
    // carries exact/estimated percentages and actual device identities.
    fn fallback_icon(level: Option<u8>) -> HICON {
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
            pixels.fill(0);
            let p = |n: i32| n * size / 16;
            let mut draw = |x: i32, y: i32, right: i32, bottom: i32, argb: u32| {
                for py in p(y)..p(bottom) {
                    for px in p(x)..p(right) {
                        pixels[(py * size + px) as usize] = argb;
                    }
                }
            };
            draw(0, 3, 14, 13, 0xff000000);
            draw(1, 4, 13, 12, 0xffffffff);
            draw(2, 5, 12, 11, 0xff000000);
            draw(14, 6, 16, 10, 0xff000000);
            draw(14, 7, 15, 9, 0xffffffff);
            if let Some(value) = level.filter(|&p| p <= 100) {
                let units = (8 * i32::from(value) + 50) / 100;
                if units > 0 {
                    draw(3, 6, 3 + units, 10, 0xffffffff);
                }
            } else {
                for i in 0..4 {
                    draw(5 + i, 9 - i, 6 + i, 10 - i, 0xffffffff);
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
                    dt::VALUE.size * self.text_scale.get() as i32 / 100,
                    self.dpi.get(),
                );
                lf.lfWeight = FW_SEMIBOLD as i32;
                let font = CreateFontIndirectW(&lf);
                if !font.is_null() {
                    let old = self.font.replace(font);
                    SendMessageW(self.button.get(), WM_SETFONT, font as usize, 0);
                    if !old.is_null() {
                        DeleteObject(old);
                    }
                }
            }
        }
        fn caption(&self) {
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
                while let Ok(r) = requests.recv() {
                    // A shell query can take a meaningful fraction of the
                    // anchor lifetime. Age the evidence from the beginning,
                    // not from the time its potentially stale snapshot returns.
                    let at = Instant::now();
                    let sizes: Vec<_> = r.options.iter().map(|o| (o.width, o.height)).collect();
                    let anchor =
                        taskbar_anchor::find_anchor_options(&sizes).and_then(|(anchor, index)| {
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
        state: Box<State>,
        probe: Option<Probe>,
        inflight: bool,
        enabled: bool,
        epoch: u64,
        observation: Option<(Anchor, StripLayout, Instant)>,
        placed: Option<(i32, i32, i32, i32, u32, usize)>,
        status: String,
        fallback: FallbackLifecycle,
        fallback_icon: HICON,
        fallback_retry_at: Instant,
        next_probe_at: Instant,
        waiting_since: Instant,
        recovery: FallbackRecovery<(Anchor, StripLayout)>,
        rechecking_after_delete: bool,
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
            let hwnd = unsafe {
                CreateWindowExW(
                    WS_EX,
                    CLASS,
                    w!("Kaiju peripheral battery"),
                    WS_POPUP,
                    0,
                    0,
                    0,
                    0,
                    owner,
                    null_mut(),
                    hinstance,
                    (&*state as *const State).cast(),
                )
            };
            if hwnd.is_null() {
                return Err(format!(
                    "Could not create taskbar battery widget: {}",
                    std::io::Error::last_os_error()
                ));
            }
            if state.button.get().is_null() {
                unsafe {
                    DestroyWindow(hwnd);
                }
                return Err("Could not create taskbar battery button.".into());
            }
            state.font();
            state.caption();
            Ok(Self {
                hwnd,
                state,
                probe: None,
                inflight: false,
                enabled: false,
                epoch: 0,
                observation: None,
                placed: None,
                status: "Taskbar battery widget off.".into(),
                fallback: FallbackLifecycle::default(),
                fallback_icon: null_mut(),
                fallback_retry_at: Instant::now(),
                next_probe_at: Instant::now(),
                waiting_since: Instant::now(),
                recovery: FallbackRecovery::new(Instant::now()),
                rechecking_after_delete: false,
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
            self.state.reading.replace(Reading {
                entries,
                scanned: fresh.then(Instant::now),
                source_deadline: snapshot.source_deadline,
                summary,
            });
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
            self.state.caption();
            if count > 0 && self.enabled && self.fallback.presented.is_some() {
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

        fn fallback_data(&self) -> NOTIFYICONDATAW {
            // Use HWND + a stable application ID rather than a GUID whose
            // Shell registration is bound to the unsigned portable exe path.
            NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: self.hwnd,
                uID: FALLBACK_ID,
                ..Default::default()
            }
        }

        fn release_fallback_icon(&mut self) {
            if !self.fallback_icon.is_null() {
                unsafe { DestroyIcon(self.fallback_icon) };
                self.fallback_icon = null_mut();
            }
        }

        fn remove_fallback(&mut self) -> bool {
            if self.fallback.action(None) != FallbackAction::Delete {
                return true;
            }
            // CI owns mock HWNDs only; it never adds or removes a real icon.
            let removed =
                !cfg!(test) && unsafe { Shell_NotifyIconW(NIM_DELETE, &self.fallback_data()) != 0 };
            if removed {
                self.fallback.accepted(None);
                self.state.fallback_active.set(false);
                self.state.fallback_v4.set(false);
                self.release_fallback_icon();
            }
            removed
        }

        fn show_fallback(&mut self) {
            let presentation = fallback_presentation(&self.state.reading.borrow());
            let mut action = self.fallback.action(Some(&presentation));
            if action == FallbackAction::None && !self.state.fallback_active.get() {
                action = FallbackAction::Modify;
            }
            if action == FallbackAction::None {
                self.status = "No safe strip; battery icon in notification area. If hidden, drag it from Show hidden icons.".into();
                return;
            }
            if cfg!(test) || Instant::now() < self.fallback_retry_at {
                return;
            }
            self.fallback_retry_at = Instant::now() + FALLBACK_RETRY_INTERVAL;
            let icon = fallback_icon(presentation.level);
            if icon.is_null() {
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
            let operation = if action == FallbackAction::Add {
                NIM_ADD
            } else {
                NIM_MODIFY
            };
            if unsafe { Shell_NotifyIconW(operation, &data) } == 0 {
                unsafe { DestroyIcon(icon) };
                // A failed modification may mean Explorer has restarted.
                // Never leave our previously registered icon claiming a stale
                // percentage: try deleting it; a later add retries normally.
                let _ = self.remove_fallback();
                self.status = "Battery icon unavailable. Retrying notification area.".into();
                return;
            }
            if action == FallbackAction::Add {
                data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
                self.state
                    .fallback_v4
                    .set(unsafe { Shell_NotifyIconW(NIM_SETVERSION, &data) } != 0);
            }
            self.fallback.accepted(Some(presentation));
            if self.rechecking_after_delete {
                self.rechecking_after_delete = false;
                self.recovery.backoff(Instant::now());
            }
            self.state.fallback_active.set(true);
            self.release_fallback_icon();
            self.fallback_icon = icon;
            self.status =
                "No safe strip; battery icon in notification area. If hidden, drag it from Show hidden icons."
                    .into();
        }

        pub fn explorer_restarted(&mut self) {
            // Explorer destroyed its prior notification-area registration.
            // Re-add on the next refresh if a safe separate strip is absent.
            self.fallback.restart();
            self.state.fallback_active.set(false);
            self.state.fallback_v4.set(false);
            self.release_fallback_icon();
            self.fallback_retry_at = Instant::now();
            self.recovery = FallbackRecovery::new(Instant::now());
            self.rechecking_after_delete = false;
            self.taskbar_created();
        }

        fn withdraw(&mut self) {
            self.placed = None;
            if unsafe { IsWindowVisible(self.hwnd) } != 0 {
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
            self.recovery.invalidate();
            self.rechecking_after_delete = false;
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
            self.waiting_since = Instant::now();
            self.recovery.invalidate();
            self.status = "Waiting for a safe taskbar slot.".into();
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
                self.status = "Waiting for a safe taskbar slot.".into();
                self.waiting_since = Instant::now();
                self.next_probe_at = Instant::now();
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
            let mut placement_failed = ended;
            if ended {
                self.probe = None;
                self.inflight = false;
                self.observation = None;
                self.status = "Taskbar placement unavailable.".into();
            }
            if let Some(observation) =
                result.filter(|r| observation_is_fresh(r.epoch, self.epoch, r.at.elapsed()))
            {
                match observation.anchor {
                    Ok((anchor, layout)) => {
                        if self.fallback.presented.is_some() {
                            self.recovery
                                .observe(Some((anchor, layout)), observation.at);
                        }
                        self.observation = Some((anchor, layout, observation.at));
                        self.status = strip_status(layout.visible, count);
                    }
                    Err(failure) => {
                        placement_failed = true;
                        self.recovery.invalidate();
                        self.observation = None;
                        self.status = failure.to_string();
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
            if place.is_some()
                && self.fallback.presented.is_some()
                && self.recovery.may_switch(Instant::now())
            {
                // Removing a tray icon can itself move the caret/other
                // controls. Never reuse the gap captured with the icon
                // present: withdraw and request a fresh observation.
                if self.remove_fallback() {
                    self.taskbar_created();
                    self.rechecking_after_delete = true;
                    return;
                }
                // Failed deletion cannot authorize a second overlay, and
                // do not keep retrying the delete every routine second.
                self.recovery.backoff(Instant::now());
            }
            if let Some(place) =
                place.filter(|p| p.2 > 0 && p.3 > 0 && self.fallback.presented.is_none())
            {
                let layout = valid.expect("verified placement").1;
                let layout_changed = self.state.visible.get() != layout.visible
                    || self.state.show_more.get() != layout.show_more;
                let changed = self.placed != Some(place) || layout_changed;
                if layout_changed {
                    self.state.visible.set(layout.visible);
                    self.state.show_more.set(layout.show_more);
                    self.state.caption();
                }
                if changed || unsafe { IsWindowVisible(self.hwnd) } == 0 {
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
                        {
                            self.placed = Some(place);
                            self.rechecking_after_delete = false;
                            InvalidateRect(self.state.button.get(), null(), 0);
                        } else {
                            self.observation = None;
                            self.withdraw();
                            placement_failed = true;
                            self.status = "Taskbar battery could not be placed.".into();
                        }
                    }
                }
            } else {
                if self.observation.is_some() && place.is_none() {
                    self.observation = None;
                    placement_failed = true;
                    self.status = "Waiting for a fresh safe taskbar slot.".into();
                }
                self.withdraw();
            }
            if self.placed.is_none()
                && (placement_failed
                    || self.fallback.presented.is_some()
                    || self.waiting_since.elapsed() >= ANCHOR_MAX_AGE)
            {
                self.show_fallback();
            }
            if !self.inflight && Instant::now() >= self.next_probe_at {
                let options = strip_options(count, self.state.text_scale.get());
                if let Some(probe) = &self.probe {
                    self.inflight = probe
                        .tx
                        .try_send(Request {
                            epoch: self.epoch,
                            options,
                        })
                        .is_ok();
                    if self.inflight && self.fallback.presented.is_some() {
                        self.next_probe_at = Instant::now() + FALLBACK_PROBE_INTERVAL;
                    }
                }
            }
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
            }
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
            let glyph_y = card.top + (card.bottom - card.top - p(dt::PANEL_INSET)) / 2;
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
                    left: glyph_x + p(dt::PANEL_INSET + dt::MICRO),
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
        let p = |n| px(n, dpi);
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
    fn native_disabled_icon_removal_stays_pending_until_explorer_restart() {
        // Mock registration only. cfg(test) prevents every shell icon call.
        let mut widget = TaskbarWidget::new(null_mut(), WM_APP + 0x71).unwrap();
        widget.enabled = true;
        widget.fallback.accepted(Some(FallbackPresentation {
            level: Some(50),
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
        assert!(first.tooltip.contains("lowest ~50% estimated"));
        assert!(first.tooltip.contains("Mouse"));
        assert!(!first.tooltip.contains('\0'));
        assert!(first.tooltip.encode_utf16().count() <= 127);
        reading.entries.remove(0);
        let exact = fallback_presentation(&reading);
        assert_eq!(exact.level, Some(90));
        assert!(exact.tooltip.contains("Headset") && exact.tooltip.contains("90%"));
        reading.source_deadline = Some(Instant::now());
        let expired = fallback_presentation(&reading);
        assert_eq!(expired.level, None);
        assert!(expired.tooltip.contains("unknown") && !expired.tooltip.contains("90"));
        for level in [Some(0), Some(50), Some(100), None] {
            let icon = fallback_icon(level);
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
                            - px(dt::PANEL_INSET + dt::MICRO, dpi)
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
                FALLBACK_MESSAGE => {
                    if state.fallback_active.get() {
                        let event = if state.fallback_v4.get() {
                            lp as u32 & 0xffff
                        } else {
                            lp as u32
                        };
                        if event == NIN_SELECT
                            || event == (NIN_SELECT | NINF_KEY)
                            || (!state.fallback_v4.get() && event == WM_LBUTTONUP)
                        {
                            PostMessageW(state.owner, state.open_message, 0, 0);
                        }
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
    fn fallback_registration_retries_fails_closed_and_restarts_after_explorer() {
        let first = FallbackPresentation {
            level: Some(56),
            tooltip: "G903: ~56% estimated".into(),
        };
        let unknown = FallbackPresentation {
            level: None,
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
    fn recovery_requires_distinct_matching_probes_and_backs_off_after_failed_recheck() {
        let now = Instant::now();
        let mut recovery = FallbackRecovery::new(now);
        recovery.observe(Some(1), now);
        recovery.observe(Some(1), now);
        assert!(!recovery.may_switch(now));
        recovery.observe(Some(1), now + FALLBACK_PROBE_INTERVAL);
        assert!(recovery.may_switch(now + FALLBACK_PROBE_INTERVAL));
        recovery.observe(Some(2), now + 2 * FALLBACK_PROBE_INTERVAL);
        assert!(!recovery.may_switch(now + 2 * FALLBACK_PROBE_INTERVAL));
        let failed = now + 3 * FALLBACK_PROBE_INTERVAL;
        recovery.backoff(failed);
        recovery.observe(Some(2), failed + FALLBACK_PROBE_INTERVAL);
        recovery.observe(Some(2), failed + 2 * FALLBACK_PROBE_INTERVAL);
        assert!(!recovery.may_switch(failed + 2 * FALLBACK_PROBE_INTERVAL));
        recovery.observe(Some(2), failed + FALLBACK_RECOVERY_BACKOFF);
        assert!(!recovery.may_switch(failed + FALLBACK_RECOVERY_BACKOFF));
        recovery.observe(
            Some(2),
            failed + FALLBACK_RECOVERY_BACKOFF + FALLBACK_PROBE_INTERVAL,
        );
        assert!(recovery.may_switch(failed + FALLBACK_RECOVERY_BACKOFF + FALLBACK_PROBE_INTERVAL));
        recovery.observe(
            None,
            failed + FALLBACK_RECOVERY_BACKOFF + 2 * FALLBACK_PROBE_INTERVAL,
        );
        assert!(
            !recovery.may_switch(failed + FALLBACK_RECOVERY_BACKOFF + 2 * FALLBACK_PROBE_INTERVAL)
        );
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
            (84, 32)
        );
        for scale in [100, 125, 150, 175, 200, 225] {
            let layout = strip_options(1, scale)[0];
            let (w, h) = (layout.width, layout.height);
            assert!(w >= WIDTH_DIP && h >= HEIGHT_DIP && w % dt::UNIT == 0 && h % dt::UNIT == 0);
        }
        let layout = strip_options(1, 225)[0];
        assert_eq!((layout.width, layout.height), (192, 72));
    }
}
