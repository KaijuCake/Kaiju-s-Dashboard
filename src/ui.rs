use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::{null, null_mut};
use std::time::Instant;

use windows::Win32::Foundation::HWND as AccessibleHwnd;
use windows::Win32::System::Com::CoCreateInstance;
use windows::Win32::UI::Accessibility::{CLSID_AccPropServices, IAccPropServices, PROPID_ACC_NAME};
use windows::core::PCWSTR as AccessibleText;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::SystemServices::{SS_LEFT, SS_NOPREFIX, SS_RIGHT};
use windows_sys::Win32::UI::Accessibility::NotifyWinEvent;
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::HiDpi::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetFocus, IsWindowEnabled, SetFocus, VK_ESCAPE,
};
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::core::{PCWSTR, w};

use crate::display_map::{
    ACCENT, BACKGROUND, BORDER, CARD, DisplayMap, MAP_CHANGED, MUTED, TEXT, fill, rgb, rounded,
    text,
};
use crate::icon::AppIcon;
use crate::model::{Command, Event, Monitor, Setting};
use crate::worker::Worker;

const TITLE: PCWSTR = w!("Kaiju's Dashboard");
pub const WINDOW_CLASS: PCWSTR = w!("KaijusDashboardWindow");
pub const SHOW_DASHBOARD: u32 = WM_APP + 3;
const VIEW_CLASS: PCWSTR = w!("KaijusDashboardView");
const TRAY_CALLBACK: u32 = WM_APP + 1;
const WORKER_READY: u32 = WM_APP + 2;
const REVEAL_FOCUS: u32 = WM_APP + 4;
const DISPLAY_REFRESH_TIMER: usize = 1;
const PREVIEW_TIMER: usize = 2;
const WINDOW_STYLE: u32 = WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN;
const WINDOW_EX_STYLE: u32 = WS_EX_APPWINDOW | WS_EX_CONTROLPARENT;
const REFRESH: u16 = 100;
const FIRST: u16 = 101;
const SECOND: u16 = 102;
const SWAP: u16 = 103;
const SETTINGS: u16 = 104;
const KEEP: u16 = 105;
const REVERT: u16 = 106;
const PREVIEW: u16 = 107;
const RESET_MAP: u16 = 108;
const TRAY_OPEN: i32 = 1;
const TRAY_QUIT: i32 = 2;
// The Windows bindings omit the trackbar's first message from commctrl.h.
const TBM_GETPOS: u32 = WM_USER;

struct LiveCom(bool);

impl Drop for LiveCom {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

struct Slider {
    setting: Setting,
    label: HWND,
    track: HWND,
    value: HWND,
    confirmed: u8,
    pending: Option<u8>,
}

impl Slider {
    fn show_value(&self, percent: u8) {
        set_text(self.value, &format!("{percent}%"));
    }
}

struct MonitorCard {
    monitor: Monitor,
    frame: HWND,
    details: Option<HWND>,
    sliders: Vec<Slider>,
}

impl MonitorCard {
    fn settings_top(&self) -> i32 {
        if self.details.is_some() { 44 } else { 24 }
    }

