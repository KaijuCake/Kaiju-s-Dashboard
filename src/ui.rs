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

use crate::audio::AudioEndpoint;
use crate::commands::{Command, Event};
use crate::ddc_controls::{Control as DdcControl, Controls as DdcControls};
use crate::display_map::{
    ACCENT, BACKGROUND, BORDER, CARD, DisplayMap, MAP_CHANGED, MUTED, TEXT, fill, rgb, rounded,
    text,
};
use crate::icon::AppIcon;
use crate::layout::DisplayModes;
use crate::model::{DisplayTile, Monitor, Setting};
use crate::profiles::{HotkeyAction, HotkeyBindings, HotkeyChord, Hotkeys, LayoutProfile};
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
const AUDIO_TIMER: usize = 3;
const TAB_DISPLAYS: u16 = 120;
const TAB_MONITORS: u16 = 121;
const TAB_AUDIO: u16 = 122;
const PROFILE_NAME: u16 = 130;
const PROFILE_SAVE: u16 = 131;
const PROFILE_CHOICE: u16 = 132;
const PROFILE_RESTORE: u16 = 133;
const PROFILE_REMOVE: u16 = 134;
const MODE_DISPLAY: u16 = 135;
const MODE_READ: u16 = 136;
const MODE_PICK: u16 = 137;
const MODE_PREVIEW: u16 = 138;
const MAKE_PRIMARY: u16 = 139;
const DDC_DISPLAY: u16 = 140;
const DDC_READ: u16 = 141;
const DDC_INPUT: u16 = 142;
const DDC_COLOR: u16 = 143;
const DDC_INPUT_SET: u16 = 144;
const DDC_COLOR_SET: u16 = 145;
const AUDIO_DEVICE: u16 = 146;
const AUDIO_MUTE: u16 = 147;
const AUDIO_READ: u16 = 148;
const PRESET_NAME: u16 = 149;
const PRESET_PICK: u16 = 150;
const PRESET_SAVE: u16 = 151;
const PRESET_APPLY: u16 = 152;
const PRESET_REMOVE: u16 = 153;
const DIM_ALL: u16 = 154;
const BRIGHTEN_ALL: u16 = 155;
const HOTKEY_ACTION: u16 = 156;
const HOTKEY_CHORD: u16 = 157;
const HOTKEY_SAVE: u16 = 158;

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
    pending: Option<(u64, u8)>,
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Displays,
    Monitors,
    Audio,
}

struct AdvancedUi {
    page: Page,
    nav: [HWND; 3],
    layout_frame: HWND,
    profile_name: HWND,
    profile_choice: HWND,
    profile_save: HWND,
    profile_restore: HWND,
    profile_remove: HWND,
    hotkey_hint: HWND,
    hotkey_action: HWND,
    hotkey_chord: HWND,
    hotkey_save: HWND,
    bindings: Option<HotkeyBindings>,
    profiles_busy: bool,
    profiles: Vec<LayoutProfile>,
    profiles_ready: bool,
    mode_frame: HWND,
    mode_display: HWND,
    mode_read: HWND,
    mode_pick: HWND,
    mode_preview: HWND,
    make_primary: HWND,
    mode_note: HWND,
    modes: Option<(String, DisplayModes)>,
    modes_loading: bool,
    tiles: Vec<DisplayTile>,
    preset_frame: HWND,
    preset_name: HWND,
    preset_pick: HWND,
    preset_save: HWND,
    preset_apply: HWND,
    preset_remove: HWND,
    preset_note: HWND,
    dim_all: HWND,
    brighten_all: HWND,
    presets: Vec<String>,
    presets_ready: bool,
    preset_busy: bool,
    ddc_frame: HWND,
    ddc_display: HWND,
    ddc_read: HWND,
    ddc_input: HWND,
    ddc_color: HWND,
    ddc_input_set: HWND,
    ddc_color_set: HWND,
    ddc_note: HWND,
    ddc: Option<(String, DdcControls)>,
    ddc_busy: bool,
    audio_frame: HWND,
    audio_device: HWND,
    audio_read: HWND,
    audio_track: HWND,
    audio_value: HWND,
    audio_mute: HWND,
    audio_note: HWND,
    endpoints: Vec<AudioEndpoint>,
    audio_loading: bool,
    audio_needs_selection: bool,
    audio_pending: Option<(String, u64, u8)>,
    mute_pending: Option<(String, bool)>,
    hotkeys: Option<Hotkeys>,
}

