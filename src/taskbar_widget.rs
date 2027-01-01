//! A separately owned native non-activating widget, never a shell child.
//! Placement is a fresh verified observation from taskbar_anchor; do not
//! manufacture a taskbar slot or move/reparent any shell HWND.
use crate::design_tokens as dt;
use std::time::Duration;

// The extra three units fit a visibly marked ~100% estimate.
pub const WIDTH_DIP: i32 = 31 * dt::UNIT;
pub const MAX_VISIBLE: usize = 4;
pub const MORE_DIP: i32 = 10 * dt::UNIT;
pub const HEIGHT_DIP: i32 = 8 * dt::UNIT;
const READING_MAX_AGE: Duration = Duration::from_secs(180);
const ANCHOR_MAX_AGE: Duration = Duration::from_millis(2500);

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
    use std::time::Instant;
    use windows_sys::Win32::{
        Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::*,
            HiDpi::SystemParametersInfoForDpi,
            Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent},
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::*,
        },
    };
    use windows_sys::core::w;

    const CLASS: windows_sys::core::PCWSTR = w!("KaijuBatteryTaskbarWidget");
    const BUTTON_ID: usize = 1;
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
                self.status = strip_status(0, 0);
            }
            self.state.caption();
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
        }

        pub fn refresh_theme(&self) {
            unsafe {
                InvalidateRect(self.state.button.get(), null(), 0);
            }
        }
        pub fn availability(&self) -> &str {
            &self.status
        }

        fn withdraw(&mut self) {
            self.placed = None;
            if unsafe { IsWindowVisible(self.hwnd) } != 0 {
                unsafe {
                    ShowWindow(self.hwnd, SW_HIDE);
                }
            }
        }

        pub fn hide(&mut self) {
            self.enabled = false;
            self.epoch = self.epoch.wrapping_add(1);
            self.observation = None;
            self.withdraw();
            self.status = "Taskbar battery widget off.".into();
        }

        pub fn taskbar_created(&mut self) {
            self.epoch = self.epoch.wrapping_add(1);
            self.observation = None;
            self.withdraw();
            self.status = "Waiting for a safe taskbar slot.".into();
        }

        // Call only from UI timer/notifications. No UIA or driver call here.
        // A stale observation is hidden and a failed probe is never replaced
        // by guessed screen-edge geometry. No repeated SetWindowPos if stable.
        pub fn refresh_anchor(&mut self, enabled: bool) {
            if !enabled {
                if self.enabled {
                    self.hide();
                }
                return;
            }
            if !self.enabled {
                self.enabled = true;
                self.epoch = self.epoch.wrapping_add(1);
                self.status = "Waiting for a safe taskbar slot.".into();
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
                self.withdraw();
                self.status = strip_status(0, 0);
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
                        self.observation = Some((anchor, layout, observation.at));
                        self.status = strip_status(layout.visible, count);
                    }
                    Err(failure) => {
                        self.observation = None;
                        self.status = failure.to_string();
                    }
                }
            }
            let valid = self.observation.as_ref().filter(|(a, _, at)| {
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
                            InvalidateRect(self.state.button.get(), null(), 0);
                        } else {
                            self.withdraw();
                            self.status = "Taskbar battery could not be placed.".into();
                        }
                    }
                }
            } else {
                if self.observation.is_some() {
                    self.observation = None;
                    self.status = "Waiting for a fresh safe taskbar slot.".into();
                }
                self.withdraw();
            }
            if !self.inflight {
                let options = strip_options(count, self.state.text_scale.get());
                if let Some(probe) = &self.probe {
                    self.inflight = probe
                        .tx
                        .try_send(Request {
                            epoch: self.epoch,
                            options,
                        })
                        .is_ok();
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
            self.probe.take();
            unsafe {
                if IsWindow(self.hwnd) != 0 {
                    DestroyWindow(self.hwnd);
                }
            }
        }
    }

    fn px(dip: i32, dpi: u32) -> i32 {
        ((i64::from(dip) * i64::from(dpi.max(96)) + 48) / 96) as i32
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
            let glyph_x = left + p(dt::RELATED);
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
            let icon_w = p(dt::SECTION_GAP);
            let icon_h = p(dt::ROW_GAP);
            let battery_left = glyph_x + p(dt::PANEL_INSET + dt::MICRO);
            let top = card.top + (card.bottom - card.top - icon_h) / 2;
            let battery = RECT {
                left: battery_left,
                top,
                right: battery_left + icon_w,
                bottom: top + icon_h,
            };
            rounded(dc, battery, p(dt::MICRO), surface, palette.text, stroke);
            fill(
                dc,
                RECT {
                    left: battery.right,
                    top: top + p(dt::MICRO),
                    right: battery.right + p(dt::FOCUS_BORDER),
                    bottom: battery.bottom - p(dt::MICRO),
                },
                palette.text,
            );
            if let Some(n) = percent {
                let inset = stroke * 2;
                let w = ((icon_w - 2 * inset).max(0) * i32::from(n)) / 100;
                if w > 0 {
                    let meter = if n <= 20 {
                        palette.danger
                    } else {
                        palette.accent_text
                    };
                    fill(
                        dc,
                        RECT {
                            left: battery_left + inset,
                            top: top + inset,
                            right: battery_left + inset + w,
                            bottom: top + icon_h - inset,
                        },
                        meter,
                    );
                }
            } else {
                line(
                    dc,
                    battery_left + p(dt::MICRO),
                    battery.bottom - stroke * 2,
                    battery.right - p(dt::MICRO),
                    top + stroke * 2,
                    palette.text,
                    stroke,
                );
            }
            text(
                dc,
                RECT {
                    left: battery.right + p(dt::RELATED),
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
                            - px(dt::RELATED, dpi)
                            - px(dt::PANEL_INSET + dt::MICRO, dpi)
                            - px(dt::SECTION_GAP, dpi)
                            - px(dt::RELATED, dpi)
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
    fn taskbar_widget_remains_on_shared_grid_at_text_scale() {
        assert_eq!(
            (
                strip_options(1, 100)[0].width,
                strip_options(1, 100)[0].height
            ),
            (124, 32)
        );
        for scale in [100, 125, 150, 175, 200, 225] {
            let layout = strip_options(1, scale)[0];
            let (w, h) = (layout.width, layout.height);
            assert!(w >= WIDTH_DIP && h >= HEIGHT_DIP && w % dt::UNIT == 0 && h % dt::UNIT == 0);
        }
        let layout = strip_options(1, 225)[0];
        assert_eq!((layout.width, layout.height), (280, 72));
    }
}