    fn height(&self) -> i32 {
        if self.sliders.is_empty() {
            60
        } else {
            self.settings_top() + 2 + self.sliders.len() as i32 * 32
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LayoutState {
    Idle,
    Applying,
    Previewing,
    Finishing,
}

struct Dashboard {
    hwnd: HWND,
    view: HWND,
    title: HWND,
    subtitle: HWND,
    refresh: HWND,
    status: HWND,
    empty: HWND,
    section: HWND,
    arrangement: HWND,
    map: DisplayMap,
    map_hint: HWND,
    preview: HWND,
    reset_map: HWND,
    map_hint_text: String,
    map_fresh: bool,
    map_error: Option<String>,
    preview_started: Option<Instant>,
    first: HWND,
    second: HWND,
    swap: HWND,
    settings: HWND,
    keep: HWND,
    revert: HWND,
    worker: Worker,
    accessible: Option<IAccPropServices>,
    cards: Vec<MonitorCard>,
    dpi: u32,
    scroll: i32,
    wheel_delta: i32,
    font: HFONT,
    heading_font: HFONT,
    status_visible: bool,
    status_message: String,
    refreshing: bool,
    display_dirty: bool,
    initial_resize: bool,
    layout_state: LayoutState,
    taskbar_created: u32,
    tray_ready: bool,
    tray_v4: bool,
}

pub fn run() -> Result<(), String> {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _com = LiveCom(CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) >= 0);
        let accessible = CoCreateInstance(
            &CLSID_AccPropServices,
            None,
            windows::Win32::System::Com::CLSCTX_INPROC_SERVER,
        )
        .ok();
        let common_controls = INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_BAR_CLASSES | ICC_STANDARD_CLASSES,
        };
        if InitCommonControlsEx(&common_controls) == 0 {
            return Err("Could not initialize Windows controls.".into());
        }

        let instance = GetModuleHandleW(null());
        // Give Windows a stable taskbar identity even for a portable executable.
        let _ = SetCurrentProcessExplicitAppUserModelID(w!("KaijuCake.KaijusDashboard"));
        let large_icon = AppIcon::new(instance, false);
        let small_icon = AppIcon::new(instance, true);
        if !DisplayMap::register() {
            return Err(last_error("Could not register the display map"));
        }
        let classes: [(PCWSTR, WNDPROC); 2] = [
            (WINDOW_CLASS, Some(window_proc)),
            (VIEW_CLASS, Some(view_proc)),
        ];
        for (name, procedure) in classes {
            let class = WNDCLASSW {
                lpfnWndProc: procedure,
                hInstance: instance,
                hIcon: large_icon.handle(),
                hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                hbrBackground: CreateSolidBrush(if name == WINDOW_CLASS {
                    BACKGROUND
                } else {
                    CARD
                }),
                lpszClassName: name,
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 {
                return Err(last_error("Could not register the dashboard window"));
            }
        }

        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE,
            WINDOW_CLASS,
            TITLE,
            WINDOW_STYLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            720,
            800,
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        if hwnd.is_null() {
            return Err(last_error("Could not open the dashboard window"));
        }
        SendMessageW(
            hwnd,
            WM_SETICON,
            ICON_BIG as usize,
            large_icon.handle() as isize,
        );
        SendMessageW(
            hwnd,
            WM_SETICON,
            ICON_SMALL as usize,
            small_icon.handle() as isize,
        );
        let dark = 1i32;
        // Optional on early Windows 10 releases; the native frame remains functional.
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            (&dark as *const i32).cast(),
            size_of::<i32>() as u32,
        );
        let state = match Dashboard::new(hwnd, accessible) {
            Ok(state) => RefCell::new(state),
            Err(error) => {
                DestroyWindow(hwnd);
                return Err(error);
            }
        };
        SetWindowLongPtrW(
            hwnd,
            GWLP_USERDATA,
            (&state as *const RefCell<Dashboard>) as isize,
        );
        {
            let mut dashboard = state.borrow_mut();
            dashboard.add_tray_icon();
            if !dashboard.tray_ready {
                drop(dashboard);
                DestroyWindow(hwnd);
                return Err("Could not create the notification-area icon.".into());
            }
            dashboard.resize_initial(true);
            dashboard.refresh_devices();
            dashboard.show();
        }

        let mut message = MSG::default();
        loop {
            let received = GetMessageW(&mut message, null_mut(), 0, 0);
            if received == 0 {
                break;
            }
            if received < 0 {
                DestroyWindow(hwnd);
                return Err(last_error("Could not read dashboard messages"));
            }
            if IsDialogMessageW(hwnd, &message) == 0 {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        Ok(())
    }
}

impl Dashboard {
    fn new(hwnd: HWND, accessible: Option<IAccPropServices>) -> Result<Self, String> {
        let title = label(hwnd, "KAIJU  /  DASHBOARD");
        let subtitle = label(hwnd, "YOUR DISPLAY CONTROL DECK");
        let refresh = button(hwnd, "&Refresh", REFRESH);
        let status = label(hwnd, "");
        let view = child(
            hwnd,
            VIEW_CLASS,
            "",
            WS_CLIPCHILDREN | WS_VSCROLL,
            WS_EX_CONTROLPARENT,
            0,
        );
        let arrangement = group(view, "01  /  Display map");
        let map = DisplayMap::create(view);
        let map_hint = label(view, "");
        let preview = button(view, "&Preview layout", PREVIEW);
        let reset_map = button(view, "Rese&t", RESET_MAP);
        let first = combo(view, FIRST);
        let second = combo(view, SECOND);
        let swap = button(view, "&Swap", SWAP);
        let settings = button(view, "Display sett&ings", SETTINGS);
        let keep = button(view, "&Keep", KEEP);
        let revert = button(view, "Re&vert", REVERT);
        let section = label(view, "02  /  Monitor controls");
        let empty = label(view, "");
        if [
            view,
            title,
            subtitle,
            refresh,
            status,
            empty,
            section,
            arrangement,
            map.hwnd,
            map_hint,
            preview,
            reset_map,
            first,
            second,
            swap,
            settings,
            keep,
            revert,
        ]
        .iter()
        .any(|handle| handle.is_null())
        {
            return Err(last_error("Could not create dashboard controls"));
        }

        // Decorative frames must sit below their sibling interactive controls.
        unsafe {
            SetWindowPos(
                arrangement,
                HWND_BOTTOM,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
        let target = hwnd as usize;
        let worker = Worker::new(move || unsafe {
            PostMessageW(target as HWND, WORKER_READY, 0, 0);
        });
        let mut dashboard = Self {
            hwnd,
            view,
            title,
            subtitle,
            refresh,
            status,
            empty,
            section,
            arrangement,
            map,
            map_hint,
            preview,
            reset_map,
            map_hint_text: String::new(),
            map_fresh: false,
            map_error: None,
            preview_started: None,
            first,
            second,
            swap,
            settings,
            keep,
            revert,
            worker,
            accessible,
            cards: Vec::new(),
            dpi: unsafe { GetDpiForWindow(hwnd) }.max(96),
            scroll: 0,
            wheel_delta: 0,
            font: null_mut(),
            heading_font: null_mut(),
            status_visible: false,
            status_message: String::new(),
            refreshing: false,
            display_dirty: false,
            initial_resize: true,
            layout_state: LayoutState::Idle,
            taskbar_created: unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) },
            tray_ready: false,
            tray_v4: false,
        };
        dashboard.annotate(dashboard.map.hwnd, "Display arrangement map. Space selects the next display. Arrow keys move the selected display. Preview layout applies staged changes temporarily.");
        dashboard.annotate(first, "First display");
        dashboard.annotate(second, "Second display");
        unsafe {
            SetWindowSubclass(dashboard.map.hwnd, Some(focus_subclass), 1, hwnd as usize);
        }
        dashboard.update_fonts();
        dashboard.update_arrangement();
        Ok(dashboard)
    }

    fn px(&self, value: i32) -> i32 {
        (value * self.dpi as i32 + 48) / 96
    }

    fn annotate(&self, handle: HWND, name: &str) {
        if let Some(access) = &self.accessible {
            let text = wide(name);
            unsafe {
                let _ = access.SetHwndPropStr(
                    AccessibleHwnd(handle),
                    OBJID_CLIENT as u32,
                    CHILDID_SELF,
                    PROPID_ACC_NAME,
                    AccessibleText(text.as_ptr()),
                );
            }
        }
    }

    fn clear_annotation(&self, handle: HWND) {
        if let Some(access) = &self.accessible {
            unsafe {
                let _ = access.ClearHwndProps(
                    AccessibleHwnd(handle),
                    OBJID_CLIENT as u32,
                    CHILDID_SELF,
                    &[PROPID_ACC_NAME],
                );
            }
        }
    }

    fn update_fonts(&mut self) {
        unsafe {
            let mut metrics = NONCLIENTMETRICSW {
                cbSize: size_of::<NONCLIENTMETRICSW>() as u32,
                ..Default::default()
            };
            if SystemParametersInfoForDpi(
                SPI_GETNONCLIENTMETRICS,
                metrics.cbSize,
                (&mut metrics as *mut NONCLIENTMETRICSW).cast(),
                0,
                self.dpi,
            ) == 0
            {
                return;
            }
            let font = CreateFontIndirectW(&metrics.lfMessageFont);
            metrics.lfMessageFont.lfHeight = metrics.lfMessageFont.lfHeight * 4 / 3;
            metrics.lfMessageFont.lfWeight = FW_SEMIBOLD as i32;
            let heading_font = CreateFontIndirectW(&metrics.lfMessageFont);
            SendMessageW(self.title, WM_SETFONT, heading_font as usize, 1);
            self.map.set_font(font);
            for handle in [
                self.subtitle,
                self.section,
                self.map_hint,
                self.preview,
                self.reset_map,
                self.refresh,
                self.status,
                self.empty,
                self.arrangement,
                self.first,
                self.second,
                self.swap,
                self.settings,
                self.keep,
                self.revert,
            ] {
                SendMessageW(handle, WM_SETFONT, font as usize, 1);
            }
            for card in &self.cards {
                SendMessageW(card.frame, WM_SETFONT, font as usize, 1);
                if let Some(details) = card.details {
                    SendMessageW(details, WM_SETFONT, font as usize, 1);
                }
                for slider in &card.sliders {
                    SendMessageW(slider.label, WM_SETFONT, font as usize, 1);
                    SendMessageW(slider.value, WM_SETFONT, font as usize, 1);
                }
            }
            DeleteObject(self.font);
            DeleteObject(self.heading_font);
            self.font = font;
            self.heading_font = heading_font;
        }
    }

    fn tray_data(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: 1,
            ..Default::default()
        }
    }

    fn add_tray_icon(&mut self) {
        let mut data = self.tray_data();
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        data.uCallbackMessage = TRAY_CALLBACK;
        data.hIcon = unsafe {
            let small = SendMessageW(self.hwnd, WM_GETICON, ICON_SMALL as usize, 0) as HICON;
            if small.is_null() {
                GetClassLongPtrW(self.hwnd, GCLP_HICON) as HICON
            } else {
                small
            }
        };
        let tip = wide("Kaiju's Dashboard");
        data.szTip[..tip.len()].copy_from_slice(&tip);
        self.tray_ready = unsafe { Shell_NotifyIconW(NIM_ADD, &data) != 0 };
        data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        self.tray_v4 = self.tray_ready && unsafe { Shell_NotifyIconW(NIM_SETVERSION, &data) != 0 };
    }

    fn tray_event(&mut self, wparam: WPARAM, lparam: LPARAM) -> Option<POINT> {
        let event = if self.tray_v4 {
            lparam as u32 & 0xffff
        } else {
            lparam as u32
        };
        if event == NIN_SELECT
            || event == (NIN_SELECT | NINF_KEY)
            || (!self.tray_v4 && event == WM_LBUTTONUP)
        {
            self.show();
        } else if event == WM_CONTEXTMENU || (!self.tray_v4 && event == WM_RBUTTONUP) {
            let mut point = POINT {
                x: wparam as i16 as i32,
                y: (wparam >> 16) as i16 as i32,
            };
            if !self.tray_v4 || (point.x == -1 && point.y == -1) {
                unsafe { GetCursorPos(&mut point) };
            }
            return Some(point);
        }
        None
    }

    fn show(&mut self) {
        unsafe {
            ShowWindow(
                self.hwnd,
                if IsIconic(self.hwnd) != 0 {
                    SW_RESTORE
                } else {
                    SW_SHOW
                },
            );
            SetForegroundWindow(self.hwnd);
            let focused = GetFocus();
            if focused.is_null() || focused == self.hwnd {
                SetFocus(self.refresh);
            }
        }
        self.schedule_display_refresh();
    }

    fn set_status(&mut self, text: &str) {
        if self.status_message == text {
            return;
        }
        self.status_message.clear();
        self.status_message.push_str(text);
        set_text(self.status, text);
        let visible = !text.is_empty();
        if self.status_visible != visible {
            self.status_visible = visible;
            self.reflow();
        }
        if visible {
            unsafe {
                NotifyWinEvent(
                    EVENT_OBJECT_NAMECHANGE,
                    self.status,
                    OBJID_CLIENT,
                    CHILDID_SELF as i32,
                )
            };
        }
    }

    fn refresh_devices(&mut self) {
        if self.refreshing || self.layout_state != LayoutState::Idle {
            return;
        }
        self.refreshing = true;
        self.map_fresh = false;
        self.map_error = None;
        self.display_dirty = false;
        unsafe { KillTimer(self.hwnd, DISPLAY_REFRESH_TIMER) };
        if self.cards.is_empty() {
            set_text(self.empty, "Finding displays…");
        }
        self.update_arrangement();
        self.set_status("Refreshing…");
        self.worker.submit(Command::Refresh);
    }

    fn schedule_display_refresh(&self) {
        if self.display_dirty && !self.refreshing && self.layout_state == LayoutState::Idle {
            unsafe {
                if IsWindowVisible(self.hwnd) != 0 {
                    SetTimer(self.hwnd, DISPLAY_REFRESH_TIMER, 450, None);
                }
            }
        }
    }

    fn update_monitors(&mut self, monitors: Vec<Monitor>) {
        set_text(
            self.subtitle,
            &format!("{} CONNECTED  ·  YOUR DISPLAY CONTROL DECK", monitors.len()),
        );
        self.map.set_names(
            monitors
                .iter()
                .map(|m| (m.device_name.clone(), m.name.clone()))
                .collect(),
        );
        // Stable device lists reuse HWNDs and focus, avoiding a full control
        // rebuild on every poll. Pending user writes retain their optimistic value.
        let same_controls = self.cards.len() == monitors.len()
            && self.cards.iter().zip(&monitors).all(|(card, monitor)| {
                let previous = &card.monitor;
                previous.id == monitor.id
                    && previous.device_name == monitor.device_name
                    && previous.name == monitor.name
                    && previous.connection == monitor.connection
                    && previous.primary == monitor.primary
                    && previous.brightness.is_some() == monitor.brightness.is_some()
                    && previous.volume.is_some() == monitor.volume.is_some()
                    && previous.contrast.is_some() == monitor.contrast.is_some()
            });
        if same_controls && !self.cards.is_empty() {
            for (card, monitor) in self.cards.iter_mut().zip(monitors) {
                for slider in &mut card.sliders {
                    let value = match slider.setting {
                        Setting::Brightness => monitor.brightness,
                        Setting::Volume => monitor.volume,
                        Setting::Contrast => monitor.contrast,
                    };
                    if let Some(value) = value {
                        slider.confirmed = value;
                        if slider.pending.is_none() {
                            let current =
                                unsafe { SendMessageW(slider.track, TBM_GETPOS, 0, 0) } as u8;
                            if current != value {
                                unsafe {
                                    SendMessageW(slider.track, TBM_SETPOS, 1, value as isize);
                                }
                                slider.show_value(value);
                            }
                        }
                    }
                }
                card.monitor = monitor;
            }
            self.refreshing = false;
            self.update_arrangement();
            if self.layout_state == LayoutState::Idle {
                self.set_status("");
            }
            self.schedule_display_refresh();
            return;
        }
        let selected = self
            .selected_displays()
            .map(|(first, second)| (first.to_owned(), second.to_owned()));
        let focus = unsafe { GetFocus() };
        let focused_slider = self.cards.iter().find_map(|card| {
            card.sliders
                .iter()
                .find(|slider| slider.track == focus)
                .map(|slider| (card.monitor.id.clone(), slider.setting))
        });
        let old_cards = std::mem::take(&mut self.cards);
        for card in old_cards {
            unsafe {
                DestroyWindow(card.frame);
                if let Some(details) = card.details {
                    DestroyWindow(details);
                }
                for slider in card.sliders {
                    self.clear_annotation(slider.track);
                    DestroyWindow(slider.label);
                    DestroyWindow(slider.track);
                    DestroyWindow(slider.value);
                }
            }
        }

        unsafe {
            SendMessageW(self.first, CB_RESETCONTENT, 0, 0);
            SendMessageW(self.second, CB_RESETCONTENT, 0, 0);
        }
        let names: Vec<_> = monitors
            .iter()
            .map(|monitor| {
                if monitors
                    .iter()
                    .filter(|other| other.name == monitor.name)
                    .count()
                    > 1
                {
                    format!(
                        "{} · {}",
                        monitor.name,
                        monitor.device_name.trim_start_matches(r"\\.\")
                    )
                } else {
                    monitor.name.clone()
                }
            })
            .collect();
        let mut refocus = null_mut();
        let mut after = self.empty;
        for (monitor, name) in monitors.into_iter().zip(names) {
            let title = wide(&name);
            unsafe {
                SendMessageW(self.first, CB_ADDSTRING, 0, title.as_ptr() as isize);
                SendMessageW(self.second, CB_ADDSTRING, 0, title.as_ptr() as isize);
            }
            let frame = group(self.view, &name);
            let mut descriptions = Vec::new();
            let built_in_title =
                monitor.connection == "Built-in" && monitor.name == "Built-in display";
            if !monitor.connection.is_empty() && !built_in_title {
                descriptions.push(monitor.connection.as_str());
            }
            if monitor.primary {
                descriptions.push("Primary");
            }
            let supported = [
                (Setting::Brightness, monitor.brightness),
                (Setting::Volume, monitor.volume),
                (Setting::Contrast, monitor.contrast),
            ];
            if supported.iter().all(|(_, value)| value.is_none()) {
                descriptions.push("No controls available");
            }
            let details =
                (!descriptions.is_empty()).then(|| label(self.view, &descriptions.join(" · ")));
            unsafe {
                // A decorative frame is behind controls, not part of tab order.
                SendMessageW(frame, WM_SETFONT, self.font as usize, 1);
                // Rebuilt monitor controls follow the permanent display map in tab order.
                if let Some(handle) = details {
                    SendMessageW(handle, WM_SETFONT, self.font as usize, 1);
                    SetWindowPos(
                        handle,
                        after,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                    after = handle;
                }
            }
            let mut sliders = Vec::new();
            for (setting, percent) in supported {
                let Some(percent) = percent else { continue };
                let label = label(self.view, &setting.to_string());
                let track = child(
                    self.view,
                    TRACKBAR_CLASSW,
                    "",
                    WS_TABSTOP | TBS_NOTICKS,
                    0,
                    0,
                );
                let value = child(self.view, w!("STATIC"), "", SS_RIGHT, 0, 0);
                let slider = Slider {
                    setting,
                    label,
                    track,
                    value,
                    confirmed: percent,
                    pending: None,
                };
                unsafe {
                    SendMessageW(label, WM_SETFONT, self.font as usize, 1);
                    SendMessageW(value, WM_SETFONT, self.font as usize, 1);
                    SendMessageW(track, TBM_SETRANGEMAX, 0, 100);
                    SendMessageW(track, TBM_SETPAGESIZE, 0, 10);
                    SendMessageW(track, TBM_SETPOS, 1, percent as isize);
                    for handle in [label, track, value] {
                        SetWindowPos(
                            handle,
                            after,
                            0,
                            0,
                            0,
                            0,
                            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                        );
                        after = handle;
                    }
                }
                self.annotate(track, &format!("{setting}, {name}"));
                if focused_slider
                    .as_ref()
                    .is_some_and(|(id, remembered)| id == &monitor.id && *remembered == setting)
                {
                    refocus = track;
                }
                slider.show_value(percent);
                sliders.push(slider);
            }
            self.cards.push(MonitorCard {
                monitor,
                frame,
                details,
                sliders,
            });
        }
        unsafe {
            for card in &self.cards {
                SetWindowPos(
                    card.frame,
                    HWND_BOTTOM,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
            SetWindowPos(
                self.arrangement,
                HWND_BOTTOM,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
        if self.cards.len() >= 2 {
            let first = selected
                .as_ref()
                .and_then(|(name, _)| {
                    self.cards
                        .iter()
                        .position(|card| card.monitor.device_name == *name)
                })
                .unwrap_or(0);
            let second = selected
                .as_ref()
                .and_then(|(_, name)| {
                    self.cards
                        .iter()
                        .position(|card| card.monitor.device_name == *name)
                })
                .filter(|second| *second != first)
                .unwrap_or(if first == 0 { 1 } else { 0 });
            unsafe {
                SendMessageW(self.first, CB_SETCURSEL, first, 0);
                SendMessageW(self.second, CB_SETCURSEL, second, 0);
            }
        }
        set_text(self.empty, "No displays detected");
        self.refreshing = false;
        self.update_arrangement();
        if self.layout_state == LayoutState::Idle {
            self.set_status("");
        }
        self.schedule_display_refresh();
        if self.initial_resize {
            self.initial_resize = false;
            self.resize_initial(false);
        } else {
            self.reflow();
        }
        if !refocus.is_null() {
            unsafe { SetFocus(refocus) };
            self.reveal_focus(refocus);
        } else if unsafe { GetFocus() } == self.hwnd {
            unsafe { SetFocus(self.refresh) };
        }
    }

    fn update_arrangement(&mut self) {
        let can_swap = self.cards.len() >= 2 && self.map_fresh;
        let idle = self.layout_state == LayoutState::Idle;
        let confirm = matches!(
            self.layout_state,
            LayoutState::Previewing | LayoutState::Finishing
        );
        unsafe {
            EnableWindow(self.refresh, (idle && !self.refreshing) as i32);
            for slider in self.cards.iter().flat_map(|card| &card.sliders) {
                EnableWindow(slider.track, idle as i32);
            }
            for control in [self.first, self.second, self.swap] {
                ShowWindow(
                    control,
                    if self.cards.len() >= 2 {
                        SW_SHOW
                    } else {
                        SW_HIDE
                    },
                );
                EnableWindow(
                    control,
                    (can_swap && idle && !self.refreshing && !self.map.dirty()) as i32,
                );
            }
            EnableWindow(
                self.swap,
                (idle
                    && can_swap
                    && !self.refreshing
                    && !self.map.dirty()
                    && self.selected_displays().is_some()) as i32,
            );
            for control in [self.preview, self.reset_map] {
                ShowWindow(control, if confirm { SW_HIDE } else { SW_SHOW });
            }
            for control in [self.keep, self.revert] {
                ShowWindow(control, if confirm { SW_SHOW } else { SW_HIDE });
                EnableWindow(
                    control,
                    (self.layout_state == LayoutState::Previewing
                        && (control != self.keep || self.map_fresh)) as i32,
                );
            }
        }
        let editable = idle && !self.refreshing && !self.display_dirty && self.map_fresh;
        let reason = if let Some(error) = self.map_error.as_deref() {
            Some(error)
        } else if self.refreshing || self.display_dirty && idle {
            Some("Refreshing the display arrangement…")
        } else if !idle {
            Some("Windows layout preview is in progress.")
        } else {
            None
        };
        self.map.set_editable(editable, reason);
        self.update_map_controls();
    }

    fn update_map_controls(&mut self) {
        let idle = self.layout_state == LayoutState::Idle;
        let dirty = self.map.dirty();
        let preview = self.map.proposal().is_some() && idle;
        unsafe {
            EnableWindow(self.preview, preview as i32);
            EnableWindow(self.reset_map, (dirty && idle && !self.refreshing) as i32);
            EnableWindow(
                self.swap,
                (idle
                    && self.map_fresh
                    && !self.refreshing
                    && !dirty
                    && self.selected_displays().is_some()) as i32,
            );
            for control in [self.first, self.second] {
                EnableWindow(
                    control,
                    (idle && self.map_fresh && !self.refreshing && !dirty && self.cards.len() >= 2)
                        as i32,
                );
            }
        }
        let note = self.map.note();
        if self.map_hint_text != note {
            self.map_hint_text = note;
            set_text(self.map_hint, &self.map_hint_text);
        }
    }

    fn selected_displays(&self) -> Option<(&str, &str)> {
        let first = unsafe { SendMessageW(self.first, CB_GETCURSEL, 0, 0) };
        let second = unsafe { SendMessageW(self.second, CB_GETCURSEL, 0, 0) };
        if first == second {
            return None;
        }
        Some((
            &self.cards.get(first as usize)?.monitor.device_name,
            &self.cards.get(second as usize)?.monitor.device_name,
        ))
    }

    fn slider_changed(&mut self, handle: HWND) {
        if self.layout_state != LayoutState::Idle {
            return;
        }
        for card in &mut self.cards {
            if let Some(slider) = card
                .sliders
                .iter_mut()
                .find(|slider| slider.track == handle)
            {
                let percent = unsafe { SendMessageW(handle, TBM_GETPOS, 0, 0) } as u8;
                if percent != slider.pending.unwrap_or(slider.confirmed) {
                    slider.pending = Some(percent);
                    slider.show_value(percent);
                    self.worker.submit(Command::Set {
                        id: card.monitor.id.clone(),
                        setting: slider.setting,
                        percent,
                    });
                    if !self.refreshing {
                        self.set_status("");
                    }
                }
                return;
            }
        }
    }

    fn process_events(&mut self) {
        while let Some(event) = self.worker.try_recv() {
            match event {
                Event::Monitors(monitors) => self.update_monitors(monitors),
                Event::DisplayMap(result) => {
                    match result {
                        Ok(tiles) => {
                            self.map_fresh = true;
                            self.map_error = None;
                            self.map.set_tiles(tiles);
                        }
                        Err(error) => {
                            // Keep the last useful visual snapshot, but do not allow writes.
                            self.map_fresh = false;
                            self.map_error = Some(error);
                        }
                    }
                    self.update_arrangement();
                }
                Event::SetResult {
                    id,
                    setting,
                    percent,
                    result,
                } => {
                    let Some(slider) = self
                        .cards
                        .iter_mut()
                        .find(|card| card.monitor.id == id)
                        .and_then(|card| {
                            card.sliders
                                .iter_mut()
                                .find(|slider| slider.setting == setting)
                        })
                    else {
                        continue;
                    };
                    if let Ok(actual) = result {
                        slider.confirmed = actual;
                    }
                    if slider.pending == Some(percent) {
                        slider.pending = None;
                        if slider.confirmed != percent || result.is_err() {
                            unsafe {
                                SendMessageW(slider.track, TBM_SETPOS, 1, slider.confirmed as isize)
                            };
                            slider.show_value(slider.confirmed);
                        }
                        if let Err(error) = result
                            && self.layout_state == LayoutState::Idle
                        {
                            self.set_status(&format!("{setting}: {error}"));
                        }
                    }
                }
                Event::LayoutPending => {
                    self.layout_state = LayoutState::Previewing;
                    self.map_fresh = false;
                    self.preview_started = Some(Instant::now());
                    unsafe {
                        SetTimer(self.hwnd, PREVIEW_TIMER, 250, None);
                    }
                    self.update_arrangement();
                    self.set_status("Keep this arrangement? Auto-revert in 15 seconds.");
                    self.reflow();
                    if unsafe { IsWindowVisible(self.hwnd) != 0 && IsIconic(self.hwnd) == 0 } {
                        unsafe { SetFocus(self.revert) };
                        self.reveal_focus(self.revert);
                    } else {
                        self.revert_hidden_preview();
                    }
                }
                Event::LayoutFinished(result) => {
                    let restore_focus =
                        [self.keep, self.revert, self.hwnd].contains(&unsafe { GetFocus() });
                    unsafe {
                        KillTimer(self.hwnd, PREVIEW_TIMER);
                    }
                    self.preview_started = None;
                    self.layout_state = LayoutState::Idle;
                    self.map_fresh = false;
                    self.map.reset();
                    self.update_arrangement();
                    self.set_status(result.as_ref().err().map(String::as_str).unwrap_or(""));
                    self.reflow();
                    if restore_focus {
                        unsafe {
                            SetFocus(self.map.hwnd);
                        }
                    }
                    self.schedule_display_refresh();
                }
                Event::Error(error) => {
                    self.refreshing = false;
                    self.update_arrangement();
                    set_text(self.empty, "No displays detected");
                    if self.layout_state == LayoutState::Idle {
                        self.set_status(&error);
                    }
                    self.schedule_display_refresh();
                }
            }
        }
    }

    fn command(&mut self, wparam: WPARAM) {
        let id = wparam as u16;
        let notification = (wparam >> 16) as u16;
        if [FIRST, SECOND].contains(&id) && notification == CBN_SELCHANGE as u16 {
            self.update_arrangement();
        }
        if notification != BN_CLICKED as u16 {
            return;
        }
        match id {
            REFRESH => self.refresh_devices(),
            RESET_MAP if self.layout_state == LayoutState::Idle => {
                self.map.reset();
                self.update_map_controls();
            }
            PREVIEW
                if self.layout_state == LayoutState::Idle && self.map_fresh && !self.refreshing =>
            {
                let Some((expected, positions)) = self.map.proposal() else {
                    return;
                };
                self.layout_state = LayoutState::Applying;
                self.update_arrangement();
                self.set_status("Applying layout preview…");
                self.worker.submit(Command::Arrange {
                    expected,
                    positions,
                });
            }
            SWAP if self.layout_state == LayoutState::Idle
                && self.map_fresh
                && !self.refreshing
                && !self.map.dirty() =>
            {
                let Some((first, second)) = self.selected_displays() else {
                    return;
                };
                self.worker.submit(Command::Swap {
                    first: first.into(),
                    second: second.into(),
                });
                self.layout_state = LayoutState::Applying;
                self.update_arrangement();
                self.set_status("Swapping displays…");
            }
            KEEP | REVERT
                if self.layout_state == LayoutState::Previewing
                    && (id == REVERT || self.map_fresh) =>
            {
                self.worker.submit(if id == KEEP {
                    Command::KeepLayout
                } else {
                    Command::RevertLayout
                });
                self.layout_state = LayoutState::Finishing;
                self.preview_started = None;
                unsafe {
                    KillTimer(self.hwnd, PREVIEW_TIMER);
                }
                self.update_arrangement();
                self.set_status(if id == KEEP {
                    "Keeping arrangement…"
                } else {
                    "Reverting arrangement…"
                });
            }
            SETTINGS => {
                let launch = unsafe {
                    ShellExecuteW(
                        self.hwnd,
                        w!("open"),
                        w!("ms-settings:display"),
                        null(),
                        null(),
                        SW_SHOWNORMAL,
                    )
                };
                if launch as isize <= 32 {
                    self.set_status("Could not open Windows display settings.");
                }
            }
            _ => (),
        }
    }

    fn revert_hidden_preview(&mut self) {
        if self.layout_state == LayoutState::Previewing {
            self.worker.submit(Command::RevertLayout);
            self.layout_state = LayoutState::Finishing;
            self.preview_started = None;
            unsafe {
                KillTimer(self.hwnd, PREVIEW_TIMER);
            }
            self.update_arrangement();
            self.set_status("Reverting hidden preview…");
        }
    }

    fn update_preview_countdown(&mut self) {
        if self.layout_state == LayoutState::Previewing {
            if let Some(started) = self.preview_started {
                let remaining = 15u64.saturating_sub(started.elapsed().as_secs());
                if self.map_fresh {
                    self.set_status(&format!(
                        "Keep this arrangement? Auto-revert in {remaining} seconds."
                    ));
                } else {
                    self.set_status(&format!(
                        "Layout not yet verified. Auto-revert in {remaining} seconds."
                    ));
                }
            }
        }
    }

    fn cards_height(&self) -> i32 {
        if self.cards.is_empty() {
            44
        } else {
            self.cards.iter().map(|card| card.height() + 12).sum()
        }
    }

    fn arrangement_height(&self) -> i32 {
        if self.cards.len() >= 2 { 358 } else { 318 }
    }

    fn view_height(&self) -> i32 {
        self.px(8 + self.cards_height() + self.arrangement_height() + 46)
    }

    fn resize_initial(&mut self, first: bool) {
        unsafe {
            let monitor = MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTOPRIMARY);
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(monitor, &mut info) == 0 {
                self.reflow();
                return;
            }
            let area = info.rcWork;
            let mut desired = RECT {
                right: self.px(700),
                bottom: (self.px(78) + self.view_height()).clamp(self.px(420), self.px(800)),
                ..Default::default()
            };
            AdjustWindowRectExForDpi(&mut desired, WINDOW_STYLE, 0, WINDOW_EX_STYLE, self.dpi);
            let width = (desired.right - desired.left).min(area.right - area.left);
            let height = (desired.bottom - desired.top).min(area.bottom - area.top);
            let mut current = RECT::default();
            GetWindowRect(self.hwnd, &mut current);
            let x = if first {
                area.right - width - self.px(16)
            } else {
                current.left
            };
            let y = if first {
                area.bottom - height - self.px(16)
            } else {
                current.bottom - height
            };
            SetWindowPos(
                self.hwnd,
                null_mut(),
                x.clamp(area.left, area.right - width),
                y.clamp(area.top, area.bottom - height),
                width,
                height,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        self.reflow();
    }

    fn reflow(&mut self) {
        let mut window = RECT::default();
        unsafe { GetClientRect(self.hwnd, &mut window) };
        let padding = self.px(16);
        let header = self.px(76);
        let footer = if self.status_visible { self.px(48) } else { 0 };
        place(
            self.title,
            padding,
            self.px(13),
            window.right - self.px(150),
            self.px(30),
        );
        place(
            self.subtitle,
            padding,
            self.px(45),
            window.right - self.px(130),
            self.px(22),
        );
        place(
            self.refresh,
            window.right - padding - self.px(102),
            self.px(19),
            self.px(102),
            self.px(34),
        );
        place(
            self.view,
            0,
            header,
            window.right,
            window.bottom - header - footer,
        );
        place(
            self.status,
            padding,
            window.bottom - footer + self.px(8),
            window.right - padding * 2,
            footer.saturating_sub(self.px(10)),
        );
        unsafe {
            ShowWindow(
                self.status,
                if self.status_visible {
                    SW_SHOW
                } else {
                    SW_HIDE
                },
            )
        };
        self.layout_view();
    }

    fn layout_view(&mut self) {
        let mut viewport = RECT::default();
        unsafe { GetClientRect(self.view, &mut viewport) };
        let full_height = self.view_height();
        self.scroll = self.scroll.clamp(0, (full_height - viewport.bottom).max(0));
        let info = SCROLLINFO {
            cbSize: size_of::<SCROLLINFO>() as u32,
            fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
            nMin: 0,
            nMax: full_height - 1,
            nPage: viewport.bottom as u32,
            nPos: self.scroll,
            nTrackPos: 0,
        };
        unsafe {
            SetScrollInfo(self.view, SB_VERT, &info, 1);
            GetClientRect(self.view, &mut viewport);
        }
        let x = self.px(16);
        let width = viewport.right - 2 * x;
        let inside = x + self.px(16);
        let inner_width = width - self.px(32);
        let mut y = self.px(8) - self.scroll;
        place(
            self.arrangement,
            x,
            y,
            width,
            self.px(self.arrangement_height()),
        );
        place(
            self.map.hwnd,
            inside,
            y + self.px(32),
            inner_width,
            self.px(200),
        );
        place(
            self.map_hint,
            inside,
            y + self.px(238),
            inner_width,
            self.px(36),
        );
        let actions = y + self.px(278);
        place(self.preview, inside, actions, self.px(122), self.px(30));
        place(
            self.reset_map,
            inside + self.px(130),
            actions,
            self.px(72),
            self.px(30),
        );
        place(self.keep, inside, actions, self.px(122), self.px(30));
        place(
            self.revert,
            inside + self.px(130),
            actions,
            self.px(88),
            self.px(30),
        );
        place(
            self.settings,
            inside + inner_width - self.px(136),
            actions,
            self.px(136),
            self.px(30),
        );
        if self.cards.len() >= 2 {
            let gap = self.px(8);
            let swap_width = self.px(74);
            let choice_width = (inner_width - swap_width - 2 * gap) / 2;
            let row = y + self.px(318);
            place(self.first, inside, row, choice_width, self.px(188));
            place(
                self.second,
                inside + choice_width + gap,
                row,
                choice_width,
                self.px(188),
            );
            place(
                self.swap,
                inside + inner_width - swap_width,
                row,
                swap_width,
                self.px(28),
            );
        }
        y += self.px(self.arrangement_height() + 12);
        place(self.section, x, y, width, self.px(24));
        y += self.px(26);
        if self.cards.is_empty() {
            place(self.empty, x, y + self.px(8), width, self.px(28));
            unsafe { ShowWindow(self.empty, SW_SHOW) };
        } else {
            unsafe { ShowWindow(self.empty, SW_HIDE) };
            for card in &self.cards {
                place(card.frame, x, y, width, self.px(card.height()));
                if let Some(details) = card.details {
                    place(details, inside, y + self.px(24), inner_width, self.px(20));
                }
                for (index, slider) in card.sliders.iter().enumerate() {
                    let row = y + self.px(card.settings_top() + index as i32 * 32);
                    let track_start = inside + self.px(92);
                    let value_x = inside + inner_width - self.px(42);
                    place(
                        slider.label,
                        inside,
                        row + self.px(5),
                        self.px(90),
                        self.px(22),
                    );
                    place(
                        slider.track,
                        track_start,
                        row,
                        value_x - track_start - self.px(6),
                        self.px(28),
                    );
                    place(
                        slider.value,
                        value_x,
                        row + self.px(5),
                        self.px(42),
                        self.px(22),
                    );
                }
                y += self.px(card.height() + 12);
            }
        }
    }

    fn scroll_message(&mut self, wparam: WPARAM) {
        if self.map.dragging() {
            return;
        }
        let mut info = SCROLLINFO {
            cbSize: size_of::<SCROLLINFO>() as u32,
            fMask: SIF_TRACKPOS | SIF_PAGE,
            ..Default::default()
        };
        unsafe { GetScrollInfo(self.view, SB_VERT, &mut info) };
        self.scroll = match wparam as u16 as i32 {
            SB_LINEUP => self.scroll - self.px(24),
            SB_LINEDOWN => self.scroll + self.px(24),
            SB_PAGEUP => self.scroll - info.nPage as i32,
            SB_PAGEDOWN => self.scroll + info.nPage as i32,
            SB_THUMBTRACK | SB_THUMBPOSITION => info.nTrackPos,
            SB_TOP => 0,
            SB_BOTTOM => self.view_height(),
            _ => return,
        };
        self.layout_view();
    }

    fn reveal_focus(&mut self, focus: HWND) {
        if focus == self.map.hwnd && self.map.dragging() {
            return;
        }
        unsafe {
            if focus.is_null() || IsChild(self.view, focus) == 0 {
                return;
            }
            let mut child = RECT::default();
            let mut viewport = RECT::default();
            GetWindowRect(focus, &mut child);
            MapWindowPoints(null_mut(), self.view, (&mut child as *mut RECT).cast(), 2);
            GetClientRect(self.view, &mut viewport);
            if child.top < 0 {
                self.scroll += child.top - self.px(8);
            } else if child.bottom > viewport.bottom {
                self.scroll += child.bottom - viewport.bottom + self.px(8);
            } else {
                return;
            }
        }
        self.layout_view();
    }

    fn clear_accessibility(&self) {
        self.clear_annotation(self.map.hwnd);
        self.clear_annotation(self.first);
        self.clear_annotation(self.second);
        for card in &self.cards {
            for slider in &card.sliders {
                self.clear_annotation(slider.track);
            }
        }
    }
}

impl Drop for Dashboard {
    fn drop(&mut self) {
        unsafe {
            DeleteObject(self.font);
            DeleteObject(self.heading_font);
        }
    }
}

unsafe extern "system" fn view_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            WM_COMMAND | WM_HSCROLL | WM_VSCROLL | WM_MOUSEWHEEL => {
                SendMessageW(GetParent(hwnd), msg, wparam, lparam)
            }
            WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => static_colors(wparam as HDC, hwnd, CARD),
            WM_DRAWITEM => draw_item(lparam),
            WM_NOTIFY => draw_notification(lparam),
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

unsafe extern "system" fn focus_subclass(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    parent: usize,
) -> LRESULT {
    unsafe {
        match msg {
            WM_SETFOCUS => {
                PostMessageW(parent as HWND, REVEAL_FOCUS, 0, 0);
            }
            WM_NCDESTROY => {
                RemoveWindowSubclass(hwnd, Some(focus_subclass), id);
            }
            _ => (),
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        if msg == WM_CTLCOLORSTATIC || msg == WM_CTLCOLORBTN {
            return static_colors(wparam as HDC, hwnd, BACKGROUND);
        }
        if msg == WM_DRAWITEM {
            return draw_item(lparam);
        }
        if msg == WM_COMMAND && wparam == TRAY_QUIT as usize && lparam == 0 {
            DestroyWindow(hwnd);
            return 0;
        }
        let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<Dashboard>;
        let Some(state) = state.as_ref() else {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        };
        let Ok(mut dashboard) = state.try_borrow_mut() else {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        };
        match msg {
            SHOW_DASHBOARD => dashboard.show(),
            TRAY_CALLBACK => {
                if let Some(point) = dashboard.tray_event(wparam, lparam) {
                    let data = dashboard.tray_data();
                    drop(dashboard);
                    show_tray_menu(hwnd, point, data);
                }
            }
            WORKER_READY => dashboard.process_events(),
            MAP_CHANGED => dashboard.update_map_controls(),
            REVEAL_FOCUS => dashboard.reveal_focus(GetFocus()),
            WM_CLOSE => {
                dashboard.map.cancel_drag();
                ShowWindow(hwnd, SW_HIDE);
                dashboard.revert_hidden_preview();
            }
            WM_DESTROY => {
                dashboard.clear_accessibility();
                Shell_NotifyIconW(NIM_DELETE, &dashboard.tray_data());
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                PostQuitMessage(0);
            }
            WM_SIZE => {
                dashboard.map.cancel_drag();
                if wparam as u32 == SIZE_MINIMIZED {
                    dashboard.revert_hidden_preview();
                } else {
                    dashboard.reflow();
                }
            }
            WM_DISPLAYCHANGE => {
                dashboard.display_dirty = true;
                if dashboard.layout_state == LayoutState::Idle {
                    dashboard.map_fresh = false;
                    dashboard.update_arrangement();
                }
                dashboard.schedule_display_refresh();
            }
            WM_TIMER if wparam == PREVIEW_TIMER => dashboard.update_preview_countdown(),
            WM_TIMER if wparam == DISPLAY_REFRESH_TIMER => {
                KillTimer(hwnd, DISPLAY_REFRESH_TIMER);
                if dashboard.display_dirty && IsWindowVisible(hwnd) != 0 {
                    dashboard.refresh_devices();
                }
            }
            WM_DPICHANGED => {
                dashboard.map.cancel_drag();
                dashboard.scroll = dashboard.scroll * (wparam as u16 as i32) / dashboard.dpi as i32;
                dashboard.dpi = wparam as u16 as u32;
                let rect = &*(lparam as *const RECT);
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    rect.left,
                    rect.top,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                dashboard.update_fonts();
                dashboard.reflow();
            }
            WM_SETTINGCHANGE => {
                dashboard.update_fonts();
                dashboard.reflow();
            }
            WM_GETMINMAXINFO => {
                let info = &mut *(lparam as *mut MINMAXINFO);
                let mut frame = RECT {
                    right: dashboard.px(480),
                    bottom: dashboard.px(440),
                    ..Default::default()
                };
                AdjustWindowRectExForDpi(
                    &mut frame,
                    WINDOW_STYLE,
                    0,
                    WINDOW_EX_STYLE,
                    dashboard.dpi,
                );
                info.ptMinTrackSize.x = frame.right - frame.left;
                info.ptMinTrackSize.y = frame.bottom - frame.top;
            }
            WM_COMMAND if wparam as u16 == IDCANCEL as u16 => {
                dashboard.map.cancel_drag();
                ShowWindow(hwnd, SW_HIDE);
                dashboard.revert_hidden_preview();
            }
            WM_COMMAND => dashboard.command(wparam),
            WM_HSCROLL if lparam != 0 => dashboard.slider_changed(lparam as HWND),
            WM_VSCROLL => dashboard.scroll_message(wparam),
            WM_MOUSEWHEEL => {
                if dashboard.map.dragging() {
                    return 0;
                }
                dashboard.wheel_delta += (wparam >> 16) as i16 as i32;
                let steps = dashboard.wheel_delta / WHEEL_DELTA as i32;
                if steps != 0 {
                    dashboard.wheel_delta %= WHEEL_DELTA as i32;
                    dashboard.scroll -= steps * dashboard.px(48);
                    dashboard.layout_view();
                }
            }
            WM_KEYDOWN if wparam == VK_ESCAPE as usize => {
                dashboard.map.cancel_drag();
                ShowWindow(hwnd, SW_HIDE);
                dashboard.revert_hidden_preview();
            }
            _ if msg == dashboard.taskbar_created && dashboard.taskbar_created != 0 => {
                dashboard.add_tray_icon()
            }
            _ => return DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
    0
}

fn static_colors(hdc: HDC, owner: HWND, color: u32) -> LRESULT {
    unsafe {
        SetTextColor(hdc, TEXT);
        SetBkColor(hdc, color);
        GetClassLongPtrW(owner, GCLP_HBRBACKGROUND) as LRESULT
    }
}

fn draw_item(lparam: LPARAM) -> LRESULT {
    let Some(item) = (unsafe { (lparam as *const DRAWITEMSTRUCT).as_ref() }) else {
        return 0;
    };
    if item.CtlType != ODT_BUTTON {
        return 0;
    }
    unsafe {
        let mut chars = vec![0u16; GetWindowTextLengthW(item.hwndItem).max(0) as usize + 1];
        let n =
            GetWindowTextW(item.hwndItem, chars.as_mut_ptr(), chars.len() as i32).max(0) as usize;
        let caption = String::from_utf16_lossy(&chars[..n]);
        let dpi = GetDpiForWindow(item.hwndItem).max(96) as i32;
        let px = |v: i32| (v * dpi + 48) / 96;
        let rect = item.rcItem;
        let font = SendMessageW(item.hwndItem, WM_GETFONT, 0, 0) as HFONT;
        let saved = SaveDC(item.hDC);
        if !font.is_null() {
            SelectObject(item.hDC, font);
        }
        if item.CtlID == 0 {
            // Frame controls are non-interactive and sit behind native children.
            let mut frame = rect;
            frame.right -= 1;
            frame.bottom -= 1;
            rounded(item.hDC, frame, px(12), CARD, BORDER, 1);
            let header = RECT {
                left: rect.left + px(14),
                top: rect.top + px(5),
                right: rect.right - px(12),
                bottom: rect.top + px(27),
            };
            text(
                item.hDC,
                header,
                &caption,
                ACCENT,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
            );
        } else {
            fill(
                item.hDC,
                rect,
                if item.CtlID == REFRESH as u32 {
                    BACKGROUND
                } else {
                    CARD
                },
            );
            let disabled = item.itemState & ODS_DISABLED != 0;
            let selected = item.itemState & ODS_SELECTED != 0;
            let emphasis = [PREVIEW, KEEP].contains(&(item.CtlID as u16));
            let border = if disabled {
                BORDER
            } else if emphasis {
                ACCENT
            } else {
                rgb(69, 100, 127)
            };
            let bg = if disabled {
                rgb(31, 44, 58)
            } else if selected {
                rgb(26, 93, 105)
            } else if emphasis {
                rgb(26, 70, 83)
            } else {
                rgb(38, 54, 73)
            };
            let mut box_rect = rect;
            box_rect.right -= 1;
            box_rect.bottom -= 1;
            rounded(item.hDC, box_rect, px(9), bg, border, 1);
            text(
                item.hDC,
                rect,
                &caption,
                if disabled { MUTED } else { TEXT },
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
            );
            if item.itemState & ODS_FOCUS != 0 {
                let mut focus = rect;
                InflateRect(&mut focus, -px(3), -px(3));
                DrawFocusRect(item.hDC, &focus);
            }
        }
        RestoreDC(item.hDC, saved);
    }
    1
}

fn draw_notification(lparam: LPARAM) -> LRESULT {
    let Some(header) = (unsafe { (lparam as *const NMHDR).as_ref() }) else {
        return 0;
    };
    if header.code != NM_CUSTOMDRAW {
        return 0;
    }
    unsafe {
        let mut class = [0u16; 64];
        let n =
            GetClassNameW(header.hwndFrom, class.as_mut_ptr(), class.len() as i32).max(0) as usize;
        if String::from_utf16_lossy(&class[..n]) != "msctls_trackbar32" {
            return CDRF_DODEFAULT as LRESULT;
        }
        let item = &*(lparam as *const NMCUSTOMDRAW);
        if item.dwDrawStage != CDDS_PREPAINT {
            return CDRF_DODEFAULT as LRESULT;
        }
        let mut bounds = RECT::default();
        GetClientRect(header.hwndFrom, &mut bounds);
        let mut channel = RECT::default();
        let mut thumb = RECT::default();
        SendMessageW(
            header.hwndFrom,
            TBM_GETCHANNELRECT,
            0,
            (&mut channel as *mut RECT) as isize,
        );
        SendMessageW(
            header.hwndFrom,
            TBM_GETTHUMBRECT,
            0,
            (&mut thumb as *mut RECT) as isize,
        );
        let dpi = GetDpiForWindow(header.hwndFrom).max(96) as i32;
        let px = |v: i32| (v * dpi + 48) / 96;
        let y = bounds.bottom / 2;
        fill(item.hdc, bounds, CARD);
        channel.top = y - px(3);
        channel.bottom = y + px(3);
        rounded(item.hdc, channel, px(6), BORDER, BORDER, 1);
        let enabled = IsWindowEnabled(header.hwndFrom) != 0;
        let center = (thumb.right + thumb.left) / 2;
        let filled = RECT {
            right: center.clamp(channel.left, channel.right),
            ..channel
        };
        rounded(
            item.hdc,
            filled,
            px(6),
            if enabled { ACCENT } else { MUTED },
            if enabled { ACCENT } else { MUTED },
            1,
        );
        let knob_radius = px(7).max(3);
        let knob = RECT {
            left: center - knob_radius,
            top: y - knob_radius,
            right: center + knob_radius + 1,
            bottom: y + knob_radius + 1,
        };
        rounded(
            item.hdc,
            knob,
            2 * knob_radius,
            if enabled { TEXT } else { MUTED },
            if enabled { ACCENT } else { BORDER },
            1,
        );
        if GetFocus() == header.hwndFrom {
            InflateRect(&mut bounds, -1, -1);
            DrawFocusRect(item.hdc, &bounds);
        }
        CDRF_SKIPDEFAULT as LRESULT
    }
}

fn show_tray_menu(hwnd: HWND, point: POINT, data: NOTIFYICONDATAW) {
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        AppendMenuW(menu, MF_STRING, TRAY_OPEN as usize, w!("&Open dashboard"));
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        AppendMenuW(menu, MF_STRING, TRAY_QUIT as usize, w!("&Quit"));
        SetForegroundWindow(hwnd);
        let action = TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
            point.x,
            point.y,
            0,
            hwnd,
            null(),
        );
        DestroyMenu(menu);
        PostMessageW(hwnd, WM_NULL, 0, 0);
        match action {
            TRAY_OPEN => {
                PostMessageW(hwnd, SHOW_DASHBOARD, 0, 0);
            }
            TRAY_QUIT => {
                PostMessageW(hwnd, WM_COMMAND, TRAY_QUIT as usize, 0);
            }
            _ => {
                Shell_NotifyIconW(NIM_SETFOCUS, &data);
            }
        }
    }
}

fn place(hwnd: HWND, x: i32, y: i32, width: i32, height: i32) {
    unsafe {
        let w = width.max(0);
        let h = height.max(0);
        let mut current = RECT::default();
        if GetWindowRect(hwnd, &mut current) != 0 {
            MapWindowPoints(
                null_mut(),
                GetParent(hwnd),
                (&mut current as *mut RECT).cast(),
                2,
            );
            if (
                current.left,
                current.top,
                current.right - current.left,
                current.bottom - current.top,
            ) == (x, y, w, h)
            {
                return;
            }
        }
        MoveWindow(hwnd, x, y, w, h, 1);
    }
}

fn child(parent: HWND, class: PCWSTR, text: &str, style: u32, ex_style: u32, id: u16) -> HWND {
    let text = wide(text);
    unsafe {
        let hwnd = CreateWindowExW(
            ex_style,
            class,
            text.as_ptr(),
            WS_CHILD | WS_VISIBLE | style,
            0,
            0,
            0,
            0,
            parent,
            id as usize as HMENU,
            GetModuleHandleW(null()),
            null::<c_void>(),
        );
        if style & WS_TABSTOP != 0 && !hwnd.is_null() {
            SetWindowSubclass(
                hwnd,
                Some(focus_subclass),
                1,
                GetAncestor(hwnd, GA_ROOT) as usize,
            );
        }
        hwnd
    }
}

fn group(parent: HWND, text: &str) -> HWND {
    child(
        parent,
        w!("BUTTON"),
        text,
        WS_GROUP | WS_DISABLED | BS_OWNERDRAW as u32 | WS_CLIPSIBLINGS,
        WS_EX_TRANSPARENT,
        0,
    )
}

fn label(parent: HWND, text: &str) -> HWND {
    child(parent, w!("STATIC"), text, SS_LEFT | SS_NOPREFIX, 0, 0)
}

fn button(parent: HWND, text: &str, id: u16) -> HWND {
    child(
        parent,
        w!("BUTTON"),
        text,
        WS_TABSTOP | BS_OWNERDRAW as u32,
        0,
        id,
    )
}

fn combo(parent: HWND, id: u16) -> HWND {
    child(
        parent,
        w!("COMBOBOX"),
        "",
        WS_TABSTOP | WS_VSCROLL | CBS_DROPDOWNLIST as u32,
        0,
        id,
    )
}

fn set_text(hwnd: HWND, text: &str) {
    let text = wide(text);
    unsafe { SetWindowTextW(hwnd, text.as_ptr()) };
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn last_error(context: &str) -> String {
    format!("{context}: {}", std::io::Error::last_os_error())
}
