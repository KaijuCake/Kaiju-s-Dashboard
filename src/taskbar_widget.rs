//! A separately owned native non-activating widget, never a shell child.
//! Placement is a fresh verified observation from taskbar_anchor; do not
//! manufacture a taskbar slot or move/reparent any shell HWND.
use crate::design_tokens as dt;
use std::time::Duration;

pub const WIDTH_DIP: i32 = 22 * dt::UNIT;
pub const HEIGHT_DIP: i32 = 8 * dt::UNIT;
const READING_MAX_AGE: Duration = Duration::from_secs(180);
const ANCHOR_MAX_AGE: Duration = Duration::from_millis(2500);

fn desired_size(text_scale: u32) -> (i32, i32) {
    let scale = i32::try_from(text_scale.clamp(100, 225)).unwrap();
    let scale_up = |dip| ((dip * scale + 100 * dt::UNIT - 1) / (100 * dt::UNIT)) * dt::UNIT;
    (scale_up(WIDTH_DIP), scale_up(HEIGHT_DIP))
}
fn current_percent(p: Option<u8>, age: Option<Duration>) -> Option<u8> {
    p.filter(|n| *n <= 100 && age.is_some_and(|age| age < READING_MAX_AGE))
}
fn observation_is_fresh(epoch: u64, current: u64, age: Duration) -> bool {
    epoch == current && age < ANCHOR_MAX_AGE
}
fn exact_label(p: Option<u8>) -> String {
    p.filter(|n| *n <= 100)
        .map_or_else(|| "?".into(), |n| format!("{n}%"))
}

#[cfg(windows)]
mod native {
    use super::*;
    use crate::display_map::{fill, rounded, text};
    use crate::peripherals::PeripheralSnapshot;
    use crate::taskbar_anchor::{self, Anchor, AnchorFailure};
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
        percent: Option<u8>,
        scanned: Option<Instant>,
        summary: String,
    }
    impl Default for Reading {
        fn default() -> Self {
            Self {
                percent: None,
                scanned: None,
                summary: "Peripheral batteries not checked".into(),
            }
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
            let wide: Vec<u16> = format!("Open Devices: {}", self.reading.borrow().summary)
                .encode_utf16()
                .filter(|c| *c != 0)
                .chain([0])
                .collect();
            unsafe {
                SetWindowTextW(self.button.get(), wide.as_ptr());
                InvalidateRect(self.button.get(), null(), 0);
            }
        }
        fn percent(&self) -> Option<u8> {
            let reading = self.reading.borrow();
            current_percent(reading.percent, reading.scanned.map(|t| t.elapsed()))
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

    #[derive(Clone, Copy)]
    struct Request {
        epoch: u64,
        width: i32,
        height: i32,
    }
    struct Observation {
        epoch: u64,
        at: Instant,
        anchor: Result<Anchor, AnchorFailure>,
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
                    let anchor = taskbar_anchor::find_anchor(r.width, r.height);
                    if observed
                        .send(Observation {
                            epoch: r.epoch,
                            at: Instant::now(),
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
        observation: Option<(Anchor, Instant)>,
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

        pub fn update(&mut self, snapshot: &PeripheralSnapshot) {
            self.state.reading.replace(Reading {
                percent: snapshot.lowest_connected().and_then(|d| d.battery),
                scanned: Some(Instant::now()),
                summary: snapshot.summary(),
            });
            self.state.caption();
        }

        pub fn invalidate_reading(&mut self) {
            self.state.reading.replace(Reading {
                summary: "Peripheral batteries: refresh needed".into(),
                ..Reading::default()
            });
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
            if self.state.reading.borrow().percent.is_some() && self.state.percent().is_none() {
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
                    Ok(anchor) => {
                        self.observation = Some((anchor, observation.at));
                        self.status = "Taskbar battery visible.".into();
                    }
                    Err(failure) => {
                        self.observation = None;
                        self.status = failure.to_string();
                    }
                }
            }
            let valid = self.observation.as_ref().filter(|(a, at)| {
                at.elapsed() < ANCHOR_MAX_AGE && taskbar_anchor::anchor_still_safe(*a)
            });
            let place = valid.map(|(a, _)| {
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
                let changed = self.placed != Some(place);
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
                let (width, height) = desired_size(self.state.text_scale.get());
                if let Some(probe) = &self.probe {
                    self.inflight = probe
                        .tx
                        .try_send(Request {
                            epoch: self.epoch,
                            width,
                            height,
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
            let mut widget = Self::new(owner, open_message)?;
            widget.state.dpi.set(dpi.max(96));
            widget.state.text_scale.set(100);
            widget.state.font();
            widget.update(snapshot);
            let w = px(WIDTH_DIP, widget.state.dpi.get());
            let h = px(HEIGHT_DIP, widget.state.dpi.get());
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
        let percent = state.percent();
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
        // Battery outline and terminal are optical glyph geometry, not a
        // secondary spacing grid. Exact value remains visible alongside.
        let icon_w = p(dt::SECTION_GAP);
        let icon_h = p(dt::ROW_GAP);
        let left = card.left + p(dt::RELATED);
        let top = card.top + (card.bottom - card.top - icon_h) / 2;
        let battery = RECT {
            left,
            top,
            right: left + icon_w,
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
            let width = ((icon_w - 2 * inset).max(0) * i32::from(n)) / 100;
            if width > 0 {
                let meter = if n <= 20 {
                    palette.danger
                } else {
                    palette.accent_text
                };
                fill(
                    dc,
                    RECT {
                        left: left + inset,
                        top: top + inset,
                        right: left + inset + width,
                        bottom: top + icon_h - inset,
                    },
                    meter,
                );
            }
        } else {
            // A diagonal slash marks unavailable; question mark carries full
            // text meaning even without recognizing the battery pictogram.
            let pen = unsafe { CreatePen(PS_SOLID, stroke, palette.text) };
            if !pen.is_null() {
                unsafe {
                    let old = SelectObject(dc, pen);
                    MoveToEx(
                        dc,
                        left + p(dt::MICRO),
                        battery.bottom - stroke * 2,
                        null_mut(),
                    );
                    LineTo(dc, battery.right - p(dt::MICRO), top + stroke * 2);
                    SelectObject(dc, old);
                    DeleteObject(pen);
                }
            }
        }
        unsafe {
            if !state.font.get().is_null() {
                SelectObject(dc, state.font.get());
            }
        }
        text(
            dc,
            RECT {
                left: battery.right + p(dt::RELATED),
                right: card.right - p(dt::MICRO),
                top: card.top,
                bottom: card.bottom,
            },
            &exact_label(percent),
            palette.text,
            DT_SINGLELINE | DT_VCENTER | DT_CENTER | DT_NOPREFIX,
        );
        unsafe {
            RestoreDC(dc, saved);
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
        assert_eq!(exact_label(Some(0)), "0%");
        assert_eq!(exact_label(Some(100)), "100%");
        assert_eq!(exact_label(None), "?");
        assert_eq!(exact_label(Some(255)), "?");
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
    fn taskbar_widget_remains_on_shared_grid_at_text_scale() {
        assert_eq!(desired_size(100), (88, 32));
        for scale in [100, 125, 150, 175, 200, 225] {
            let (w, h) = desired_size(scale);
            assert!(w >= WIDTH_DIP && h >= HEIGHT_DIP && w % dt::UNIT == 0 && h % dt::UNIT == 0);
        }
        assert_eq!(desired_size(225), (200, 72));
    }
}