impl AdvancedUi {
    fn new(hwnd: HWND, view: HWND) -> Result<Self, String> {
        let hotkey_note =
            "Layouts restore only the connected active display set. Loading shortcuts…";
        let result = Self {
            page: Page::Displays,
            nav: [
                button(hwnd, "● Displays", TAB_DISPLAYS),
                button(hwnd, "Monitors", TAB_MONITORS),
                button(hwnd, "Windows audio", TAB_AUDIO),
            ],
            layout_frame: group(view, "02 / Saved arrangements"),
            profile_name: edit(view, PROFILE_NAME),
            profile_choice: combo(view, PROFILE_CHOICE),
            profile_save: button(view, "Save layout", PROFILE_SAVE),
            profile_restore: button(view, "Preview saved", PROFILE_RESTORE),
            profile_remove: button(view, "Remove", PROFILE_REMOVE),
            hotkey_hint: label(view, hotkey_note),
            hotkey_action: combo(view, HOTKEY_ACTION),
            hotkey_chord: edit(view, HOTKEY_CHORD),
            hotkey_save: button(view, "Save shortcut", HOTKEY_SAVE),
            bindings: None,
            profiles_busy: false,
            profiles: Vec::new(),
            profiles_ready: false,
            mode_frame: group(view, "03 / Display mode & primary"),
            mode_display: combo(view, MODE_DISPLAY),
            mode_read: button(view, "Read modes", MODE_READ),
            mode_pick: combo(view, MODE_PICK),
            mode_preview: button(view, "Preview mode", MODE_PREVIEW),
            make_primary: button(view, "Make primary", MAKE_PRIMARY),
            mode_note: label(view, "Choose a display and read Windows-supported modes."),
            modes: None,
            modes_loading: false,
            tiles: Vec::new(),
            preset_frame: group(view, "01 / Linked brightness & monitor presets"),
            preset_name: edit(view, PRESET_NAME),
            preset_pick: combo(view, PRESET_PICK),
            preset_save: button(view, "Save preset", PRESET_SAVE),
            preset_apply: button(view, "Apply preset", PRESET_APPLY),
            preset_remove: button(view, "Remove", PRESET_REMOVE),
            preset_note: label(
                view,
                "Shared brightness steps preserve differences. Presets save hardware levels.",
            ),
            dim_all: button(view, "&Dim all by 10", DIM_ALL),
            brighten_all: button(view, "&Brighten all by 10", BRIGHTEN_ALL),
            presets: vec![],
            presets_ready: false,
            preset_busy: false,
            ddc_frame: group(view, "03 / Monitor input & color"),
            ddc_display: combo(view, DDC_DISPLAY),
            ddc_read: button(view, "Read controls", DDC_READ),
            ddc_input: combo(view, DDC_INPUT),
            ddc_color: combo(view, DDC_COLOR),
            ddc_input_set: button(view, "Switch input", DDC_INPUT_SET),
            ddc_color_set: button(view, "Set color", DDC_COLOR_SET),
            ddc_note: label(
                view,
                "Choose an external monitor. Only reported choices are offered.",
            ),
            ddc: None,
            ddc_busy: false,
            audio_frame: group(view, "01 / Windows playback (not monitor hardware volume)"),
            audio_device: combo(view, AUDIO_DEVICE),
            audio_read: button(view, "Read devices", AUDIO_READ),
            audio_track: child(view, TRACKBAR_CLASSW, "", WS_TABSTOP | TBS_NOTICKS, 0, 0),
            audio_value: label(view, "—"),
            audio_mute: button(view, "Mute", AUDIO_MUTE),
            audio_note: label(
                view,
                "Windows playback volume and mute work independently of DDC/CI.",
            ),
            endpoints: Vec::new(),
            audio_loading: false,
            audio_needs_selection: false,
            audio_pending: None,
            mute_pending: None,
            hotkeys: None,
        };
        reset_combo(
            result.hotkey_action,
            &hotkey_actions()
                .into_iter()
                .map(|(name, _)| name)
                .collect::<Vec<_>>(),
            Some(0),
        );
        unsafe {
            SendMessageW(
                result.hotkey_chord,
                0x1501,
                1,
                w!("Ctrl+Shift+F2 or blank to disable") as isize,
            );
            SendMessageW(
                result.profile_name,
                0x1501,
                1,
                w!("Name (e.g. Desk, Travel)") as isize,
            );
            SendMessageW(result.audio_track, TBM_SETRANGEMAX, 0, 100);
        }
        if result.handles().iter().any(|h| h.is_null()) {
            return Err(last_error("Could not create advanced controls"));
        }
        for handle in [
            result.layout_frame,
            result.mode_frame,
            result.preset_frame,
            result.ddc_frame,
            result.audio_frame,
        ] {
            unsafe {
                SetWindowPos(
                    handle,
                    HWND_BOTTOM,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
        }
        Ok(result)
    }
    fn displays(&self) -> Vec<HWND> {
        vec![
            self.layout_frame,
            self.profile_name,
            self.profile_choice,
            self.profile_save,
            self.profile_restore,
            self.profile_remove,
            self.hotkey_hint,
            self.hotkey_action,
            self.hotkey_chord,
            self.hotkey_save,
            self.mode_frame,
            self.mode_display,
            self.mode_read,
            self.mode_pick,
            self.mode_preview,
            self.make_primary,
            self.mode_note,
        ]
    }
    fn monitors(&self) -> Vec<HWND> {
        vec![
            self.preset_frame,
            self.preset_name,
            self.preset_pick,
            self.preset_save,
            self.preset_apply,
            self.preset_remove,
            self.preset_note,
            self.dim_all,
            self.brighten_all,
            self.ddc_frame,
            self.ddc_display,
            self.ddc_read,
            self.ddc_input,
            self.ddc_color,
            self.ddc_input_set,
            self.ddc_color_set,
            self.ddc_note,
        ]
    }
    fn audio(&self) -> Vec<HWND> {
        vec![
            self.audio_frame,
            self.audio_device,
            self.audio_read,
            self.audio_track,
            self.audio_value,
            self.audio_mute,
            self.audio_note,
        ]
    }
    fn handles(&self) -> Vec<HWND> {
        self.nav
            .into_iter()
            .chain(self.displays())
            .chain(self.monitors())
            .chain(self.audio())
            .collect()
    }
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
    advanced: AdvancedUi,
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
    suppress_auto_refresh: bool,
    request_sequence: u64,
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
        let subtitle = label(
            hwnd,
            concat!("YOUR DISPLAY CONTROL DECK  ·  v", env!("CARGO_PKG_VERSION")),
        );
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
            advanced: AdvancedUi::new(hwnd, view)?,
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
            suppress_auto_refresh: false,
            request_sequence: 0,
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
        for (handle, name) in [
            (dashboard.advanced.preset_name, "Monitor preset name"),
            (dashboard.advanced.preset_pick, "Saved monitor preset"),
            (dashboard.advanced.profile_name, "Saved layout name"),
            (dashboard.advanced.profile_choice, "Saved arrangement"),
            (
                dashboard.advanced.mode_display,
                "Display for resolution, refresh, rotation or primary",
            ),
            (dashboard.advanced.mode_pick, "Supported display mode"),
            (
                dashboard.advanced.ddc_display,
                "Monitor for input source and color preset",
            ),
            (dashboard.advanced.ddc_input, "Reported input sources"),
            (dashboard.advanced.ddc_color, "Reported color presets"),
            (dashboard.advanced.audio_device, "Windows playback device"),
            (dashboard.advanced.audio_track, "Windows playback volume"),
        ] {
            dashboard.annotate(handle, name);
        }
        dashboard.annotate(dashboard.advanced.hotkey_action, "Shortcut action");
        dashboard.annotate(
            dashboard.advanced.hotkey_chord,
            "Keyboard shortcut, or blank to disable",
        );
        dashboard.update_fonts();
        dashboard.switch_page(Page::Displays);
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
            for handle in self.advanced.handles() {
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
        if self.refreshing
            || self.layout_state != LayoutState::Idle
            || self.advanced.ddc_busy
            || self.advanced.preset_busy
        {
            return;
        }
        self.suppress_auto_refresh = false;
        self.refreshing = true;
        self.advanced.modes = None;
        self.advanced.ddc = None;
        reset_combo(self.advanced.mode_pick, &[], None);
        reset_combo(self.advanced.ddc_input, &[], None);
        reset_combo(self.advanced.ddc_color, &[], None);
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
        if self.display_dirty
            && !self.suppress_auto_refresh
            && !self.refreshing
            && self.layout_state == LayoutState::Idle
            && !self.advanced.ddc_busy
            && !self.advanced.preset_busy
        {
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
            &format!(
                "{} CONNECTED  ·  v{}",
                monitors.len(),
                env!("CARGO_PKG_VERSION")
            ),
        );
        self.update_advanced_monitors(&monitors);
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
                let label = label(
                    self.view,
                    if setting == Setting::Volume {
                        "Monitor gain"
                    } else if setting == Setting::Brightness {
                        "Brightness"
                    } else {
                        "Contrast"
                    },
                );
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
            EnableWindow(
                self.refresh,
                (idle && !self.refreshing && !self.advanced.ddc_busy && !self.advanced.preset_busy)
                    as i32,
            );
            for slider in self.cards.iter().flat_map(|card| &card.sliders) {
                EnableWindow(
                    slider.track,
                    (idle
                        && !self.refreshing
                        && !self.display_dirty
                        && !self.advanced.preset_busy
                        && !self.advanced.ddc_busy) as i32,
                );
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
                    (can_swap
                        && idle
                        && !self.refreshing
                        && !self.map.dirty()
                        && !self.advanced.ddc_busy
                        && !self.advanced.preset_busy) as i32,
                );
            }
            EnableWindow(
                self.swap,
                (idle
                    && can_swap
                    && !self.refreshing
                    && !self.map.dirty()
                    && self.selected_displays().is_some()
                    && !self.advanced.ddc_busy
                    && !self.advanced.preset_busy
                    && !self.display_dirty) as i32,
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
        let editable = idle
            && !self.refreshing
            && !self.display_dirty
            && self.map_fresh
            && !self.advanced.preset_busy
            && !self.advanced.ddc_busy;
        let reason = if let Some(error) = self.map_error.as_deref() {
            Some(error)
        } else if self.suppress_auto_refresh && self.display_dirty {
            Some("Input may have changed. Refresh explicitly when ready.")
        } else if self.refreshing || self.display_dirty && idle {
            Some("Refreshing the display arrangement…")
        } else if !idle {
            Some("Windows layout preview is in progress.")
        } else {
            None
        };
        self.map.set_editable(editable, reason);
        self.update_map_controls();
        self.update_advanced_controls();
        self.page_visibility();
    }

    fn update_map_controls(&mut self) {
        let idle = self.layout_state == LayoutState::Idle;
        let dirty = self.map.dirty();
        let preview = self.map.proposal().is_some()
            && idle
            && !self.advanced.preset_busy
            && !self.advanced.ddc_busy;
        unsafe {
            EnableWindow(self.preview, preview as i32);
            EnableWindow(self.reset_map, (dirty && idle && !self.refreshing) as i32);
            EnableWindow(
                self.swap,
                (idle
                    && self.map_fresh
                    && !self.refreshing
                    && !dirty
                    && self.selected_displays().is_some()
                    && !self.advanced.ddc_busy
                    && !self.advanced.preset_busy
                    && !self.display_dirty) as i32,
            );
            for control in [self.first, self.second] {
                EnableWindow(
                    control,
                    (idle
                        && self.map_fresh
                        && !self.refreshing
                        && !dirty
                        && self.cards.len() >= 2
                        && !self.advanced.ddc_busy
                        && !self.advanced.preset_busy
                        && !self.display_dirty) as i32,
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
        let first = combo_index(self.first)?;
        let second = combo_index(self.second)?;
        if first == second {
            return None;
        }
        let a = &self.cards.get(first)?.monitor;
        let b = &self.cards.get(second)?.monitor;
        self.matching_tile(a)?;
        self.matching_tile(b)?;
        Some((&a.device_name, &b.device_name))
    }
    fn slider_changed(&mut self, handle: HWND) {
        if self.layout_state != LayoutState::Idle {
            return;
        }
        if handle == self.advanced.audio_track {
            self.audio_slider_changed();
            return;
        }
        if self.refreshing
            || self.display_dirty
            || self.advanced.preset_busy
            || self.advanced.ddc_busy
        {
            return;
        }
        for card in &mut self.cards {
            if let Some(slider) = card
                .sliders
                .iter_mut()
                .find(|slider| slider.track == handle)
            {
                let percent = unsafe { SendMessageW(handle, TBM_GETPOS, 0, 0) } as u8;
                if percent != slider.pending.map(|(_, p)| p).unwrap_or(slider.confirmed) {
                    self.request_sequence = self.request_sequence.wrapping_add(1);
                    let request = self.request_sequence;
                    slider.pending = Some((request, percent));
                    slider.show_value(percent);
                    self.worker.submit(Command::Set {
                        id: card.monitor.id.clone(),
                        setting: slider.setting,
                        percent,
                        request,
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
                            if !same_tiles(&self.advanced.tiles, &tiles) {
                                self.advanced.modes = None;
                                reset_combo(self.advanced.mode_pick, &[], None);
                                set_text(
                                    self.advanced.mode_note,
                                    "Read supported modes for the selected display.",
                                );
                            }
                            self.advanced.tiles = tiles.clone();
                            self.map_fresh = true;
                            self.map_error = None;
                            self.map.set_tiles(tiles);
                        }
                        Err(error) => {
                            // Keep the last useful visual snapshot, but do not allow writes.
                            self.map_fresh = false;
                            self.advanced.tiles.clear();
                            self.advanced.modes = None;
                            self.map_error = Some(error);
                        }
                    }
                    self.update_arrangement();
                }
                Event::SetResult {
                    id,
                    setting,
                    percent,
                    request,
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
                    if slider.pending == Some((request, percent)) {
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
                Event::Modes {
                    device_name,
                    result,
                } => self.modes_result(device_name, result),
                Event::LayoutProfiles(result) => self.profiles_result(result),
                Event::Presets(result) => self.presets_result(result),
                Event::PresetFinished(result) => {
                    self.advanced.preset_busy = false;
                    self.schedule_display_refresh();
                    set_text(self.advanced.preset_note, &result.unwrap_or_else(|e| e));
                    self.update_arrangement();
                }
                Event::Audio(result) => self.audio_result(result),
                Event::AudioVolume {
                    id,
                    percent,
                    request,
                    result,
                } => self.audio_volume_result(id, percent, request, result),
                Event::AudioMute { id, muted, result } => self.audio_mute_result(id, muted, result),
                Event::Ddc { id, result } => self.ddc_result(id, result),
                Event::DdcChanged {
                    id,
                    control,
                    result,
                } => self.ddc_changed(id, control, result),
                Event::Notice(result) => {
                    self.advanced.profiles_busy = false;
                    self.set_status(&result.unwrap_or_else(|e| e));
                    self.update_advanced_controls();
                }
                Event::LayoutPending { deadline } => {
                    self.switch_page(Page::Displays);

                    self.layout_state = LayoutState::Previewing;
                    self.map_fresh = false;
                    self.preview_started = Some(deadline);
                    unsafe {
                        SetTimer(self.hwnd, PREVIEW_TIMER, 250, None);
                    }
                    self.update_arrangement();
                    self.update_preview_countdown();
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
                    // A refresh-only / 180-degree mode change may keep the same geometry.
                    // Never use a previously read mode as though it were the new current mode.
                    self.advanced.modes = None;
                    reset_combo(self.advanced.mode_pick, &[], None);
                    set_text(
                        self.advanced.mode_note,
                        "Read the current Windows mode again.",
                    );
                    self.display_dirty = true;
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
        if self.advanced_command(id, notification) {
            return;
        }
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
                if self.layout_state == LayoutState::Idle
                    && self.map_fresh
                    && !self.refreshing
                    && !self.advanced.ddc_busy
                    && !self.advanced.preset_busy
                    && !self.display_dirty =>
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
                && !self.map.dirty()
                && !self.advanced.ddc_busy
                && !self.advanced.preset_busy
                && !self.display_dirty =>
            {
                let Some((first, second)) = self.selected_displays() else {
                    return;
                };
                self.worker.submit(Command::Swap {
                    expected: self.advanced.tiles.clone(),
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
            if let Some(deadline) = self.preview_started {
                let duration = deadline.saturating_duration_since(Instant::now());
                let remaining = duration.as_secs() + u64::from(duration.subsec_nanos() > 0);
                if self.map_fresh {
                    self.set_status(&format!(
                        "Keep this display configuration? Auto-revert in {remaining} seconds."
                    ));
                } else {
                    self.set_status(&format!(
                        "Display configuration not yet verified. Auto-revert in {remaining} seconds."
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
        self.px(match self.advanced.page {
            Page::Displays => 8 + self.arrangement_height() + 12 + 250 + 12 + 178 + 12,
            Page::Monitors => 8 + 190 + 12 + self.cards_height() + 46 + 186 + 12,
            Page::Audio => 8 + 170 + 12,
        })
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
                bottom: (self.px(120) + self.view_height()).clamp(self.px(420), self.px(800)),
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
        let header = self.px(116);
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
        let gap = self.px(6);
        let tab_width = (window.right - 2 * padding - 2 * gap) / 3;
        for (i, handle) in self.advanced.nav.into_iter().enumerate() {
            place(
                handle,
                padding + i as i32 * (tab_width + gap),
                self.px(77),
                tab_width,
                self.px(30),
            );
        }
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
        self.page_visibility();
        if self.advanced.page == Page::Audio {
            self.layout_audio(x, y, width, inside, inner_width);
            return;
        }
        if self.advanced.page == Page::Displays {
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
            self.layout_display_extras(x, y, width, inside, inner_width);
            return;
        }
        self.layout_presets(x, y, width, inside, inner_width);
        y += self.px(202);
        place(self.section, x, y, width, self.px(24));
        y += self.px(26);
        if self.cards.is_empty() {
            place(self.empty, x, y + self.px(8), width, self.px(28));
            unsafe { ShowWindow(self.empty, SW_SHOW) };
            y += self.px(44);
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
        self.layout_ddc(x, y, width, inside, inner_width);
    }

    fn page_visibility(&self) {
        let displays = self.advanced.page == Page::Displays;
        let monitors = self.advanced.page == Page::Monitors;
        let audio = self.advanced.page == Page::Audio;
        let confirm = matches!(
            self.layout_state,
            LayoutState::Previewing | LayoutState::Finishing
        );
        for h in [
            self.arrangement,
            self.map.hwnd,
            self.map_hint,
            self.settings,
        ] {
            show_control(h, displays);
        }
        for h in [self.first, self.second, self.swap] {
            show_control(h, displays && self.cards.len() >= 2);
        }
        for h in [self.preview, self.reset_map] {
            show_control(h, displays && !confirm);
        }
        for h in [self.keep, self.revert] {
            show_control(h, displays && confirm);
        }
        show_control(self.section, monitors);
        show_control(self.empty, monitors && self.cards.is_empty());
        for card in &self.cards {
            show_control(card.frame, monitors);
            if let Some(h) = card.details {
                show_control(h, monitors);
            }
            for s in &card.sliders {
                for h in [s.label, s.track, s.value] {
                    show_control(h, monitors);
                }
            }
        }
        for h in self.advanced.displays() {
            show_control(h, displays);
        }
        for h in self.advanced.monitors() {
            show_control(h, monitors);
        }
        for h in self.advanced.audio() {
            show_control(h, audio);
        }
    }

    fn switch_page(&mut self, page: Page) {
        if self.advanced.page != page {
            self.map.cancel_drag();
            self.advanced.page = page;
            self.scroll = 0;
            for (i, title) in ["Displays", "Monitors", "Windows audio"]
                .into_iter()
                .enumerate()
            {
                set_text(
                    self.advanced.nav[i],
                    &if [Page::Displays, Page::Monitors, Page::Audio][i] == page {
                        format!("● {title}")
                    } else {
                        title.to_owned()
                    },
                );
            }
            self.page_visibility();
            self.reflow();
        }
        unsafe {
            if page == Page::Audio {
                SetTimer(self.hwnd, AUDIO_TIMER, 3000, None);
            } else {
                KillTimer(self.hwnd, AUDIO_TIMER);
            }
        }
        if page == Page::Audio
            && self.layout_state == LayoutState::Idle
            && !self.advanced.audio_loading
        {
            self.advanced.audio_loading = true;
            self.worker.submit(Command::ReadAudio);
        }
        self.update_advanced_controls();
    }

    fn update_advanced_monitors(&mut self, monitors: &[Monitor]) {
        let old: Vec<_> = self
            .cards
            .iter()
            .map(|c| (&c.monitor.id, &c.monitor.device_name, &c.monitor.name))
            .collect();
        let new: Vec<_> = monitors
            .iter()
            .map(|m| (&m.id, &m.device_name, &m.name))
            .collect();
        if old == new {
            return;
        }
        let mode = combo_index(self.advanced.mode_display)
            .and_then(|i| self.cards.get(i))
            .map(|c| c.monitor.id.clone());
        let ddc = combo_index(self.advanced.ddc_display)
            .and_then(|i| self.cards.get(i))
            .map(|c| c.monitor.id.clone());
        let names: Vec<_> = monitors
            .iter()
            .map(|m| format!("{} · {}", m.name, m.device_name.trim_start_matches(r"\\.\")))
            .collect();
        reset_combo(
            self.advanced.mode_display,
            &names,
            mode.and_then(|id| monitors.iter().position(|m| m.id == id)),
        );
        reset_combo(
            self.advanced.ddc_display,
            &names,
            ddc.and_then(|id| monitors.iter().position(|m| m.id == id)),
        );
        self.advanced.modes = None;
        reset_combo(self.advanced.mode_pick, &[], None);
        self.advanced.ddc = None;
        reset_combo(self.advanced.ddc_input, &[], None);
        reset_combo(self.advanced.ddc_color, &[], None);
        set_text(
            self.advanced.mode_note,
            "Choose a display and read Windows-supported modes.",
        );
        set_text(
            self.advanced.ddc_note,
            "Choose an external monitor. Only reported choices are offered.",
        );
    }
    fn matching_tile(&self, monitor: &Monitor) -> Option<&DisplayTile> {
        self.advanced.tiles.iter().find(|tile| {
            tile.device_name.eq_ignore_ascii_case(&monitor.device_name)
                && tile
                    .route_key
                    .splitn(3, ':')
                    .nth(2)
                    .is_some_and(|id| id.eq_ignore_ascii_case(&monitor.id))
        })
    }
    fn selected_mode_target(&self) -> Option<&Monitor> {
        let monitor = &self
            .cards
            .get(combo_index(self.advanced.mode_display)?)?
            .monitor;
        self.matching_tile(monitor)?;
        Some(monitor)
    }
    fn selected_primary_target(&self) -> Option<&Monitor> {
        let monitor = self.selected_mode_target()?;
        (!self.matching_tile(monitor)?.primary).then_some(monitor)
    }
    fn selected_ddc_target(&self) -> Option<&Monitor> {
        combo_index(self.advanced.ddc_display)
            .and_then(|i| self.cards.get(i))
            .map(|c| &c.monitor)
    }
    fn sync_map_selection(&mut self) {
        if let Some(device) = self.map.selected_device() {
            let select = self
                .cards
                .iter()
                .position(|c| c.monitor.device_name == device);
            if select.is_some() && select != combo_index(self.advanced.mode_display) {
                unsafe {
                    SendMessageW(self.advanced.mode_display, CB_SETCURSEL, select.unwrap(), 0);
                }
                self.advanced.modes = None;
                reset_combo(self.advanced.mode_pick, &[], None);
                set_text(
                    self.advanced.mode_note,
                    "Read supported modes for this display.",
                );
                self.update_advanced_controls();
            }
        }
    }
    fn update_advanced_controls(&self) {
        let idle = self.layout_state == LayoutState::Idle;
        let stable = idle
            && !self.refreshing
            && !self.display_dirty
            && !self.advanced.preset_busy
            && !self.advanced.ddc_busy;
        let layout_ok = stable && self.map_fresh && !self.map.dirty();
        let a = &self.advanced;
        for h in a.nav {
            enable(h, idle);
        }
        for h in [a.profile_name, a.profile_save] {
            enable(h, layout_ok && a.profiles_ready && !a.profiles_busy);
        }
        for h in [a.profile_choice, a.profile_restore, a.profile_remove] {
            enable(
                h,
                layout_ok && a.profiles_ready && !a.profiles_busy && !a.profiles.is_empty(),
            );
        }
        for h in [a.hotkey_action, a.hotkey_chord, a.hotkey_save] {
            enable(h, stable && a.profiles_ready && !a.profiles_busy);
        }
        enable(
            a.mode_display,
            layout_ok && !a.modes_loading && !self.cards.is_empty(),
        );
        enable(
            a.mode_read,
            layout_ok && !a.modes_loading && self.selected_mode_target().is_some(),
        );
        enable(
            a.make_primary,
            layout_ok && !a.modes_loading && self.selected_primary_target().is_some(),
        );
        let choice = a.modes.as_ref().is_some_and(|(device, m)| {
            self.selected_mode_target()
                .is_some_and(|t| t.device_name == *device)
                && !m.available.is_empty()
        });
        enable(a.mode_pick, layout_ok && !a.modes_loading && choice);
        enable(
            a.mode_preview,
            layout_ok
                && !a.modes_loading
                && choice
                && a.modes.as_ref().is_some_and(|(_, m)| {
                    combo_index(a.mode_pick)
                        .and_then(|i| m.available.get(i))
                        .is_some_and(|mode| *mode != m.current)
                }),
        );
        let preset_ready = stable && a.presets_ready;
        enable(a.preset_name, preset_ready);
        enable(
            a.preset_save,
            preset_ready
                && self.cards.iter().any(|c| {
                    c.monitor.brightness.is_some()
                        || c.monitor.volume.is_some()
                        || c.monitor.contrast.is_some()
                }),
        );
        enable(a.preset_pick, preset_ready && !a.presets.is_empty());
        enable(
            a.preset_apply,
            preset_ready && combo_index(a.preset_pick).is_some(),
        );
        enable(
            a.preset_remove,
            preset_ready && combo_index(a.preset_pick).is_some(),
        );
        for h in [a.dim_all, a.brighten_all] {
            enable(
                h,
                stable && self.cards.iter().any(|c| c.monitor.brightness.is_some()),
            );
        }
        enable(a.ddc_display, stable && !self.cards.is_empty());
        enable(
            a.ddc_read,
            stable
                && self
                    .selected_ddc_target()
                    .is_some_and(|m| m.connection != "Built-in"),
        );
        let selected = a
            .ddc
            .as_ref()
            .filter(|(id, _)| self.selected_ddc_target().is_some_and(|m| &m.id == id))
            .map(|(_, ddc)| ddc);
        enable(
            a.ddc_input,
            stable
                && selected
                    .is_some_and(|d| d.input.current.is_some() && !d.input.choices.is_empty()),
        );
        enable(
            a.ddc_color,
            stable
                && selected
                    .is_some_and(|d| d.color.current.is_some() && !d.color.choices.is_empty()),
        );
        enable(
            a.ddc_input_set,
            stable
                && selected.is_some_and(|d| {
                    combo_index(a.ddc_input)
                        .and_then(|i| d.input.choices.get(i))
                        .is_some_and(|c| Some(c.value) != d.input.current)
                }),
        );
        enable(
            a.ddc_color_set,
            stable
                && selected.is_some_and(|d| {
                    combo_index(a.ddc_color)
                        .and_then(|i| d.color.choices.get(i))
                        .is_some_and(|c| Some(c.value) != d.color.current)
                }),
        );
        let endpoint = combo_index(a.audio_device).and_then(|i| a.endpoints.get(i));
        enable(
            a.audio_device,
            idle && !a.endpoints.is_empty()
                && a.audio_pending.is_none()
                && a.mute_pending.is_none(),
        );
        enable(a.audio_read, idle && !a.audio_loading);
        enable(a.audio_track, idle && endpoint.is_some());
        enable(
            a.audio_mute,
            idle && endpoint.is_some() && a.mute_pending.is_none(),
        );
    }

    fn layout_display_extras(&self, x: i32, mut y: i32, width: i32, inside: i32, w: i32) {
        let a = &self.advanced;
        let gap = self.px(8);
        let b = self.px(124);
        place(a.layout_frame, x, y, width, self.px(250));
        place(
            a.profile_name,
            inside,
            y + self.px(32),
            w - b - gap,
            self.px(28),
        );
        place(
            a.profile_save,
            inside + w - b,
            y + self.px(32),
            b,
            self.px(28),
        );
        place(
            a.profile_choice,
            inside,
            y + self.px(68),
            w - b - gap,
            self.px(180),
        );
        place(
            a.profile_restore,
            inside + w - b,
            y + self.px(68),
            b,
            self.px(28),
        );
        place(
            a.profile_remove,
            inside,
            y + self.px(104),
            self.px(88),
            self.px(28),
        );
        place(
            a.hotkey_hint,
            inside + self.px(96),
            y + self.px(104),
            w - self.px(96),
            self.px(54),
        );
        place(
            a.hotkey_action,
            inside,
            y + self.px(166),
            w - b - gap,
            self.px(190),
        );
        place(
            a.hotkey_chord,
            inside,
            y + self.px(204),
            w - b - gap,
            self.px(28),
        );
        place(
            a.hotkey_save,
            inside + w - b,
            y + self.px(204),
            b,
            self.px(28),
        );
        y += self.px(262);
        place(a.mode_frame, x, y, width, self.px(178));
        place(
            a.mode_display,
            inside,
            y + self.px(32),
            w - b - gap,
            self.px(176),
        );
        place(a.mode_read, inside + w - b, y + self.px(32), b, self.px(28));
        place(
            a.mode_pick,
            inside,
            y + self.px(68),
            w - b - gap,
            self.px(240),
        );
        place(
            a.mode_preview,
            inside + w - b,
            y + self.px(68),
            b,
            self.px(28),
        );
        place(a.make_primary, inside, y + self.px(104), b, self.px(28));
        place(
            a.mode_note,
            inside + b + gap,
            y + self.px(102),
            w - b - gap,
            self.px(62),
        );
    }
    fn layout_presets(&self, x: i32, y: i32, width: i32, inside: i32, w: i32) {
        let a = &self.advanced;
        let b = self.px(124);
        let gap = self.px(8);
        place(a.preset_frame, x, y, width, self.px(190));
        place(
            a.dim_all,
            inside,
            y + self.px(32),
            (w - gap) / 2,
            self.px(28),
        );
        place(
            a.brighten_all,
            inside + (w + gap) / 2,
            y + self.px(32),
            (w - gap) / 2,
            self.px(28),
        );
        place(
            a.preset_name,
            inside,
            y + self.px(68),
            w - b - gap,
            self.px(28),
        );
        place(
            a.preset_save,
            inside + w - b,
            y + self.px(68),
            b,
            self.px(28),
        );
        place(
            a.preset_pick,
            inside,
            y + self.px(104),
            w - b - gap,
            self.px(180),
        );
        place(
            a.preset_apply,
            inside + w - b,
            y + self.px(104),
            b,
            self.px(28),
        );
        place(
            a.preset_remove,
            inside,
            y + self.px(140),
            self.px(88),
            self.px(28),
        );
        place(
            a.preset_note,
            inside + self.px(96),
            y + self.px(137),
            w - self.px(96),
            self.px(48),
        );
    }
    fn layout_ddc(&self, x: i32, y: i32, width: i32, inside: i32, w: i32) {
        let a = &self.advanced;
        let b = self.px(124);
        let gap = self.px(8);
        place(a.ddc_frame, x, y, width, self.px(186));
        place(
            a.ddc_display,
            inside,
            y + self.px(32),
            w - b - gap,
            self.px(176),
        );
        place(a.ddc_read, inside + w - b, y + self.px(32), b, self.px(28));
        place(
            a.ddc_input,
            inside,
            y + self.px(68),
            w - b - gap,
            self.px(180),
        );
        place(
            a.ddc_input_set,
            inside + w - b,
            y + self.px(68),
            b,
            self.px(28),
        );
        place(
            a.ddc_color,
            inside,
            y + self.px(104),
            w - b - gap,
            self.px(180),
        );
        place(
            a.ddc_color_set,
            inside + w - b,
            y + self.px(104),
            b,
            self.px(28),
        );
        place(a.ddc_note, inside, y + self.px(140), w, self.px(44));
    }
    fn layout_audio(&self, x: i32, y: i32, width: i32, inside: i32, w: i32) {
        let a = &self.advanced;
        let gap = self.px(8);
        let b = self.px(124);
        place(a.audio_frame, x, y, width, self.px(170));
        place(
            a.audio_device,
            inside,
            y + self.px(32),
            w - b - gap,
            self.px(184),
        );
        place(
            a.audio_read,
            inside + w - b,
            y + self.px(32),
            b,
            self.px(28),
        );
        place(
            a.audio_track,
            inside,
            y + self.px(70),
            w - b - self.px(52),
            self.px(28),
        );
        place(
            a.audio_value,
            inside + w - b - self.px(46),
            y + self.px(76),
            self.px(46),
            self.px(22),
        );
        place(
            a.audio_mute,
            inside + w - b,
            y + self.px(70),
            b,
            self.px(28),
        );
        place(a.audio_note, inside, y + self.px(108), w, self.px(54));
    }

    fn show_hotkey_chord(&self) {
        let value = combo_index(self.advanced.hotkey_action)
            .and_then(|i| hotkey_actions().get(i).cloned())
            .and_then(|(_, action)| self.advanced.bindings.as_ref()?.get(action))
            .map(HotkeyChord::label)
            .unwrap_or_default();
        set_text(self.advanced.hotkey_chord, &value);
    }
    fn profiles_result(&mut self, result: Result<(Vec<LayoutProfile>, HotkeyBindings), String>) {
        self.advanced.profiles_busy = false;
        match result {
            Ok((profiles, bindings)) => {
                let selected = combo_index(self.advanced.profile_choice)
                    .and_then(|i| self.advanced.profiles.get(i))
                    .map(|p| p.name.clone());
                let binding_changed = self.advanced.bindings.as_ref() != Some(&bindings);
                if binding_changed {
                    drop(self.advanced.hotkeys.take());
                    self.advanced.hotkeys =
                        Some(Hotkeys::register_configured(self.hwnd, &bindings));
                    self.advanced.bindings = Some(bindings.clone());
                    self.show_hotkey_chord();
                }
                if self.advanced.profiles != profiles || binding_changed {
                    let names: Vec<_> = profiles
                        .iter()
                        .map(|p| {
                            format!(
                                "{} · {}",
                                p.name,
                                bindings
                                    .get(HotkeyAction::Restore(p.slot))
                                    .map(HotkeyChord::label)
                                    .unwrap_or_else(|| "shortcut off".into())
                            )
                        })
                        .collect();
                    let i = selected
                        .and_then(|name| profiles.iter().position(|p| p.name == name))
                        .or_else(|| (!profiles.is_empty()).then_some(0));
                    reset_combo(self.advanced.profile_choice, &names, i);
                }
                self.advanced.profiles = profiles;
                self.advanced.profiles_ready = true;
                let failures = self
                    .advanced
                    .hotkeys
                    .as_ref()
                    .map(|h| h.failures())
                    .unwrap_or_default();
                let note = if failures.is_empty() {
                    "Layouts save only the active connected displays. Change topology in Windows Display Settings.".into()
                } else {
                    format!("Some shortcuts are unavailable: {}", failures.join(", "))
                };
                set_text(self.advanced.hotkey_hint, &note);
                let dim = bindings
                    .get(HotkeyAction::DimLinked)
                    .map(HotkeyChord::label)
                    .unwrap_or_else(|| "off".into());
                let bright = bindings
                    .get(HotkeyAction::BrightenLinked)
                    .map(HotkeyChord::label)
                    .unwrap_or_else(|| "off".into());
                set_text(
                    self.advanced.preset_note,
                    &format!("Relative brightness. Dim: {dim}; brighten: {bright}."),
                );
                if binding_changed && !failures.is_empty() {
                    self.set_status(&note);
                }
            }
            Err(e) => {
                self.advanced.profiles_ready = false;
                drop(self.advanced.hotkeys.take());
                self.advanced.bindings = None;
                set_text(self.advanced.hotkey_hint, &e);
            }
        }
        self.update_advanced_controls();
    }
    fn presets_result(&mut self, result: Result<Vec<String>, String>) {
        match result {
            Ok(names) => {
                let selected = combo_index(self.advanced.preset_pick)
                    .and_then(|i| self.advanced.presets.get(i))
                    .cloned();
                if names != self.advanced.presets {
                    let i = selected
                        .and_then(|name| names.iter().position(|p| p == &name))
                        .or_else(|| (!names.is_empty()).then_some(0));
                    reset_combo(self.advanced.preset_pick, &names, i);
                }
                self.advanced.presets = names;
                self.advanced.presets_ready = true;
            }
            Err(e) => {
                self.advanced.presets_ready = false;
                set_text(self.advanced.preset_note, &e);
            }
        }
        self.update_advanced_controls();
    }
    fn modes_result(&mut self, device: String, result: Result<DisplayModes, String>) {
        self.advanced.modes_loading = false;
        if self
            .selected_mode_target()
            .is_some_and(|t| t.device_name == device)
            && self.map_fresh
            && !self.display_dirty
        {
            match result {
                Ok(m) => {
                    let names: Vec<_> = m.available.iter().map(|m| mode_label(*m)).collect();
                    let idx = m.available.iter().position(|mode| *mode == m.current);
                    reset_combo(self.advanced.mode_pick, &names, idx);
                    set_text(
                        self.advanced.mode_note,
                        &format!(
                            "Current: {}. Preview will revert unless kept.",
                            mode_label(m.current)
                        ),
                    );
                    self.advanced.modes = Some((device, m));
                }
                Err(e) => {
                    self.advanced.modes = None;
                    reset_combo(self.advanced.mode_pick, &[], None);
                    set_text(self.advanced.mode_note, &e);
                }
            }
        }
        self.update_advanced_controls();
    }
    fn ddc_result(&mut self, id: String, result: Result<DdcControls, String>) {
        self.advanced.ddc_busy = false;
        if self.selected_ddc_target().is_some_and(|m| m.id == id) && !self.display_dirty {
            match result {
                Ok(controls) => {
                    for (selection, combo) in [
                        (&controls.input, self.advanced.ddc_input),
                        (&controls.color, self.advanced.ddc_color),
                    ] {
                        let names: Vec<_> =
                            selection.choices.iter().map(|c| c.label.clone()).collect();
                        reset_combo(
                            combo,
                            &names,
                            selection
                                .current
                                .and_then(|v| selection.choices.iter().position(|c| c.value == v)),
                        );
                    }
                    let current = |control: DdcControl, value: Option<u8>| {
                        value
                            .map(|v| {
                                format!("{} (0x{v:02X})", control.label(v).unwrap_or("Unknown"))
                            })
                            .unwrap_or_else(|| "unavailable".into())
                    };
                    let note = format!(
                        "Input: {}. Color: {}. Only reported choices can change.",
                        current(DdcControl::InputSource, controls.input.current),
                        current(DdcControl::ColorPreset, controls.color.current)
                    );
                    set_text(self.advanced.ddc_note, &note);
                    self.advanced.ddc = Some((id, controls));
                }
                Err(e) => {
                    self.advanced.ddc = None;
                    reset_combo(self.advanced.ddc_input, &[], None);
                    reset_combo(self.advanced.ddc_color, &[], None);
                    set_text(self.advanced.ddc_note, &e);
                }
            }
        }
        self.update_arrangement();
        self.schedule_display_refresh();
    }
    fn ddc_changed(
        &mut self,
        id: String,
        control: DdcControl,
        result: Result<crate::ddc_controls::Change, String>,
    ) {
        self.advanced.ddc_busy = false;
        if control == DdcControl::InputSource {
            self.suppress_auto_refresh = true;
            self.display_dirty = true;
            self.map_fresh = false;
            self.advanced.modes = None;
            unsafe {
                KillTimer(self.hwnd, DISPLAY_REFRESH_TIMER);
            }
            self.set_status("Input may have changed. Refresh manually when ready.");
        }
        if self.selected_ddc_target().is_some_and(|m| m.id == id) {
            // Never assume the command left DDC connected: force a deliberate
            // fresh read before another change, especially after input switching.
            self.advanced.ddc = None;
            reset_combo(self.advanced.ddc_input, &[], None);
            reset_combo(self.advanced.ddc_color, &[], None);
            set_text(
                self.advanced.ddc_note,
                &result.map(|c| c.message).unwrap_or_else(|e| e),
            );
        }
        self.update_arrangement();
        self.schedule_display_refresh();
    }

    fn audio_result(&mut self, result: Result<Vec<AudioEndpoint>, String>) {
        self.advanced.audio_loading = false;
        match result {
            Ok(endpoints) => {
                let old_id = combo_index(self.advanced.audio_device)
                    .and_then(|i| self.advanced.endpoints.get(i))
                    .map(|a| a.id.clone());
                let had_endpoints = !self.advanced.endpoints.is_empty();
                let old: Vec<_> = self
                    .advanced
                    .endpoints
                    .iter()
                    .map(|a| (&a.id, &a.name, a.is_default))
                    .collect();
                let new: Vec<_> = endpoints
                    .iter()
                    .map(|a| (&a.id, &a.name, a.is_default))
                    .collect();
                let disconnected = old_id
                    .as_ref()
                    .is_some_and(|id| !endpoints.iter().any(|e| &e.id == id));
                if disconnected {
                    self.advanced.audio_needs_selection = true;
                }
                if old != new {
                    let names: Vec<_> = endpoints
                        .iter()
                        .enumerate()
                        .map(|(i, a)| {
                            let duplicate =
                                endpoints.iter().filter(|e| e.name == a.name).count() > 1;
                            let ordinal = if duplicate {
                                format!(
                                    " · device {}",
                                    1 + endpoints[..i].iter().filter(|e| e.name == a.name).count()
                                )
                            } else {
                                String::new()
                            };
                            format!(
                                "{}{}{}",
                                a.name,
                                ordinal,
                                if a.is_default {
                                    " · Windows default"
                                } else {
                                    ""
                                }
                            )
                        })
                        .collect();
                    let index = old_id
                        .as_ref()
                        .and_then(|id| endpoints.iter().position(|e| &e.id == id))
                        .or_else(|| {
                            if had_endpoints || self.advanced.audio_needs_selection {
                                None
                            } else {
                                endpoints
                                    .iter()
                                    .position(|e| e.is_default)
                                    .or_else(|| (!endpoints.is_empty()).then_some(0))
                            }
                        });
                    if disconnected {
                        unsafe {
                            SendMessageW(self.advanced.audio_track, WM_CANCELMODE, 0, 0);
                        }
                    }
                    reset_combo(self.advanced.audio_device, &names, index);
                }
                self.advanced.endpoints = endpoints;
                set_text(
                    self.advanced.audio_note,
                    if self.advanced.endpoints.is_empty() {
                        "No active Windows playback devices."
                    } else if combo_index(self.advanced.audio_device).is_none() {
                        "Playback device changed. Select a device before adjusting volume."
                    } else {
                        "Windows playback controls are independent of monitor hardware volume."
                    },
                );
                self.show_audio_state();
            }
            Err(e) => {
                if !self.advanced.endpoints.is_empty() {
                    self.advanced.audio_needs_selection = true;
                }
                self.advanced.endpoints.clear();
                unsafe {
                    SendMessageW(self.advanced.audio_track, WM_CANCELMODE, 0, 0);
                }
                reset_combo(self.advanced.audio_device, &[], None);
                set_text(self.advanced.audio_note, &e);
                self.show_audio_state();
            }
        }
        self.update_advanced_controls();
    }
    fn show_audio_state(&self) {
        let a = &self.advanced;
        if let Some(endpoint) = combo_index(a.audio_device).and_then(|i| a.endpoints.get(i)) {
            let percent = a
                .audio_pending
                .as_ref()
                .filter(|(id, _, _)| id == &endpoint.id)
                .map(|(_, _, v)| *v)
                .unwrap_or(endpoint.volume);
            unsafe {
                if SendMessageW(a.audio_track, TBM_GETPOS, 0, 0) != percent as isize {
                    SendMessageW(a.audio_track, TBM_SETPOS, 1, percent as isize);
                }
            }
            set_text(a.audio_value, &format!("{percent}%"));
            let muted = a
                .mute_pending
                .as_ref()
                .filter(|(id, _)| id == &endpoint.id)
                .map(|(_, v)| *v)
                .unwrap_or(endpoint.muted);
            set_text(a.audio_mute, if muted { "Unmute" } else { "Mute" });
        } else {
            set_text(a.audio_value, "—");
            set_text(a.audio_mute, "Mute");
        }
    }
    fn audio_slider_changed(&mut self) {
        let a = &mut self.advanced;
        let Some(endpoint) = combo_index(a.audio_device).and_then(|i| a.endpoints.get(i)) else {
            return;
        };
        let value = unsafe { SendMessageW(a.audio_track, TBM_GETPOS, 0, 0) } as u8;
        if a.audio_pending
            .as_ref()
            .filter(|(id, _, _)| id == &endpoint.id)
            .map(|(_, _, p)| *p)
            .unwrap_or(endpoint.volume)
            == value
        {
            return;
        }
        self.request_sequence = self.request_sequence.wrapping_add(1);
        let request = self.request_sequence;
        a.audio_pending = Some((endpoint.id.clone(), request, value));
        set_text(a.audio_value, &format!("{value}%"));
        self.worker.submit(Command::SetAudioVolume {
            id: endpoint.id.clone(),
            percent: value,
            request,
        });
        self.update_advanced_controls();
    }
    fn audio_volume_result(
        &mut self,
        id: String,
        percent: u8,
        request: u64,
        result: Result<u8, String>,
    ) {
        if let Ok(actual) = result {
            if let Some(e) = self.advanced.endpoints.iter_mut().find(|e| e.id == id) {
                e.volume = actual;
            }
        }
        if self
            .advanced
            .audio_pending
            .as_ref()
            .is_some_and(|(i, r, p)| *i == id && *r == request && *p == percent)
        {
            self.advanced.audio_pending = None;
            if let Err(e) = result {
                set_text(self.advanced.audio_note, &e);
            }
            self.show_audio_state();
        }
        self.update_advanced_controls();
    }
    fn audio_mute_result(&mut self, id: String, muted: bool, result: Result<bool, String>) {
        if let Ok(actual) = result {
            if let Some(e) = self.advanced.endpoints.iter_mut().find(|e| e.id == id) {
                e.muted = actual;
            }
        }
        if self
            .advanced
            .mute_pending
            .as_ref()
            .is_some_and(|(i, p)| *i == id && *p == muted)
        {
            self.advanced.mute_pending = None;
            if let Err(e) = result {
                set_text(self.advanced.audio_note, &e);
            }
            self.show_audio_state();
        }
        self.update_advanced_controls();
    }
    fn begin_preview(&mut self, command: Command) {
        self.switch_page(Page::Displays);
        self.layout_state = LayoutState::Applying;
        self.update_arrangement();
        self.set_status("Applying display preview…");
        self.worker.submit(command);
    }
    fn quick_brightness(&mut self, delta: i16) {
        if self.layout_state != LayoutState::Idle
            || self.refreshing
            || self.display_dirty
            || self.advanced.preset_busy
            || self.advanced.ddc_busy
        {
            return;
        }
        let snapshot: Vec<_> = self
            .cards
            .iter()
            .map(|c| {
                let mut m = c.monitor.clone();
                m.brightness = c
                    .sliders
                    .iter()
                    .find(|s| s.setting == Setting::Brightness)
                    .map(|s| s.pending.map(|(_, p)| p).unwrap_or(s.confirmed));
                m
            })
            .collect();
        match crate::presets::shift_brightness(&snapshot, delta) {
            Ok(plan) => {
                for write in plan.writes {
                    if let Some(slider) = self
                        .cards
                        .iter_mut()
                        .find(|c| c.monitor.id == write.id)
                        .and_then(|c| c.sliders.iter_mut().find(|s| s.setting == write.setting))
                    {
                        self.request_sequence = self.request_sequence.wrapping_add(1);
                        let request = self.request_sequence;
                        slider.pending = Some((request, write.percent));
                        unsafe {
                            SendMessageW(slider.track, TBM_SETPOS, 1, write.percent as isize);
                        }
                        slider.show_value(write.percent);
                        self.worker.submit(Command::Set {
                            id: write.id,
                            setting: write.setting,
                            percent: write.percent,
                            request,
                        });
                    }
                }
                let note = format!(
                    "Linked brightness request: {:+} points. {} unsupported skipped.",
                    plan.applied_delta.unwrap_or(0),
                    plan.skipped.len()
                );
                set_text(self.advanced.preset_note, &note);
                self.set_status(&note);
            }
            Err(e) => {
                set_text(self.advanced.preset_note, &e);
                self.set_status(&e);
            }
        }
    }
    fn hotkey(&mut self, wparam: WPARAM) {
        let Some(action) = self
            .advanced
            .hotkeys
            .as_ref()
            .and_then(|h| h.action(wparam))
        else {
            return;
        };
        if self.layout_state != LayoutState::Idle
            || self.refreshing
            || self.advanced.preset_busy
            || self.advanced.ddc_busy
        {
            return;
        }
        match action {
            HotkeyAction::Restore(slot) => {
                if !self.advanced.profiles_ready
                    || !self.advanced.profiles.iter().any(|p| p.slot == slot)
                {
                    return;
                }
                self.show();
                self.begin_preview(Command::RestoreLayoutSlot(slot));
            }
            HotkeyAction::MakePrimary => {
                if !self.map_fresh || self.display_dirty || self.map.dirty() {
                    return;
                }
                let Some(device) = self
                    .selected_primary_target()
                    .map(|m| m.device_name.clone())
                else {
                    return;
                };
                self.show();
                self.begin_preview(Command::MakePrimary {
                    expected: self.advanced.tiles.clone(),
                    device_name: device,
                });
            }
            HotkeyAction::DimLinked => self.quick_brightness(-10),
            HotkeyAction::BrightenLinked => self.quick_brightness(10),
        }
    }

    fn advanced_command(&mut self, id: u16, notification: u16) -> bool {
        if notification == CBN_SELCHANGE as u16 {
            match id {
                MODE_DISPLAY => {
                    self.advanced.modes = None;
                    reset_combo(self.advanced.mode_pick, &[], None);
                    set_text(
                        self.advanced.mode_note,
                        "Read Windows-supported modes for the selected display.",
                    );
                }
                DDC_DISPLAY => {
                    self.advanced.ddc = None;
                    reset_combo(self.advanced.ddc_input, &[], None);
                    reset_combo(self.advanced.ddc_color, &[], None);
                    set_text(
                        self.advanced.ddc_note,
                        "Read supported input and color controls.",
                    );
                }
                AUDIO_DEVICE => {
                    self.advanced.audio_needs_selection = false;
                    self.show_audio_state();
                }
                HOTKEY_ACTION => self.show_hotkey_chord(),
                MODE_PICK | DDC_INPUT | DDC_COLOR | PROFILE_CHOICE | PRESET_PICK => {}
                _ => return false,
            }
            self.update_advanced_controls();
            return true;
        }
        if !(TAB_DISPLAYS..=HOTKEY_SAVE).contains(&id) {
            return false;
        }
        if notification != BN_CLICKED as u16 || self.layout_state != LayoutState::Idle {
            return true;
        }
        let stable = !self.refreshing
            && !self.display_dirty
            && !self.advanced.preset_busy
            && !self.advanced.ddc_busy;
        let layout_ok = stable && self.map_fresh && !self.map.dirty();
        match id {
            TAB_DISPLAYS => self.switch_page(Page::Displays),
            TAB_MONITORS => self.switch_page(Page::Monitors),
            TAB_AUDIO => self.switch_page(Page::Audio),
            HOTKEY_SAVE
                if stable && self.advanced.profiles_ready && !self.advanced.profiles_busy =>
            {
                if let Some((_, action)) = combo_index(self.advanced.hotkey_action)
                    .and_then(|i| hotkey_actions().get(i).cloned())
                {
                    let value = control_text(self.advanced.hotkey_chord);
                    let chord = if value.trim().is_empty() {
                        Ok(None)
                    } else {
                        HotkeyChord::parse(value.trim()).map(Some)
                    };
                    match chord {
                        Ok(chord) => {
                            self.advanced.profiles_busy = true;
                            self.worker.submit(Command::SetHotkey { action, chord });
                        }
                        Err(e) => self.set_status(&e),
                    }
                }
            }
            PROFILE_SAVE
                if layout_ok && self.advanced.profiles_ready && !self.advanced.profiles_busy =>
            {
                let name = control_text(self.advanced.profile_name).trim().to_owned();
                if name.is_empty() {
                    self.set_status("Enter a name for this display layout.");
                } else if !self
                    .advanced
                    .profiles
                    .iter()
                    .any(|p| p.name.to_lowercase() == name.to_lowercase())
                    || confirm(
                        self.hwnd,
                        "Replace the saved layout with the current arrangement?",
                    )
                {
                    self.advanced.profiles_busy = true;
                    self.worker.submit(Command::SaveLayout {
                        name,
                        expected: self.advanced.tiles.clone(),
                    });
                }
            }
            PROFILE_RESTORE if layout_ok && self.advanced.profiles_ready => {
                if let Some(name) = combo_index(self.advanced.profile_choice)
                    .and_then(|i| self.advanced.profiles.get(i))
                    .map(|p| p.name.clone())
                {
                    self.begin_preview(Command::RestoreLayout(name));
                }
            }
            PROFILE_REMOVE if stable && self.advanced.profiles_ready => {
                if let Some(name) = combo_index(self.advanced.profile_choice)
                    .and_then(|i| self.advanced.profiles.get(i))
                    .map(|p| p.name.clone())
                {
                    if confirm(self.hwnd, "Remove the selected saved layout?") {
                        self.advanced.profiles_busy = true;
                        self.worker.submit(Command::RemoveLayout(name));
                    }
                }
            }
            MODE_READ if layout_ok && !self.advanced.modes_loading => {
                if let Some(device) = self.selected_mode_target().map(|m| m.device_name.clone()) {
                    self.advanced.modes_loading = true;
                    self.advanced.modes = None;
                    set_text(self.advanced.mode_note, "Reading supported display modes…");
                    self.worker.submit(Command::ReadModes {
                        expected: self.advanced.tiles.clone(),
                        device_name: device,
                    });
                }
            }
            MODE_PREVIEW if layout_ok && !self.advanced.modes_loading => {
                if let Some((device, modes)) = self.advanced.modes.as_ref() {
                    if let Some(mode) = combo_index(self.advanced.mode_pick)
                        .and_then(|i| modes.available.get(i))
                        .copied()
                    {
                        self.begin_preview(Command::PreviewMode {
                            expected: self.advanced.tiles.clone(),
                            device_name: device.clone(),
                            original: modes.current,
                            mode,
                        });
                    }
                }
            }
            MAKE_PRIMARY if layout_ok => {
                if let Some(device) = self
                    .selected_primary_target()
                    .map(|m| m.device_name.clone())
                {
                    self.begin_preview(Command::MakePrimary {
                        expected: self.advanced.tiles.clone(),
                        device_name: device,
                    });
                }
            }
            PRESET_SAVE if stable && self.advanced.presets_ready => {
                let name = control_text(self.advanced.preset_name).trim().to_owned();
                if name.is_empty() {
                    set_text(
                        self.advanced.preset_note,
                        "Enter a name for this monitor preset.",
                    );
                } else if !self
                    .advanced
                    .presets
                    .iter()
                    .any(|p| p.to_lowercase() == name.to_lowercase())
                    || confirm(
                        self.hwnd,
                        "Replace the selected name with the current hardware settings?",
                    )
                {
                    self.advanced.preset_busy = true;
                    set_text(
                        self.advanced.preset_note,
                        "Reading actual hardware settings…",
                    );
                    self.worker.submit(Command::SavePreset(name));
                    self.update_arrangement();
                }
            }
            PRESET_APPLY | PRESET_REMOVE if stable && self.advanced.presets_ready => {
                if let Some(name) = combo_index(self.advanced.preset_pick)
                    .and_then(|i| self.advanced.presets.get(i))
                    .cloned()
                {
                    if id == PRESET_APPLY
                        || confirm(self.hwnd, "Remove the selected monitor preset?")
                    {
                        self.advanced.preset_busy = true;
                        set_text(
                            self.advanced.preset_note,
                            if id == PRESET_APPLY {
                                "Applying supported hardware values…"
                            } else {
                                "Removing preset…"
                            },
                        );
                        self.worker.submit(if id == PRESET_APPLY {
                            Command::ApplyPreset(name)
                        } else {
                            Command::RemovePreset(name)
                        });
                        self.update_arrangement();
                    }
                }
            }
            DIM_ALL => self.quick_brightness(-10),
            BRIGHTEN_ALL => self.quick_brightness(10),
            DDC_READ if stable => {
                if let Some(id) = self
                    .selected_ddc_target()
                    .filter(|m| m.connection != "Built-in")
                    .map(|m| m.id.clone())
                {
                    self.advanced.ddc_busy = true;
                    self.advanced.ddc = None;
                    set_text(self.advanced.ddc_note, "Reading monitor-reported controls…");
                    self.worker.submit(Command::ReadDdc { id });
                    self.update_arrangement();
                }
            }
            DDC_INPUT_SET | DDC_COLOR_SET if stable => {
                let control = if id == DDC_INPUT_SET {
                    DdcControl::InputSource
                } else {
                    DdcControl::ColorPreset
                };
                let pick = if id == DDC_INPUT_SET {
                    self.advanced.ddc_input
                } else {
                    self.advanced.ddc_color
                };
                if let Some((monitor, ddc)) = self.advanced.ddc.as_ref() {
                    let sel = if id == DDC_INPUT_SET {
                        &ddc.input
                    } else {
                        &ddc.color
                    };
                    if let Some(choice) = combo_index(pick)
                        .and_then(|i| sel.choices.get(i))
                        .filter(|c| Some(c.value) != sel.current)
                    {
                        let monitor = monitor.clone();
                        let value = choice.value;
                        let name = choice.label.clone();
                        let monitor_name = self
                            .selected_ddc_target()
                            .map(|m| m.name.clone())
                            .unwrap_or_else(|| "the selected monitor".into());
                        if id != DDC_INPUT_SET
                            || confirm(
                                self.hwnd,
                                &format!(
                                    "Switch {monitor_name} to {name}? This can cut off the monitor signal and app control. You may need the monitor's physical buttons to change back."
                                ),
                            )
                        {
                            if self.selected_ddc_target().is_none_or(|m| m.id != monitor)
                                || self.display_dirty
                            {
                                return true;
                            }
                            self.advanced.ddc_busy = true;
                            if control == DdcControl::InputSource {
                                self.suppress_auto_refresh = true;
                                unsafe {
                                    KillTimer(self.hwnd, DISPLAY_REFRESH_TIMER);
                                }
                            }
                            set_text(self.advanced.ddc_note, "Sending monitor command…");
                            self.worker.submit(Command::SetDdc {
                                id: monitor,
                                control,
                                value,
                            });
                            self.update_arrangement();
                        }
                    }
                }
            }
            AUDIO_READ if !self.advanced.audio_loading => {
                self.advanced.audio_loading = true;
                self.worker.submit(Command::ReadAudio);
            }
            AUDIO_MUTE if self.advanced.mute_pending.is_none() => {
                if let Some(endpoint) = combo_index(self.advanced.audio_device)
                    .and_then(|i| self.advanced.endpoints.get(i))
                {
                    let id = endpoint.id.clone();
                    let muted = !endpoint.muted;
                    self.advanced.mute_pending = Some((id.clone(), muted));
                    self.worker.submit(Command::SetAudioMute { id, muted });
                    self.show_audio_state();
                }
            }
            _ => {}
        }
        self.update_advanced_controls();
        true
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
        for handle in self.advanced.handles() {
            self.clear_annotation(handle);
        }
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
            WM_CTLCOLORSTATIC | WM_CTLCOLORBTN | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
                static_colors(wparam as HDC, hwnd, CARD)
            }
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
            // MessageBoxW has a nested pump. Do not re-enter mutable state;
            // remember topology notifications in a window property for a fresh read.
            if msg == WM_DISPLAYCHANGE || (msg == WM_DEVICECHANGE && wparam == 7) {
                SetPropW(hwnd, w!("KaijuTopologyChanged"), 1usize as _);
            }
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
            MAP_CHANGED => {
                dashboard.sync_map_selection();
                dashboard.update_map_controls();
                dashboard.update_advanced_controls();
            }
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
            WM_DISPLAYCHANGE | WM_DEVICECHANGE if msg == WM_DISPLAYCHANGE || wparam == 7 => {
                dashboard.display_dirty = true;
                if dashboard.layout_state == LayoutState::Idle {
                    dashboard.map_fresh = false;
                    dashboard.update_arrangement();
                }
                dashboard.schedule_display_refresh();
            }
            WM_HOTKEY => dashboard.hotkey(wparam),
            WM_TIMER if wparam == AUDIO_TIMER => {
                if dashboard.advanced.page == Page::Audio
                    && dashboard.layout_state == LayoutState::Idle
                    && !dashboard.advanced.audio_loading
                    && dashboard.advanced.audio_pending.is_none()
                    && dashboard.advanced.mute_pending.is_none()
                    && IsWindowVisible(hwnd) != 0
                    && IsIconic(hwnd) == 0
                {
                    dashboard.advanced.audio_loading = true;
                    dashboard.worker.submit(Command::ReadAudio);
                }
            }
            WM_TIMER if wparam == PREVIEW_TIMER => dashboard.update_preview_countdown(),
            WM_TIMER if wparam == DISPLAY_REFRESH_TIMER => {
                KillTimer(hwnd, DISPLAY_REFRESH_TIMER);
                if dashboard.display_dirty
                    && !dashboard.suppress_auto_refresh
                    && IsWindowVisible(hwnd) != 0
                {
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

fn hotkey_actions() -> Vec<(String, HotkeyAction)> {
    let mut actions: Vec<_> = (1..=9)
        .map(|i| (format!("Restore layout slot {i}"), HotkeyAction::Restore(i)))
        .collect();
    actions.extend([
        (
            "Make selected display primary".into(),
            HotkeyAction::MakePrimary,
        ),
        ("Dim linked brightness".into(), HotkeyAction::DimLinked),
        (
            "Brighten linked brightness".into(),
            HotkeyAction::BrightenLinked,
        ),
    ]);
    actions
}
fn show_control(hwnd: HWND, visible: bool) {
    unsafe {
        if ((GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_VISIBLE) != 0) != visible {
            ShowWindow(hwnd, if visible { SW_SHOW } else { SW_HIDE });
        }
    }
}
fn enable(hwnd: HWND, on: bool) {
    unsafe {
        if (IsWindowEnabled(hwnd) != 0) != on {
            EnableWindow(hwnd, on as i32);
        }
    }
}
fn combo_index(hwnd: HWND) -> Option<usize> {
    let n = unsafe { SendMessageW(hwnd, CB_GETCURSEL, 0, 0) };
    (n >= 0).then_some(n as usize)
}
fn reset_combo(hwnd: HWND, names: &[String], selected: Option<usize>) {
    unsafe {
        SendMessageW(hwnd, CB_RESETCONTENT, 0, 0);
        for name in names {
            let name = wide(name);
            SendMessageW(hwnd, CB_ADDSTRING, 0, name.as_ptr() as isize);
        }
        SendMessageW(hwnd, CB_SETCURSEL, selected.unwrap_or(usize::MAX), 0);
    }
}
fn control_text(hwnd: HWND) -> String {
    unsafe {
        let mut text = vec![0u16; 81];
        let n = GetWindowTextW(hwnd, text.as_mut_ptr(), 81).max(0) as usize;
        String::from_utf16_lossy(&text[..n])
    }
}
fn confirm(hwnd: HWND, message: &str) -> bool {
    let message = wide(message);
    unsafe {
        let ok = MessageBoxW(
            hwnd,
            message.as_ptr(),
            TITLE,
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
        ) == IDYES;
        // A worker notification may have been dispatched in the modal pump.
        PostMessageW(hwnd, WORKER_READY, 0, 0);
        if !RemovePropW(hwnd, w!("KaijuTopologyChanged")).is_null() {
            PostMessageW(hwnd, WM_DISPLAYCHANGE, 0, 0);
            return false;
        }
        ok
    }
}
fn same_tiles(a: &[DisplayTile], b: &[DisplayTile]) -> bool {
    a.len() == b.len() && a.iter().all(|t| b.contains(t))
}
fn mode_label(mode: crate::layout::DisplayMode) -> String {
    format!(
        "{} × {} · {} Hz · {}°",
        mode.width, mode.height, mode.refresh_hz, mode.rotation
    )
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

fn edit(parent: HWND, id: u16) -> HWND {
    let handle = child(
        parent,
        w!("EDIT"),
        "",
        WS_TABSTOP | WS_BORDER | ES_AUTOHSCROLL as u32,
        0,
        id,
    );
    unsafe {
        SendMessageW(handle, EM_SETLIMITTEXT, 80, 0);
        SendMessageW(handle, 0x1501, 1, w!("Type a preset name…") as isize);
    }
    handle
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
