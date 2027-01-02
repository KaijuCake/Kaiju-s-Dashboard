use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::{null, null_mut};
use std::time::Instant;

use windows::Win32::Foundation::HWND as AccessibleHwnd;
use windows::Win32::System::Com::CoCreateInstance;
use windows::Win32::UI::Accessibility::{CLSID_AccPropServices, IAccPropServices, PROPID_ACC_NAME};
use windows::core::PCWSTR as AccessibleText;
use windows_sys::Win32::Foundation::{
    GetLastError, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, SetLastError, WPARAM,
};
use windows_sys::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::SystemServices::{SS_LEFT, SS_NOPREFIX, SS_OWNERDRAW, SS_RIGHT};
use windows_sys::Win32::UI::Accessibility::NotifyWinEvent;
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::HiDpi::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetActiveWindow, GetCapture, GetFocus, IsWindowEnabled, SetFocus, TME_LEAVE,
    TRACKMOUSEEVENT, TrackMouseEvent, VK_ESCAPE,
};
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::core::{PCWSTR, w};

use crate::commands::{Command, Event};
use crate::ddc_controls::{Control as DdcControl, Controls as DdcControls};
use crate::design_grid::{FieldRow, Grid};
use crate::design_tokens as dt;
use crate::display_map::{DisplayMap, MAP_CHANGED, fill, rounded, text};
use crate::icon::AppIcon;
use crate::layout::DisplayModes;
use crate::model::{DisplayTile, Monitor, Setting};
use crate::nav_glyphs::{self, NavGlyph};
use crate::peripheral_tray::Preference;
use crate::peripherals::{BatterySource, PeripheralRefreshGate, PeripheralSnapshot, ScanState};
use crate::profiles::{HotkeyAction, HotkeyBindings, HotkeyChord, Hotkeys, LayoutProfile};
use crate::slider_design;
use crate::taskbar_selection::{Selection, SelectionStore};
use crate::taskbar_widget::TaskbarWidget;
use crate::theme::{self, Appearance};
use crate::topology_plan::{self, TopologyAction, TopologyDevice, TopologyInventory};
use crate::worker::Worker;

#[path = "scroll_geometry.rs"]
mod scroll_geometry;
use scroll_geometry::{ScrollMetrics, WheelAccumulator, dip_to_px, rescale_offset};

#[cfg(test)]
thread_local! {
    // Native regression instrumentation only; never present in the app.
    static CONTENT_PLAN_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

const TITLE: PCWSTR = w!("Kaiju's Dashboard");
pub const WINDOW_CLASS: PCWSTR = w!("KaijusDashboardWindow");
pub const SHOW_DASHBOARD: u32 = WM_APP + 3;
const VIEW_CLASS: PCWSTR = w!("KaijusDashboardView");
const TRAY_CALLBACK: u32 = WM_APP + 1;
const WORKER_READY: u32 = WM_APP + 2;
const REVEAL_FOCUS: u32 = WM_APP + 4;
const SHOW_DEVICES_FROM_WIDGET: u32 = WM_APP + 8;
const DISPLAY_REFRESH_TIMER: usize = 1;
const PREVIEW_TIMER: usize = 2;
const WORKER_RETRY_TIMER: usize = 4;
const PERIPHERALS_TIMER: usize = 5;
const WIDGET_TIMER: usize = 6;
const PERIPHERAL_FRESHNESS_TIMER: usize = 7;
const WIDGET_POLL_MS: u32 = 1_000;
const PERIPHERALS_POLL_MS: u32 = 90_000;
// Documented WinUser/Dbt.h notifications; no subscription or hardware wake API.
// https://learn.microsoft.com/windows/win32/power/wm-powerbroadcast
// https://learn.microsoft.com/windows/win32/devio/dbt-devnodes-changed
const DEVICE_NODES_CHANGED: WPARAM = 7;
const PERIPHERAL_SUSPEND: WPARAM = 4;
const PERIPHERAL_RESUME: WPARAM = 0x12;
const PERIPHERAL_SOURCE_NOTE: &str = "Windows controls native icon visibility, even when the taskbar has room. Tray settings opens Other system tray icons; Retry strip checks for a safe percentage display gap. Float allows a strip beside a full taskbar. Voltage-derived battery levels are estimates.";
const TAB_DISPLAYS: u16 = 120;
const TAB_MONITORS: u16 = 121;
const TAB_DEVICES: u16 = 123;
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
const DEVICES_READ: u16 = 159;
const DEVICES_TASKBAR: u16 = 160;
const DEVICES_AUTO: u16 = 161;
const DEVICES_CLEAR: u16 = 162;
const DEVICE_TASKBAR_TOGGLE: u16 = 163;
const TOPOLOGY_DISPLAY: u16 = 164;
const TOPOLOGY_MODE: u16 = 165;
const TOPOLOGY_SOURCE: u16 = 166;
const TOPOLOGY_PREVIEW: u16 = 167;
const TOPOLOGY_PC_ONLY: u16 = 168;
const TOPOLOGY_EXTERNAL_ONLY: u16 = 169;
const TOPOLOGY_EXTEND_ALL: u16 = 170;
const DEVICES_FLOAT: u16 = 171;
const DEVICES_TRAY_SETTINGS: u16 = 172;
const DEVICES_RETRY_STRIP: u16 = 173;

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
const STATUS_DETAILS: u16 = 109;
const MAP_PRIMARY: u16 = 110;
// Never collide with IDCANCEL (2), generated by Esc in dialog navigation.
const TRAY_OPEN: i32 = 1101;
const TRAY_QUIT: i32 = 1102;
const TRAY_BATTERY_TOGGLE: i32 = 1103;
const TRAY_STARTUP_TOGGLE: i32 = 1104;
const TRAY_FLOAT_TOGGLE: i32 = 1105;
const TRAY_ICON_SETTINGS: i32 = 1106;
const TRAY_RETRY_STRIP: i32 = 1107;
const DEFERRED_WINDOW_TIMER: usize = 12;
const DEFERRED_PERIPHERAL_TIMER: usize = 13;
const WINDOW_SETTLE_TIMER: usize = 14;
const WINDOW_SETTLE_MS: u32 = 400;
const WINDOW_SETTLE_RETRY_MS: u32 = 500;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(usize)]
enum WindowAction {
    Hide = 1,
    Show = 2,
    ShowDevices = 3,
    Quit = 4,
    Minimize = 5,
}

impl WindowAction {
    fn message(msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<Self> {
        match msg {
            WM_COMMAND if wparam == TRAY_QUIT as usize && lparam == 0 => Some(Self::Quit),
            SHOW_DASHBOARD => Some(Self::Show),
            SHOW_DEVICES_FROM_WIDGET => Some(Self::ShowDevices),
            WM_CLOSE => Some(Self::Hide),
            WM_SYSCOMMAND if wparam & 0xfff0 == SC_MINIMIZE as usize => Some(Self::Minimize),
            WM_COMMAND if wparam as u16 == IDCANCEL as u16 => Some(Self::Hide),
            WM_KEYDOWN if wparam == VK_ESCAPE as usize => Some(Self::Hide),
            _ => None,
        }
    }

    fn deferred(hwnd: HWND) -> Option<Self> {
        match unsafe { GetPropW(hwnd, w!("KaijuDeferredWindowAction")) } as usize {
            1 => Some(Self::Hide),
            2 => Some(Self::Show),
            3 => Some(Self::ShowDevices),
            4 => Some(Self::Quit),
            5 => Some(Self::Minimize),
            _ => None,
        }
    }

    fn defer(self, hwnd: HWND) {
        unsafe {
            // A requested Quit cannot be overwritten by a later request to
            // reveal the app. Other visibility changes are last-intent-wins.
            if Self::deferred(hwnd) != Some(Self::Quit) {
                SetPropW(hwnd, w!("KaijuDeferredWindowAction"), self as usize as _);
            }
            SetTimer(hwnd, DEFERRED_WINDOW_TIMER, 100, None);
        }
    }

    fn clear(hwnd: HWND) {
        unsafe {
            KillTimer(hwnd, DEFERRED_WINDOW_TIMER);
            RemovePropW(hwnd, w!("KaijuDeferredWindowAction"));
        }
    }

    fn dispatch(self, hwnd: HWND) {
        unsafe {
            let (msg, wp) = match self {
                Self::Hide => (WM_CLOSE, 0),
                Self::Show => (SHOW_DASHBOARD, 0),
                Self::ShowDevices => (SHOW_DEVICES_FROM_WIDGET, 0),
                Self::Quit => (WM_COMMAND, TRAY_QUIT as usize),
                Self::Minimize => (WM_SYSCOMMAND, SC_MINIMIZE as usize),
            };
            SendMessageW(hwnd, msg, wp, 0);
        }
    }
}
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
    unconfirmed: bool,
    accessible_name: String,
}

impl Slider {
    fn show_value(&self, percent: u8) {
        set_text(self.value, &format!("{percent}%"));
    }

    fn mark_unconfirmed(&mut self, unconfirmed: bool, access: Option<&IAccPropServices>) {
        if self.unconfirmed == unconfirmed {
            return;
        }
        self.unconfirmed = unconfirmed;
        let name = if unconfirmed {
            set_text(self.value, "—");
            enable(self.track, false);
            format!(
                "{}, value unconfirmed; refresh before adjusting",
                self.accessible_name
            )
        } else {
            self.accessible_name.clone()
        };
        if let Some(access) = access {
            let text = wide(&name);
            unsafe {
                let _ = access.SetHwndPropStr(
                    AccessibleHwnd(self.track),
                    OBJID_CLIENT as u32,
                    CHILDID_SELF,
                    PROPID_ACC_NAME,
                    AccessibleText(text.as_ptr()),
                );
                NotifyWinEvent(
                    EVENT_OBJECT_NAMECHANGE,
                    self.track,
                    OBJID_CLIENT,
                    CHILDID_SELF as i32,
                );
            }
        }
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
    Devices,
}

struct AdvancedUi {
    page: Page,
    nav_backdrop: HWND,
    nav: [HWND; 3],
    topology_frame: HWND,
    topology_display_label: HWND,
    topology_display: HWND,
    topology_mode_label: HWND,
    topology_mode: HWND,
    topology_source_label: HWND,
    topology_source: HWND,
    topology_preview: HWND,
    topology_pc_only: HWND,
    topology_external_only: HWND,
    topology_extend_all: HWND,
    topology_note: HWND,
    topology: Option<TopologyInventory>,
    topology_loading: bool,
    topology_invalidated: bool,
    layout_frame: HWND,
    profile_name_label: HWND,
    profile_name: HWND,
    profile_choice_label: HWND,
    profile_choice: HWND,
    profile_save: HWND,
    profile_restore: HWND,
    profile_remove: HWND,
    profile_note: HWND,
    hotkey_hint: HWND,
    hotkey_action_label: HWND,
    hotkey_action: HWND,
    hotkey_chord_label: HWND,
    hotkey_chord: HWND,
    hotkey_save: HWND,
    bindings: Option<HotkeyBindings>,
    profiles_busy: bool,
    profiles: Vec<LayoutProfile>,
    profiles_ready: bool,
    mode_frame: HWND,
    shortcut_frame: HWND,
    mode_display_label: HWND,
    mode_display: HWND,
    mode_read: HWND,
    mode_pick_label: HWND,
    mode_pick: HWND,
    mode_preview: HWND,
    make_primary: HWND,
    mode_note: HWND,
    modes: Option<(String, DisplayModes)>,
    modes_loading: bool,
    tiles: Vec<DisplayTile>,
    preset_frame: HWND,
    linked_frame: HWND,
    linked_note: HWND,
    preset_name_label: HWND,
    preset_name: HWND,
    preset_pick_label: HWND,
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
    ddc_display_label: HWND,
    ddc_display: HWND,
    ddc_read: HWND,
    ddc_input_label: HWND,
    ddc_input: HWND,
    ddc_color_label: HWND,
    ddc_color: HWND,
    ddc_input_set: HWND,
    ddc_color_set: HWND,
    ddc_note: HWND,
    ddc: Option<(String, DdcControls)>,
    ddc_busy: bool,
    hotkeys: Option<Hotkeys>,
}

impl AdvancedUi {
    fn new(hwnd: HWND, view: HWND) -> Result<Self, String> {
        let hotkey_note = "Loading keyboard shortcuts…";
        let result = Self {
            page: Page::Displays,
            nav_backdrop: child(hwnd, w!("STATIC"), "", SS_OWNERDRAW, 0, 0),
            nav: [
                button(hwnd, "Displays", TAB_DISPLAYS),
                button(hwnd, "Monitors", TAB_MONITORS),
                button(hwnd, "Devices", TAB_DEVICES),
            ],
            topology_frame: group(view, "Display connections"),
            topology_display_label: label(view, "Display"),
            topology_display: combo(view, TOPOLOGY_DISPLAY),
            topology_mode_label: label(view, "Use this display as"),
            topology_mode: combo(view, TOPOLOGY_MODE),
            topology_source_label: label(view, "Duplicate from"),
            topology_source: combo(view, TOPOLOGY_SOURCE),
            topology_preview: button(view, "Preview change", TOPOLOGY_PREVIEW),
            topology_pc_only: button(view, "PC only", TOPOLOGY_PC_ONLY),
            topology_external_only: button(view, "External only", TOPOLOGY_EXTERNAL_ONLY),
            topology_extend_all: button(view, "Extend all", TOPOLOGY_EXTEND_ALL),
            topology_note: label(view, "Refresh to read connected displays."),
            topology: None,
            topology_loading: false,
            topology_invalidated: false,
            layout_frame: group(view, "Saved arrangements"),
            profile_name_label: label(view, "Layout name"),
            profile_name: edit(view, PROFILE_NAME),
            profile_choice_label: label(view, "Saved arrangement"),
            profile_choice: combo(view, PROFILE_CHOICE),
            profile_save: button(view, "Save layout", PROFILE_SAVE),
            profile_restore: button(view, "Preview saved", PROFILE_RESTORE),
            profile_remove: button(view, "Remove", PROFILE_REMOVE),
            profile_note: label(
                view,
                "Saved arrangements restore display positions. Use Display connections to change topology.",
            ),
            hotkey_hint: label(view, hotkey_note),
            hotkey_action_label: label(view, "Shortcut action"),
            hotkey_action: combo(view, HOTKEY_ACTION),
            hotkey_chord_label: label(view, "Shortcut (blank disables)"),
            hotkey_chord: edit(view, HOTKEY_CHORD),
            hotkey_save: button(view, "Save shortcut", HOTKEY_SAVE),
            bindings: None,
            profiles_busy: false,
            profiles: Vec::new(),
            profiles_ready: false,
            mode_frame: group(view, "Display mode"),
            shortcut_frame: group(view, "Keyboard shortcuts"),
            mode_display_label: label(view, "Display"),
            mode_display: combo(view, MODE_DISPLAY),
            mode_read: button(view, "Read modes", MODE_READ),
            mode_pick_label: label(view, "Supported display mode"),
            mode_pick: combo(view, MODE_PICK),
            mode_preview: button(view, "Preview mode", MODE_PREVIEW),
            make_primary: button(view, "Make primary", MAKE_PRIMARY),
            mode_note: label(view, "Choose a display, then read modes from Windows."),
            modes: None,
            modes_loading: false,
            tiles: Vec::new(),
            preset_frame: group(view, "Monitor presets"),
            linked_frame: group(view, "All displays"),
            linked_note: label(
                view,
                "Adjust supported displays together. Hardware may round brightness levels.",
            ),
            preset_name_label: label(view, "Preset name"),
            preset_name: edit(view, PRESET_NAME),
            preset_pick_label: label(view, "Saved preset"),
            preset_pick: combo(view, PRESET_PICK),
            preset_save: button(view, "Save preset", PRESET_SAVE),
            preset_apply: button(view, "Apply preset", PRESET_APPLY),
            preset_remove: button(view, "Remove", PRESET_REMOVE),
            preset_note: label(
                view,
                "Presets save brightness, contrast, and monitor speaker levels.",
            ),
            dim_all: button(view, "&Dim all −10", DIM_ALL),
            brighten_all: button(view, "&Brighten all +10", BRIGHTEN_ALL),
            presets: vec![],
            presets_ready: false,
            preset_busy: false,
            ddc_frame: group(view, "Input & color"),
            ddc_display_label: label(view, "External monitor"),
            ddc_display: combo(view, DDC_DISPLAY),
            ddc_read: button(view, "Check monitor", DDC_READ),
            ddc_input_label: label(view, "Input source"),
            ddc_input: combo(view, DDC_INPUT),
            ddc_color_label: label(view, "Color preset"),
            ddc_color: combo(view, DDC_COLOR),
            ddc_input_set: button(view, "Switch input", DDC_INPUT_SET),
            ddc_color_set: button(view, "Set color", DDC_COLOR_SET),
            ddc_note: label(
                view,
                "Choose an external monitor. Only reported choices are offered.",
            ),
            ddc: None,
            ddc_busy: false,
            hotkeys: None,
        };
        reset_combo(
            result.topology_mode,
            &["Extend".into(), "Duplicate".into(), "Pause".into()],
            None,
        );
        reset_combo(
            result.hotkey_action,
            &hotkey_actions()
                .into_iter()
                .map(|(name, _)| name)
                .collect::<Vec<_>>(),
            Some(0),
        );
        unsafe {
            SetPropW(result.nav_backdrop, w!("KaijuNavBackdrop"), 1usize as _);
            SetWindowPos(
                result.nav_backdrop,
                HWND_BOTTOM,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
        if result.handles().iter().any(|h| h.is_null()) {
            return Err(last_error("Could not create advanced controls"));
        }
        for handle in [
            result.topology_frame,
            result.layout_frame,
            result.shortcut_frame,
            result.mode_frame,
            result.preset_frame,
            result.linked_frame,
            result.ddc_frame,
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
            self.topology_frame,
            self.topology_display_label,
            self.topology_display,
            self.topology_mode_label,
            self.topology_mode,
            self.topology_source_label,
            self.topology_source,
            self.topology_preview,
            self.topology_pc_only,
            self.topology_external_only,
            self.topology_extend_all,
            self.topology_note,
            self.layout_frame,
            self.shortcut_frame,
            self.profile_name_label,
            self.profile_name,
            self.profile_choice_label,
            self.profile_choice,
            self.profile_save,
            self.profile_restore,
            self.profile_remove,
            self.profile_note,
            self.hotkey_hint,
            self.hotkey_action_label,
            self.hotkey_action,
            self.hotkey_chord_label,
            self.hotkey_chord,
            self.hotkey_save,
            self.mode_frame,
            self.mode_display_label,
            self.mode_display,
            self.mode_read,
            self.mode_pick_label,
            self.mode_pick,
            self.mode_preview,
            self.make_primary,
            self.mode_note,
        ]
    }
    fn monitors(&self) -> Vec<HWND> {
        vec![
            self.preset_frame,
            self.linked_frame,
            self.linked_note,
            self.preset_name_label,
            self.preset_name,
            self.preset_pick_label,
            self.preset_pick,
            self.preset_save,
            self.preset_apply,
            self.preset_remove,
            self.preset_note,
            self.dim_all,
            self.brighten_all,
            self.ddc_frame,
            self.ddc_display_label,
            self.ddc_display,
            self.ddc_read,
            self.ddc_input_label,
            self.ddc_input,
            self.ddc_color_label,
            self.ddc_color,
            self.ddc_input_set,
            self.ddc_color_set,
            self.ddc_note,
        ]
    }
    fn handles(&self) -> Vec<HWND> {
        self.nav
            .into_iter()
            .chain([self.nav_backdrop])
            .chain(self.displays())
            .chain(self.monitors())
            .collect()
    }
}

// Battery levels are read-only; device selection is a local display preference.
// Native STATIC controls expose actual text and fresh percentages only.
struct DeviceCard {
    identity: String,
    taskbar_toggle: HWND,
    frame: HWND,
    detail: HWND,
    battery: HWND,
    bar: Option<HWND>,
}

impl DeviceCard {
    fn handles(&self) -> impl Iterator<Item = HWND> + '_ {
        [self.frame, self.detail, self.battery, self.taskbar_toggle]
            .into_iter()
            .chain(self.bar)
    }
}

struct DevicesUi {
    frame: HWND,
    refresh: HWND,
    summary: HWND,
    last_checked: HWND,
    note: HWND,
    widget_status: HWND,
    native_diagnostic: HWND,
    battery_diagnostic: HWND,
    window_diagnostic: HWND,
    taskbar_toggle: HWND,
    floating_toggle: HWND,
    tray_settings: HWND,
    retry_strip: HWND,
    selection_auto: HWND,
    selection_clear: HWND,
    selection_status: HWND,
    selection: Selection,
    cards: Vec<DeviceCard>,
    snapshot: PeripheralSnapshot,
    pending: Option<u64>,
    generation: u64,
    checked_at: Option<Instant>,
    polling: bool,
    refresh_gate: PeripheralRefreshGate,
    dirty: bool,
    rendered_fresh: bool,
}

impl DevicesUi {
    fn new(content: HWND) -> Result<Self, String> {
        let result = Self {
            frame: group(content, "Peripheral battery"),
            refresh: button(content, "Refresh devices", DEVICES_READ),
            summary: label(content, "No device check yet."),
            last_checked: label(content, "Last checked: never"),
            note: label(content, PERIPHERAL_SOURCE_NOTE),
            widget_status: label(content, "Taskbar battery: Off"),
            native_diagnostic: label(content, "Native icon: off"),
            battery_diagnostic: label(content, "Battery diagnostic: Off · auto · not read"),
            window_diagnostic: label(content, "Window refresh: no move or resize yet"),
            taskbar_toggle: button(content, "Show battery", DEVICES_TASKBAR),
            floating_toggle: button(content, "Float: Off", DEVICES_FLOAT),
            tray_settings: button(content, "Tray settings", DEVICES_TRAY_SETTINGS),
            retry_strip: button(content, "Retry strip", DEVICES_RETRY_STRIP),
            selection_auto: button(content, "Auto pick", DEVICES_AUTO),
            selection_clear: button(content, "Clear picks", DEVICES_CLEAR),
            selection_status: label(content, "Auto pick: lowest battery"),
            selection: Selection::default(),
            cards: Vec::new(),
            snapshot: PeripheralSnapshot::default(),
            pending: None,
            generation: 0,
            checked_at: None,
            polling: false,
            refresh_gate: PeripheralRefreshGate::default(),
            dirty: true,
            rendered_fresh: false,
        };
        if result.handles().any(|h| h.is_null()) {
            return Err(last_error("Could not create peripheral controls"));
        }
        unsafe {
            SetWindowPos(
                result.frame,
                HWND_BOTTOM,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
        mark_label(result.last_checked, false, true);
        mark_label(result.note, false, true);
        mark_label(result.widget_status, false, true);
        mark_label(result.native_diagnostic, false, true);
        mark_label(result.battery_diagnostic, false, true);
        mark_label(result.window_diagnostic, false, true);
        mark_label(result.selection_status, false, true);
        Ok(result)
    }
    fn handles(&self) -> impl Iterator<Item = HWND> + '_ {
        [
            self.frame,
            self.refresh,
            self.summary,
            self.last_checked,
            self.note,
            self.widget_status,
            self.native_diagnostic,
            self.battery_diagnostic,
            self.window_diagnostic,
            self.taskbar_toggle,
            self.floating_toggle,
            self.tray_settings,
            self.retry_strip,
            self.selection_auto,
            self.selection_clear,
            self.selection_status,
        ]
        .into_iter()
        .chain(self.cards.iter().flat_map(DeviceCard::handles))
    }
}

struct Dashboard {
    hwnd: HWND,
    view: HWND,
    // Controls are children of one logical canvas, clipped by the viewport.
    content: HWND,
    title: HWND,
    subtitle: HWND,
    refresh: HWND,
    status: HWND,
    status_details: HWND,
    status_bounds: RECT,
    empty: HWND,
    section: HWND,
    arrangement: HWND,
    map: DisplayMap,
    map_hint: HWND,
    map_primary: HWND,
    preview: HWND,
    reset_map: HWND,
    map_hint_text: String,
    map_accessibility: String,
    map_fresh: bool,
    map_error: Option<String>,
    preview_started: Option<Instant>,
    topology_preview_active: bool,
    topology_preview_verified: bool,
    // A topology operation can remove the monitor under this HWND.
    // Permit one short-lived recovery of an OS-minimized window, but never
    // override a user hide/minimize or extend the worker's safety deadline.
    topology_window_recovery_armed: bool,
    topology_user_cancelled: bool,
    layout_notice: Option<String>,
    layout_cancel_message: Option<&'static str>,
    first_label: HWND,
    second_label: HWND,
    first: HWND,
    second: HWND,
    swap: HWND,
    settings: HWND,
    keep: HWND,
    revert: HWND,
    worker: Worker,
    advanced: AdvancedUi,
    devices: DevicesUi,
    battery_preference: Option<Preference>,
    floating_preference: Option<Preference>,
    floating_load_failed: bool,
    #[cfg(test)]
    mock_floating_enabled: bool,
    selection_store: Option<SelectionStore>,
    preference_load_failed: bool,
    selection_load_failed: bool,
    #[cfg(test)]
    mock_battery_enabled: bool,
    #[cfg(test)]
    mock_startup_state: crate::startup::StartupState,
    taskbar_widget: Option<TaskbarWidget>,
    widget_creation_error: bool,
    widget_timer_running: bool,
    peripheral_freshness_timer_running: bool,
    widget_reading_fresh: bool,
    sidebar: bool,
    accessible: Option<IAccPropServices>,
    cards: Vec<MonitorCard>,
    dpi: u32,
    scroll: i32,
    wheel: WheelAccumulator,
    wheel_lines: u32,
    scroll_metrics: ScrollMetrics,
    last_thumb: Option<i32>,
    font: HFONT,
    heading_font: HFONT,
    section_font: HFONT,
    meta_font: HFONT,
    value_font: HFONT,
    chrome_font: HFONT,
    chrome_meta_font: HFONT,
    text_scale: u32,
    chrome_limit: u32,
    status_visible: bool,
    status_message: String,
    window_geometry: Option<(i32, i32, i32, i32)>,
    window_sizing: bool,
    window_moved: bool,
    window_minimized: bool,
    // One pending intent. A long-lived draft pauses the timer, not the intent.
    window_refresh_due: Option<Instant>,
    window_refresh_waiting: bool,
    window_refresh_running: bool,
    window_refresh_failed: bool,
    window_refresh_reads: Option<(Option<(String, String)>, Option<String>)>,
    window_refresh_peripheral: Option<u64>,
    // Preserve the same keyboard target if an automatic read temporarily
    // disables it. Never restore it over a new user-selected target.
    window_refresh_focus: Option<(HWND, HWND, Page)>,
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

pub fn run(start_hidden: bool) -> Result<(), String> {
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

        theme::refresh_from_system();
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
                hbrBackground: (COLOR_WINDOW as usize + 1) as HBRUSH,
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
        let dark = i32::from(theme::current().appearance == Appearance::Dark);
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
            dashboard.update_taskbar_widget();
            dashboard.sync_widget_timer();
            dashboard.resize_initial(true);
            dashboard.refresh_devices();
            if start_hidden {
                // Create the normal tray instance without activating the
                // dashboard. Explicitly opted-in battery widgets may poll.
                dashboard.sync_peripheral_polling();
            } else {
                dashboard.show();
            }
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
        let target = hwnd as usize;
        let worker = Worker::new(move || unsafe {
            PostMessageW(target as HWND, WORKER_READY, 0, 0);
        });
        let mut dashboard = Self::new_with_worker(hwnd, accessible, worker)?;
        match Preference::load_default() {
            Ok(pref) => dashboard.battery_preference = Some(pref),
            Err(e) => {
                dashboard.preference_load_failed = true;
                dashboard.set_status(&e);
            }
        }
        match Preference::load_floating_default() {
            Ok(pref) => dashboard.floating_preference = Some(pref),
            Err(_) => dashboard.floating_load_failed = true,
        }
        match SelectionStore::load_default() {
            Ok(store) => {
                dashboard.devices.selection = store.current().clone();
                dashboard.selection_store = Some(store);
            }
            Err(e) => {
                dashboard.selection_load_failed = true;
                dashboard.set_status(&e);
            }
        }
        dashboard.update_selection_controls();
        dashboard.ensure_taskbar_widget();
        Ok(dashboard)
    }

    fn new_with_worker(
        hwnd: HWND,
        accessible: Option<IAccPropServices>,
        worker: Worker,
    ) -> Result<Self, String> {
        let title = label(hwnd, "Kaiju’s Dashboard");
        let subtitle = label(
            hwnd,
            concat!("Finding displays  ·  v", env!("CARGO_PKG_VERSION")),
        );
        let refresh = button(hwnd, "&Refresh", REFRESH);
        let status = label(hwnd, "Ready");
        let status_details = button(hwnd, "Details…", STATUS_DETAILS);
        show_control(status_details, false);
        let view = child(
            hwnd,
            VIEW_CLASS,
            "",
            WS_CLIPCHILDREN | WS_VSCROLL,
            WS_EX_CONTROLPARENT,
            0,
        );
        // Parent translations scroll the whole native control tree atomically.
        // The outer viewport owns the scrollbar; only the inner canvas moves.
        let content = child(
            view,
            VIEW_CLASS,
            "",
            WS_CLIPCHILDREN,
            WS_EX_CONTROLPARENT,
            0,
        );
        if view.is_null() || content.is_null() {
            return Err(last_error("Could not create scrolling viewport"));
        }
        let arrangement = group(content, "Display arrangement");
        let map = DisplayMap::create(content);
        let map_hint = label(content, "");
        let map_primary = button(content, "Make primary", MAP_PRIMARY);
        let preview = button(content, "&Preview", PREVIEW);
        let reset_map = button(content, "Rese&t", RESET_MAP);
        let first_label = label(content, "First display");
        let second_label = label(content, "Second display");
        let first = combo(content, FIRST);
        let second = combo(content, SECOND);
        let swap = button(content, "&Swap", SWAP);
        let settings = button(content, "Display sett&ings", SETTINGS);
        let keep = button(content, "&Keep changes", KEEP);
        let revert = button(content, "Re&vert", REVERT);
        let section = label(content, "Monitor settings");
        let empty = label(content, "");
        if [
            view,
            content,
            title,
            subtitle,
            refresh,
            status,
            status_details,
            empty,
            section,
            arrangement,
            map.hwnd,
            map_hint,
            map_primary,
            preview,
            reset_map,
            first_label,
            second_label,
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
        let mut dashboard = Self {
            hwnd,
            view,
            content,
            title,
            subtitle,
            refresh,
            status,
            status_details,
            status_bounds: RECT::default(),
            empty,
            section,
            arrangement,
            map,
            map_hint,
            map_primary,
            preview,
            reset_map,
            map_hint_text: String::new(),
            map_accessibility: String::new(),
            map_fresh: false,
            map_error: None,
            preview_started: None,
            topology_preview_active: false,
            topology_preview_verified: false,
            topology_window_recovery_armed: false,
            topology_user_cancelled: false,
            layout_notice: None,
            layout_cancel_message: None,
            first_label,
            second_label,
            first,
            second,
            swap,
            settings,
            keep,
            revert,
            worker,
            advanced: AdvancedUi::new(hwnd, content)?,
            devices: DevicesUi::new(content)?,
            battery_preference: None,
            floating_preference: None,
            floating_load_failed: false,
            #[cfg(test)]
            mock_floating_enabled: false,
            selection_store: None,
            preference_load_failed: false,
            selection_load_failed: false,
            #[cfg(test)]
            mock_battery_enabled: false,
            #[cfg(test)]
            mock_startup_state: crate::startup::StartupState::Off,
            taskbar_widget: None,
            widget_creation_error: false,
            widget_timer_running: false,
            peripheral_freshness_timer_running: false,
            widget_reading_fresh: false,
            sidebar: false,
            accessible,
            cards: Vec::new(),
            dpi: unsafe { GetDpiForWindow(hwnd) }.max(96),
            scroll: 0,
            wheel: WheelAccumulator::default(),
            wheel_lines: system_wheel_lines(),
            scroll_metrics: ScrollMetrics::new(0, 0),
            last_thumb: None,
            font: null_mut(),
            heading_font: null_mut(),
            section_font: null_mut(),
            meta_font: null_mut(),
            value_font: null_mut(),
            chrome_font: null_mut(),
            chrome_meta_font: null_mut(),
            text_scale: 100,
            chrome_limit: 150,
            status_visible: false,
            status_message: String::new(),
            window_geometry: None,
            window_sizing: false,
            window_moved: false,
            window_minimized: false,
            window_refresh_due: None,
            window_refresh_waiting: false,
            window_refresh_running: false,
            window_refresh_failed: false,
            window_refresh_reads: None,
            window_refresh_peripheral: None,
            window_refresh_focus: None,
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
        dashboard.annotate(dashboard.status_details, "Read full dashboard status");
        dashboard.annotate(map_primary, "Make selected display primary; select a secondary display on the map, then preview and Keep changes");
        dashboard.annotate(first, "First display");
        dashboard.annotate(second, "Second display");
        unsafe {
            SetWindowSubclass(dashboard.map.hwnd, Some(focus_subclass), 1, hwnd as usize);
        }
        for (handle, name) in [
            (
                dashboard.advanced.topology_display,
                "Connected display, including paused displays",
            ),
            (
                dashboard.advanced.topology_pc_only,
                "PC screen only: use built-in displays",
            ),
            (
                dashboard.advanced.topology_external_only,
                "Second screen only: use external displays",
            ),
            (dashboard.advanced.topology_mode, "Display connection mode"),
            (
                dashboard.advanced.topology_source,
                "Active display to duplicate from",
            ),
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
        ] {
            dashboard.annotate(handle, name);
        }
        dashboard.annotate(dashboard.advanced.hotkey_action, "Shortcut action");
        dashboard.annotate(
            dashboard.advanced.hotkey_chord,
            "Keyboard shortcut, or blank to disable",
        );
        for h in [
            dashboard.subtitle,
            dashboard.status,
            dashboard.section,
            dashboard.empty,
        ] {
            mark_label(h, true, h != dashboard.section);
        }
        for h in [
            dashboard.map_hint,
            dashboard.advanced.topology_note,
            dashboard.advanced.mode_note,
            dashboard.advanced.profile_note,
            dashboard.advanced.hotkey_hint,
            dashboard.advanced.linked_note,
            dashboard.advanced.preset_note,
            dashboard.advanced.ddc_note,
        ] {
            mark_label(h, false, true);
        }
        dashboard.update_fonts();
        dashboard.update_navigation();
        dashboard.order_tab_controls();
        dashboard.switch_page(Page::Displays);
        dashboard.update_arrangement();
        Ok(dashboard)
    }

    fn px(&self, value: i32) -> i32 {
        dip_to_px(value, self.dpi)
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
            let mut base = metrics.lfMessageFont;
            // Retain the Windows message typeface and larger OS font sizes;
            // upgrade the tiny 9-pt default of the original beta.
            let native = base.lfHeight.abs();
            let min_body = self.px(dt::BODY.size).max(1);
            let pref = theme::text_scale_percent().clamp(100, 225);
            let body_h = native.max((min_body as i64 * i64::from(pref) / 100) as i32);
            self.text_scale = ((body_h as i64 * 100 / min_body as i64).clamp(100, 225)) as u32;
            base.lfHeight = -body_h;
            base.lfWeight = base.lfWeight.max(FW_NORMAL as i32);
            let font = CreateFontIndirectW(&base);
            let mut section = base;
            section.lfHeight = -self.v(dt::HEADING.size).max(body_h);
            section.lfWeight = FW_SEMIBOLD as i32;
            let section_font = CreateFontIndirectW(&section);
            let mut title = section;
            title.lfHeight = -self.chrome_px(dt::TITLE.size).max(1);
            let heading_font = CreateFontIndirectW(&title);
            let mut meta = base;
            meta.lfHeight = -self.v(dt::META.size).max(1);
            let meta_font = CreateFontIndirectW(&meta);
            let mut value = base;
            value.lfWeight = FW_SEMIBOLD as i32;
            let value_font = CreateFontIndirectW(&value);
            // Fixed window chrome remains compact at extreme accessibility
            // scale; scrollable fields, controls, and the preview warning scale fully.
            let mut chrome = base;
            chrome.lfHeight = -self.chrome_px(dt::BODY.size).max(1);
            let chrome_font = CreateFontIndirectW(&chrome);
            chrome.lfHeight = -self.chrome_px(dt::META.size).max(1);
            let chrome_meta_font = CreateFontIndirectW(&chrome);
            if [
                font,
                section_font,
                heading_font,
                meta_font,
                value_font,
                chrome_font,
                chrome_meta_font,
            ]
            .iter()
            .any(|h| h.is_null())
            {
                for h in [
                    font,
                    section_font,
                    heading_font,
                    meta_font,
                    value_font,
                    chrome_font,
                    chrome_meta_font,
                ] {
                    if !h.is_null() {
                        DeleteObject(h);
                    }
                }
                return;
            }
            SendMessageW(self.title, WM_SETFONT, heading_font as usize, 1);
            self.map.set_fonts(font, section_font);
            for h in [
                self.subtitle,
                self.section,
                self.map_hint,
                self.map_primary,
                self.preview,
                self.reset_map,
                self.refresh,
                self.status,
                self.empty,
                self.arrangement,
                self.first_label,
                self.second_label,
                self.first,
                self.second,
                self.swap,
                self.settings,
                self.keep,
                self.revert,
            ]
            .into_iter()
            .chain(self.advanced.handles())
            .chain(self.devices.handles())
            {
                SendMessageW(h, WM_SETFONT, font as usize, 1);
                if slider_design::is_trackbar(h) {
                    slider_design::update_dpi(h, self.dpi);
                }
                if is_combo(h) {
                    let height = self
                        .v(dt::CONTROL_MIN)
                        .max(self.v(dt::BODY.line) + self.px(dt::RELATED));
                    SendMessageW(
                        h,
                        CB_SETITEMHEIGHT,
                        usize::MAX,
                        (height - self.px(dt::MICRO)).max(self.v(dt::BODY.line)) as isize,
                    );
                    SendMessageW(h, CB_SETITEMHEIGHT, 0, height as isize);
                    RemovePropW(h, w!("KaijuComboHeight"));
                }
            }
            for h in [
                self.section,
                self.arrangement,
                self.advanced.topology_frame,
                self.advanced.layout_frame,
                self.advanced.shortcut_frame,
                self.advanced.mode_frame,
                self.advanced.linked_frame,
                self.advanced.preset_frame,
                self.advanced.ddc_frame,
                self.devices.frame,
            ] {
                SendMessageW(h, WM_SETFONT, section_font as usize, 1);
            }
            for h in [
                self.subtitle,
                self.status,
                self.map_hint,
                self.advanced.topology_note,
                self.advanced.mode_note,
                self.advanced.profile_note,
                self.advanced.hotkey_hint,
                self.advanced.linked_note,
                self.advanced.preset_note,
                self.advanced.ddc_note,
                self.devices.last_checked,
                self.devices.note,
                self.devices.widget_status,
                self.devices.native_diagnostic,
                self.devices.battery_diagnostic,
                self.devices.window_diagnostic,
                self.devices.selection_status,
            ] {
                SendMessageW(h, WM_SETFONT, meta_font as usize, 1);
            }
            for h in self
                .advanced
                .nav
                .into_iter()
                .chain([self.refresh, self.status_details])
            {
                SendMessageW(h, WM_SETFONT, chrome_font as usize, 1);
            }
            for h in [self.subtitle, self.status] {
                SendMessageW(h, WM_SETFONT, chrome_meta_font as usize, 1);
            }
            for card in &self.devices.cards {
                SendMessageW(card.frame, WM_SETFONT, section_font as usize, 1);
                SendMessageW(card.detail, WM_SETFONT, meta_font as usize, 1);
                SendMessageW(card.battery, WM_SETFONT, value_font as usize, 1);
            }
            for card in &self.cards {
                SendMessageW(card.frame, WM_SETFONT, section_font as usize, 1);
                if let Some(h) = card.details {
                    SendMessageW(h, WM_SETFONT, meta_font as usize, 1);
                }
                for slider in &card.sliders {
                    slider_design::update_dpi(slider.track, self.dpi);
                    SendMessageW(slider.label, WM_SETFONT, font as usize, 1);
                    SendMessageW(slider.value, WM_SETFONT, value_font as usize, 1);
                }
            }
            for h in [
                self.font,
                self.heading_font,
                self.section_font,
                self.meta_font,
                self.value_font,
                self.chrome_font,
                self.chrome_meta_font,
            ] {
                if !h.is_null() {
                    DeleteObject(h);
                }
            }
            self.font = font;
            self.heading_font = heading_font;
            self.section_font = section_font;
            self.meta_font = meta_font;
            self.value_font = value_font;
            self.chrome_font = chrome_font;
            self.chrome_meta_font = chrome_meta_font;
        }
    }
    fn chrome_px(&self, dip: i32) -> i32 {
        (i64::from(self.px(dip)) * i64::from(self.text_scale.min(self.chrome_limit)) / 100) as i32
    }
    fn v(&self, dip: i32) -> i32 {
        let px = i64::from(self.px(dip));
        ((px * i64::from(self.text_scale) + 50) / 100)
            .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
    }

    fn repaint_theme(&self) {
        let p = theme::current();
        let dark = i32::from(p.appearance == Appearance::Dark);
        unsafe {
            let _ = DwmSetWindowAttribute(
                self.hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
                (&dark as *const i32).cast(),
                size_of::<i32>() as u32,
            );
            RedrawWindow(
                self.hwnd,
                null(),
                null_mut(),
                RDW_INVALIDATE | RDW_ERASE | RDW_FRAME | RDW_ALLCHILDREN,
            );
        }
        self.map.theme_changed();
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
        self.observe_window_geometry();
        self.ensure_taskbar_widget();
        self.schedule_display_refresh();
        if self.advanced.page == Page::Devices {
            self.devices.dirty |= self.devices.rendered_fresh != self.peripheral_reading_fresh();
            if self.devices.dirty {
                self.rebuild_device_cards_preserving_focus();
            }
        }
        self.sync_widget_timer();
        self.sync_peripheral_polling();
    }

    fn set_status(&mut self, text: &str) {
        if self.status_message == text {
            return;
        }
        self.status_message = text.replace('\0', "�");
        self.status_visible = !self.status_message.is_empty();
        // A worker notice changes only the fixed footer, never the canvas.
        let mut layout = PositionBatch::new(self.hwnd);
        self.layout_status_footer(&mut layout);
        layout.apply();
        unsafe {
            NotifyWinEvent(
                EVENT_OBJECT_NAMECHANGE,
                self.status,
                OBJID_CLIENT,
                CHILDID_SELF as i32,
            );
        }
    }

    fn status_text_fits(&self, caption: &str, w: i32, h: i32) -> bool {
        if w <= 0 || h <= 0 {
            return false;
        }
        let measured = self.text_size(self.status, caption, Some(w));
        measured.cx <= w && measured.cy <= h
    }

    fn status_preview(&self, full: &str, width: i32, height: i32) -> String {
        // Paths and identifiers can be longer than a line. Retain full text
        // separately and slice the measured preview only at char boundaries.
        let mut ends: Vec<_> = full
            .char_indices()
            .take(256)
            .map(|(index, _)| index)
            .collect();
        if ends.len() < 256 {
            ends.push(full.len());
        }
        let mut lo = 0;
        let mut hi = ends.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let candidate = format!("{}…", full[..ends[mid]].trim_end());
            if self.status_text_fits(&candidate, width, height) {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let end = lo
            .checked_sub(1)
            .and_then(|i| ends.get(i).copied())
            .unwrap_or(0);
        let prefix = full[..end].trim_end();
        let prefix = prefix
            .rsplit_once(char::is_whitespace)
            .map(|(head, _)| head.trim_end())
            .filter(|head| head.chars().count() >= 12)
            .unwrap_or(prefix);
        let candidate = format!("{prefix}…");
        if self.status_text_fits(&candidate, width, height) {
            candidate
        } else {
            String::new()
        }
    }

    fn layout_status_footer(&self, layout: &mut PositionBatch) {
        let r = self.status_bounds;
        let w = (r.right - r.left).max(0);
        let h = (r.bottom - r.top).max(0);
        let full = if self.status_visible {
            self.status_message.as_str()
        } else {
            "Ready"
        };
        if w == 0 || h == 0 {
            set_text(self.status, full);
            return;
        }
        let overflow = !self.status_text_fits(full, w, h);
        let detail_w = self.button_width(self.status_details, self.px(80)).min(w);
        let status_w = if overflow {
            (w - detail_w - self.px(dt::RELATED)).max(0)
        } else {
            w
        };
        let caption = if overflow {
            self.status_preview(full, status_w, h)
        } else {
            full.to_owned()
        };
        set_text(self.status, &caption);
        if overflow {
            self.annotate(self.status, full);
        } else {
            self.clear_annotation(self.status);
        }
        layout.place(self.status, r.left, r.top, status_w, h);
        layout.place(self.status_details, r.right - detail_w, r.top, detail_w, h);
        if !overflow && unsafe { GetFocus() } == self.status_details {
            let target = match self.advanced.page {
                Page::Displays => self.advanced.nav[0],
                Page::Monitors => self.advanced.nav[1],
                Page::Devices => self.advanced.nav[2],
            };
            let target = if unsafe { IsWindowEnabled(target) } != 0 {
                target
            } else {
                self.revert
            };
            if unsafe { IsWindowVisible(target) != 0 && IsWindowEnabled(target) != 0 } {
                unsafe {
                    SetFocus(target);
                }
            }
        }
        enable(
            self.status_details,
            overflow && self.layout_state == LayoutState::Idle,
        );
        show_control(self.status_details, overflow);
    }

    fn show_status_details(&self) {
        if self.layout_state != LayoutState::Idle
            || !self.status_visible
            || unsafe { IsWindowVisible(self.status_details) } == 0
        {
            return;
        }
        let text = wide(&self.status_message);
        unsafe {
            MessageBoxW(
                self.hwnd,
                text.as_ptr(),
                w!("Dashboard status details"),
                MB_OK | MB_ICONINFORMATION,
            );
            // Deal with delayed worker/topology messages from the modal pump.
            PostMessageW(self.hwnd, WORKER_READY, 0, 0);
            if !RemovePropW(self.hwnd, w!("KaijuTopologyChanged")).is_null() {
                PostMessageW(self.hwnd, WM_DISPLAYCHANGE, 0, 0);
            }
        }
    }

    fn read_window_geometry(&self) -> Option<(i32, i32, i32, i32)> {
        let mut rect = RECT::default();
        unsafe {
            (GetWindowRect(self.hwnd, &mut rect) != 0).then_some((
                rect.left,
                rect.top,
                rect.right,
                rect.bottom,
            ))
        }
    }

    fn set_window_refresh_status(&self, reason: &str) {
        set_text(
            self.devices.window_diagnostic,
            &format!("Window refresh: {reason}"),
        );
    }

    fn cancel_window_refresh(&mut self) {
        self.window_refresh_due = None;
        self.window_refresh_waiting = false;
        unsafe {
            KillTimer(self.hwnd, WINDOW_SETTLE_TIMER);
        }
    }

    fn cancel_hidden_window_refresh(&mut self) {
        if self.window_refresh_due.is_some() {
            self.set_window_refresh_status("skipped · window hidden or minimized");
        }
        self.cancel_window_refresh();
        self.window_refresh_focus = None;
    }

    fn window_refresh_visible(&self) -> bool {
        unsafe { IsWindowVisible(self.hwnd) != 0 && IsIconic(self.hwnd) == 0 }
    }

    fn queue_window_refresh(&mut self) {
        self.window_refresh_due =
            Some(Instant::now() + std::time::Duration::from_millis(u64::from(WINDOW_SETTLE_MS)));
        self.window_refresh_waiting = false;
        self.set_window_refresh_status("requested · waiting for window to settle");
        unsafe {
            SetTimer(self.hwnd, WINDOW_SETTLE_TIMER, WINDOW_SETTLE_MS, None);
        }
    }

    fn observe_window_geometry(&mut self) {
        if !self.window_refresh_visible() {
            return;
        }
        let Some(geometry) = self.read_window_geometry() else {
            return;
        };
        let was_minimized = std::mem::take(&mut self.window_minimized);
        let changed = self
            .window_geometry
            .replace(geometry)
            .is_some_and(|old| old != geometry)
            || was_minimized;
        if !changed {
            return;
        }
        if self.window_sizing {
            self.window_moved = true;
        } else {
            self.queue_window_refresh();
        }
    }

    fn begin_window_move(&mut self) {
        self.window_sizing = true;
        self.window_moved = self.window_refresh_due.is_some();
        self.window_geometry = self.read_window_geometry();
        self.cancel_window_refresh();
    }

    fn end_window_move(&mut self) {
        self.observe_window_geometry();
        self.window_sizing = false;
        if std::mem::take(&mut self.window_moved) && self.window_refresh_visible() {
            self.queue_window_refresh();
        }
    }

    // A genuine staged choice or pending hardware operation must survive
    // a window move. Reading the present mode/DDC alone is not a draft.
    fn window_refresh_block(&self) -> Option<(&'static str, bool)> {
        let a = &self.advanced;
        if self.layout_state != LayoutState::Idle {
            return Some(("preview in progress", false));
        }
        if a.page == Page::Devices {
            return self
                .devices
                .pending
                .is_some()
                .then_some(("battery read in progress", false));
        }
        if self.refreshing
            || self.window_refresh_running
            || a.profiles_busy
            || a.ddc_busy
            || a.preset_busy
            || a.modes_loading
            || a.topology_loading
            || self
                .cards
                .iter()
                .flat_map(|card| &card.sliders)
                .any(|s| s.pending.is_some())
        {
            return Some(("display settings read or write in progress", false));
        }
        if self.map.dragging() || unsafe { !GetCapture().is_null() } {
            return Some(("pointer interaction in progress", true));
        }
        if self.map.dirty() {
            return Some(("staged arrangement", false));
        }
        let topology_draft = self
            .selected_topology_action()
            .is_some_and(|action| self.topology_can_change(&action))
            || (combo_index(a.topology_mode) == Some(1)
                && combo_index(a.topology_source).is_none()
                && !self.topology_sources().is_empty());
        let mode_draft = a.modes.as_ref().is_some_and(|(_, modes)| {
            combo_index(a.mode_pick)
                .and_then(|i| modes.available.get(i))
                .is_some_and(|mode| *mode != modes.current)
        });
        let ddc_draft = a.ddc.as_ref().is_some_and(|(_, controls)| {
            let changed = |combo, selection: &crate::ddc_controls::Selection| {
                combo_index(combo)
                    .and_then(|i| selection.choices.get(i))
                    .is_some_and(|choice| Some(choice.value) != selection.current)
            };
            changed(a.ddc_input, &controls.input) || changed(a.ddc_color, &controls.color)
        });
        if topology_draft || mode_draft || ddc_draft {
            return Some(("unapplied display setting", false));
        }
        if [
            self.first,
            self.second,
            a.topology_display,
            a.topology_mode,
            a.topology_source,
            a.profile_choice,
            a.hotkey_action,
            a.mode_display,
            a.mode_pick,
            a.preset_pick,
            a.ddc_display,
            a.ddc_input,
            a.ddc_color,
        ]
        .into_iter()
        .any(|h| unsafe { SendMessageW(h, CB_GETDROPPEDSTATE, 0, 0) != 0 })
        {
            return Some(("selection menu open", true));
        }
        None
    }

    fn resume_window_refresh(&mut self) {
        // Worker completion, selection changes and map reset can resolve a
        // deferred intent. No repeating timer is left running for a long-lived
        // staged edit (or a blocked worker).
        if self.window_refresh_waiting
            && self.window_refresh_due.is_some()
            && !self.window_sizing
            && self.window_refresh_visible()
            && self.window_refresh_block().is_none()
        {
            self.queue_window_refresh();
        }
    }

    fn window_refresh_tick(&mut self) {
        let Some(due) = self.window_refresh_due else {
            unsafe {
                KillTimer(self.hwnd, WINDOW_SETTLE_TIMER);
            }
            return;
        };
        if self.window_sizing || !self.window_refresh_visible() {
            self.cancel_hidden_window_refresh();
            return;
        }
        if Instant::now() < due {
            return; // old queued WM_TIMER after resetting the timer
        }
        if self.advanced.page != Page::Devices && self.suppress_auto_refresh {
            self.cancel_window_refresh();
            self.set_window_refresh_status("skipped · manual display refresh required");
            return;
        }
        if let Some((reason, retry)) = self.window_refresh_block() {
            self.set_window_refresh_status(&format!("deferred · {reason}"));
            self.window_refresh_waiting = true;
            if retry {
                self.window_refresh_due = Some(
                    Instant::now()
                        + std::time::Duration::from_millis(u64::from(WINDOW_SETTLE_RETRY_MS)),
                );
                unsafe {
                    SetTimer(self.hwnd, WINDOW_SETTLE_TIMER, WINDOW_SETTLE_RETRY_MS, None);
                }
            } else {
                unsafe {
                    KillTimer(self.hwnd, WINDOW_SETTLE_TIMER);
                }
            }
            return;
        }
        self.cancel_window_refresh();
        self.sync_widget_timer();
        if self.advanced.page == Page::Devices {
            self.request_peripherals();
            self.window_refresh_peripheral = self.devices.pending;
            self.set_window_refresh_status(if self.window_refresh_peripheral.is_some() {
                "reading batteries"
            } else {
                "skipped · battery scan unavailable"
            });
        } else {
            let page = self.advanced.page;
            let focus = unsafe { GetFocus() };
            let preserve = !focus.is_null() && unsafe { IsChild(self.hwnd, focus) != 0 };
            // A previously loaded present-mode or DDC read must not block
            // refresh forever. Re-read only the same physical identity after
            // the global inventory has been validated; never reuse capabilities.
            let mode = self.advanced.modes.as_ref().and_then(|(device, _)| {
                self.selected_mode_target()
                    .filter(|m| m.device_name == *device)
                    .map(|m| (m.id.clone(), m.device_name.clone()))
            });
            let ddc = self.advanced.ddc.as_ref().and_then(|(id, _)| {
                self.selected_ddc_target()
                    .filter(|m| m.id == *id)
                    .map(|m| m.id.clone())
            });
            self.window_refresh_reads = Some((mode, ddc));
            self.window_refresh_running = true;
            self.window_refresh_failed = false;
            self.set_window_refresh_status("reading display settings");
            self.refresh_devices();
            if preserve && self.refreshing {
                self.window_refresh_focus = Some((focus, unsafe { GetFocus() }, page));
            }
        }
    }

    fn finish_window_refresh(&mut self) {
        if !self.window_refresh_running || self.refreshing {
            return;
        }
        if let Some((mode, ddc)) = self.window_refresh_reads.take() {
            if self.display_dirty || self.layout_state != LayoutState::Idle {
                self.window_refresh_failed = true;
            } else if self.window_refresh_visible() {
                if let Some((id, device)) = mode
                    && self.map_fresh
                    && self
                        .selected_mode_target()
                        .is_some_and(|m| m.id == id && m.device_name == device)
                {
                    self.advanced.modes_loading = true;
                    set_text(
                        self.advanced.mode_note,
                        "Refreshing supported display modes…",
                    );
                    self.worker.submit(Command::ReadModes {
                        expected: self.advanced.tiles.clone(),
                        device_name: device,
                    });
                }
                if let Some(id) = ddc
                    && self
                        .selected_ddc_target()
                        .is_some_and(|m| m.id == id && m.connection != "Built-in")
                {
                    self.advanced.ddc_busy = true;
                    set_text(self.advanced.ddc_note, "Refreshing monitor controls…");
                    self.worker.submit(Command::ReadDdc { id });
                }
                self.update_arrangement();
            }
        }
        if self.advanced.modes_loading || self.advanced.ddc_busy {
            return;
        }
        self.window_refresh_running = false;
        self.set_window_refresh_status(if self.window_refresh_failed {
            "completed · some display reads unavailable"
        } else {
            "completed · display settings"
        });
    }

    fn restore_window_refresh_focus(&mut self) {
        if self.refreshing || self.window_refresh_running {
            return;
        }
        let Some((original, fallback, page)) = self.window_refresh_focus.take() else {
            return;
        };
        unsafe {
            if self.advanced.page == page
                && self.window_refresh_visible()
                && GetActiveWindow() == self.hwnd
                && (GetFocus() == fallback || (GetFocus() == self.refresh && fallback == self.hwnd))
                && IsChild(self.hwnd, original) != 0
                && IsWindowVisible(original) != 0
                && IsWindowEnabled(original) != 0
            {
                SetFocus(original);
            }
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
        if self.window_refresh_due.is_some() {
            self.set_window_refresh_status("requested · combined with display refresh");
            self.window_refresh_running = true;
            self.window_refresh_failed = false;
        }
        self.cancel_window_refresh();
        self.suppress_auto_refresh = false;
        self.refreshing = true;
        self.advanced.modes = None;
        self.advanced.ddc = None;
        reset_combo(self.advanced.mode_pick, &[], None);
        reset_combo(self.advanced.ddc_input, &[], None);
        reset_combo(self.advanced.ddc_color, &[], None);
        self.map_fresh = false;
        self.advanced.topology_invalidated = false;
        self.advanced.topology_loading = true;
        set_text(self.advanced.topology_note, "Reading display connections…");
        self.map_error = None;
        self.display_dirty = false;
        unsafe { KillTimer(self.hwnd, DISPLAY_REFRESH_TIMER) };
        if self.cards.is_empty() {
            set_text(self.empty, "Finding displays…");
        }
        self.update_arrangement();
        // A failed setting change must remain readable during the automatic
        // post-preview inventory refresh, rather than disappearing at once.
        if self.layout_notice.is_none() {
            self.set_status("Refreshing…");
        }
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
        self.update_monitors_scoped(monitors, |_, _| true);
    }

    fn update_monitors_scoped(
        &mut self,
        monitors: Vec<Monitor>,
        fresh: impl Fn(&str, Setting) -> bool,
    ) {
        let stale_header = read_control_caption(self.section) != "Monitor settings";
        set_text(self.section, "Monitor settings");
        set_text(
            self.subtitle,
            &format!(
                "{} connected displays  ·  v{}",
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
                    if let Some(value) = value
                        && fresh(&monitor.id, slider.setting)
                    {
                        let was_unconfirmed = slider.unconfirmed;
                        slider.confirmed = value;
                        slider.mark_unconfirmed(false, self.accessible.as_ref());
                        if slider.pending.is_none() {
                            let current =
                                unsafe { SendMessageW(slider.track, TBM_GETPOS, 0, 0) } as u8;
                            if current != value || was_unconfirmed {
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
                self.set_status(&self.layout_notice.clone().unwrap_or_default());
            }
            self.schedule_display_refresh();
            if stale_header && self.advanced.page == Page::Monitors {
                self.reflow();
            }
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
        let retained_unknown: Vec<_> = old_cards
            .iter()
            .flat_map(|card| {
                card.sliders
                    .iter()
                    .filter(|slider| slider.unconfirmed)
                    .map(|slider| (card.monitor.id.clone(), slider.setting))
            })
            .filter(|(id, setting)| !fresh(id, *setting))
            .collect();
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
            let frame = group(self.content, &name);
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
                (!descriptions.is_empty()).then(|| label(self.content, &descriptions.join(" · ")));
            unsafe {
                // A decorative frame is behind controls, not part of tab order.
                SendMessageW(frame, WM_SETFONT, self.section_font as usize, 1);
                // Rebuilt monitor controls follow the permanent display map in tab order.
                if let Some(handle) = details {
                    mark_label(handle, false, true);
                    SendMessageW(handle, WM_SETFONT, self.meta_font as usize, 1);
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
                    self.content,
                    if setting == Setting::Volume {
                        "Speaker level"
                    } else if setting == Setting::Brightness {
                        "Brightness"
                    } else {
                        "Contrast"
                    },
                );
                let track = child(
                    self.content,
                    TRACKBAR_CLASSW,
                    "",
                    WS_TABSTOP | TBS_NOTICKS | TBS_FIXEDLENGTH,
                    0,
                    0,
                );
                let value = child(self.content, w!("STATIC"), "", SS_RIGHT, 0, 0);
                let accessible_name = format!(
                    "{}, {name}",
                    if setting == Setting::Volume {
                        "Monitor speaker level".to_owned()
                    } else {
                        setting.to_string()
                    }
                );
                let mut slider = Slider {
                    setting,
                    label,
                    track,
                    value,
                    confirmed: percent,
                    pending: None,
                    unconfirmed: false,
                    accessible_name,
                };
                unsafe {
                    SendMessageW(label, WM_SETFONT, self.font as usize, 1);
                    SendMessageW(value, WM_SETFONT, self.value_font as usize, 1);
                    slider_design::configure(track, percent, self.dpi);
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
                self.annotate(track, &slider.accessible_name);
                if focused_slider
                    .as_ref()
                    .is_some_and(|(id, remembered)| id == &monitor.id && *remembered == setting)
                {
                    refocus = track;
                }
                slider.show_value(percent);
                if retained_unknown
                    .iter()
                    .any(|(id, old_setting)| id == &monitor.id && *old_setting == setting)
                {
                    slider.mark_unconfirmed(true, self.accessible.as_ref());
                }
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
        self.order_tab_controls();
        set_text(self.empty, "No displays detected");
        self.refreshing = false;
        self.update_arrangement();
        if self.layout_state == LayoutState::Idle {
            self.set_status(&self.layout_notice.clone().unwrap_or_default());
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
                        && !slider.unconfirmed
                        && !self.refreshing
                        && !self.display_dirty
                        && !self.advanced.preset_busy
                        && !self.advanced.ddc_busy) as i32,
                );
            }
            for control in [self.first, self.second, self.swap] {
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
            for control in [self.keep, self.revert] {
                EnableWindow(
                    control,
                    (self.layout_state == LayoutState::Previewing
                        && (control != self.keep || self.preview_verified()))
                        as i32,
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
            EnableWindow(self.map_primary, self.map_primary_target().is_some() as i32);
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
        let base = self.map.note();
        let description = self.map.accessibility_description();
        if self.map_accessibility != description {
            self.map_accessibility = description;
            self.annotate(self.map.hwnd, &self.map_accessibility);
            unsafe {
                NotifyWinEvent(
                    EVENT_OBJECT_NAMECHANGE,
                    self.map.hwnd,
                    OBJID_CLIENT,
                    CHILDID_SELF as i32,
                );
            }
        }

        let note = if let Some(deadline) = self
            .preview_started
            .filter(|_| self.layout_state == LayoutState::Previewing)
        {
            let d = deadline.saturating_duration_since(Instant::now());
            let remaining = d.as_secs() + u64::from(d.subsec_nanos() > 0);
            format!("Preview — reverts in {remaining}s. {base}")
        } else {
            base
        };
        if self.map_hint_text != note {
            self.map_hint_text = note;
            set_text(self.map_hint, &self.map_hint_text);
        }
    }

    // Neither the mode dropdown nor a reused DISPLAY name determines this
    // action. Only a real selection from the current verified map qualifies.
    fn map_primary_target(&self) -> Option<&DisplayTile> {
        if self.advanced.page != Page::Displays
            || self.layout_state != LayoutState::Idle
            || !self.map_fresh
            || self.refreshing
            || self.display_dirty
            || self.map.dirty()
            || self.map.dragging()
            || self.advanced.ddc_busy
            || self.advanced.preset_busy
            || self.advanced.modes_loading
        {
            return None;
        }
        let selected = self.map.selected_device()?;
        let mut matches = self
            .advanced
            .tiles
            .iter()
            .filter(|tile| tile.device_name.eq_ignore_ascii_case(&selected));
        let tile = matches.next()?;
        if tile.primary || matches.next().is_some() {
            return None;
        }
        // Verify that the selected physical identity also exists in the
        // current monitor control inventory, not merely a stale alias.
        let monitor = self
            .cards
            .iter()
            .find(|card| card.monitor.device_name.eq_ignore_ascii_case(&selected))?;
        self.matching_tile(&monitor.monitor)
            .filter(|matched| *matched == tile)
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
                if slider.unconfirmed {
                    return;
                }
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
        let (events, more) = self.worker.take_events(16);
        for event in events {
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
                            if self.window_refresh_running {
                                self.window_refresh_failed = true;
                            }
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
                        // A command rejected by the worker's pre-write trial
                        // guard or invalid-input check cannot have touched the
                        // hardware. All actual driver failures are ambiguous:
                        // even a failed write can leave the target changed.
                        let uncertain = result.as_ref().err().is_some_and(|error| {
                            !matches!(
                                error.as_str(),
                                "Finish the display arrangement before changing monitor controls."
                                    | "Choose a value from 0 to 100."
                            )
                        });
                        slider.mark_unconfirmed(uncertain, self.accessible.as_ref());
                        if !uncertain && (slider.confirmed != percent || result.is_err()) {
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
                } => {
                    if self.window_refresh_running && result.is_err() {
                        self.window_refresh_failed = true;
                    }
                    self.modes_result(device_name, result);
                }
                Event::LayoutProfiles(result) => self.profiles_result(result),
                Event::Presets(result) => self.presets_result(result),
                Event::PresetFinished(result) => {
                    self.advanced.preset_busy = false;
                    self.schedule_display_refresh();
                    set_text(self.advanced.preset_note, &result.unwrap_or_else(|e| e));
                    self.update_arrangement();
                }
                Event::LinkedBrightness(result) => self.linked_brightness_result(result),
                Event::Peripherals { generation, result } => {
                    self.peripherals_result(generation, result)
                }
                Event::Ddc { id, result } => {
                    if self.window_refresh_running && result.is_err() {
                        self.window_refresh_failed = true;
                    }
                    self.ddc_result(id, result);
                }
                Event::DdcChanged {
                    id,
                    control,
                    result,
                    readback,
                } => self.ddc_changed(id, control, result, readback),
                Event::Notice(result) => {
                    self.advanced.profiles_busy = false;
                    self.set_status(&result.unwrap_or_else(|e| e));
                    self.update_advanced_controls();
                }
                Event::Topology(result) => {
                    if self.window_refresh_running && result.is_err() {
                        self.window_refresh_failed = true;
                    }
                    if self.advanced.topology_invalidated {
                        self.advanced.topology_loading = false;
                    } else {
                        self.topology_result(result);
                    }
                }
                Event::TopologyPending { deadline, result } => {
                    self.topology_preview_active = true;
                    self.topology_preview_verified = result.is_ok();
                    self.layout_notice = result
                        .as_ref()
                        .err()
                        .map(|error| error.trim_end_matches(" Rollback is pending.").to_owned());
                    self.topology_result(result);
                    self.enter_preview(deadline);
                }
                Event::LayoutPending { deadline } => {
                    self.topology_preview_active = false;
                    self.topology_preview_verified = false;
                    self.enter_preview(deadline);
                }
                Event::LayoutFinished(result) => {
                    let restore_focus =
                        [self.keep, self.revert, self.hwnd].contains(&unsafe { GetFocus() });
                    unsafe {
                        KillTimer(self.hwnd, PREVIEW_TIMER);
                    }
                    self.preview_started = None;
                    let topology_trial = self.topology_preview_active;
                    if topology_trial {
                        self.reanchor_topology_widget();
                    }
                    self.topology_preview_active = false;
                    self.topology_preview_verified = false;
                    self.topology_window_recovery_armed = false;
                    self.topology_user_cancelled = false;
                    let cancel_message = self.layout_cancel_message.take();
                    let verification_notice = self.layout_notice.take();
                    let outcome = result
                        .as_ref()
                        .err()
                        .cloned()
                        .or_else(|| cancel_message.map(str::to_owned));
                    self.layout_notice = match (verification_notice, outcome) {
                        (Some(reason), Some(outcome)) => Some(format!("{reason} {outcome}")),
                        (Some(reason), None) => {
                            Some(format!("{reason} Previous display setup restored."))
                        }
                        (None, outcome) => outcome,
                    };
                    self.advanced.topology = None;
                    self.advanced.topology_invalidated = false;
                    self.advanced.topology_loading = false;
                    set_text(
                        self.advanced.topology_note,
                        "Refresh to read current display connections.",
                    );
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
                    self.set_status(&self.layout_notice.clone().unwrap_or_default());
                    self.reflow();
                    if restore_focus {
                        unsafe {
                            SetFocus(if topology_trial {
                                self.advanced.nav[0]
                            } else {
                                self.map.hwnd
                            });
                        }
                    }
                    self.schedule_display_refresh();
                }
                Event::Error(error) => {
                    if self.window_refresh_running {
                        self.window_refresh_failed = true;
                    }
                    // Event::Error is the monitor inventory read failing.
                    // Keep the previous visual snapshot for context, but
                    // never make its stale controls editable. A persistent
                    // failure must not cause an automatic refresh loop.
                    self.refreshing = false;
                    self.advanced.topology_loading = false;
                    self.display_dirty = true;
                    self.map_fresh = false;
                    self.suppress_auto_refresh = true;
                    self.advanced.modes = None;
                    self.advanced.ddc = None;
                    self.map_error = Some(format!(
                        "Monitor inventory unavailable: {error}. Refresh explicitly when ready."
                    ));
                    unsafe {
                        KillTimer(self.hwnd, DISPLAY_REFRESH_TIMER);
                    }
                    reset_combo(self.advanced.mode_pick, &[], None);
                    reset_combo(self.advanced.ddc_input, &[], None);
                    reset_combo(self.advanced.ddc_color, &[], None);
                    set_text(self.section, "Monitor settings · Out of date");
                    set_text(
                        self.empty,
                        "Monitor inventory unavailable. Refresh to try again.",
                    );
                    set_text(
                        self.advanced.mode_note,
                        "Monitor inventory unavailable. Refresh first.",
                    );
                    set_text(
                        self.advanced.ddc_note,
                        "Monitor inventory unavailable. Refresh first.",
                    );
                    self.update_arrangement();
                    if self.layout_state == LayoutState::Idle {
                        self.set_status("Monitor read failed. Refresh before making changes.");
                    }
                    self.reflow();
                }
            }
        }
        self.finish_window_refresh();
        self.restore_window_refresh_focus();
        self.resume_window_refresh();
        if more {
            unsafe {
                PostMessageW(self.hwnd, WORKER_READY, 0, 0);
            }
        }
    }

    fn command(&mut self, wparam: WPARAM) {
        let id = wparam as u16;
        let notification = (wparam >> 16) as u16;
        if id == TRAY_BATTERY_TOGGLE as u16 && notification == BN_CLICKED as u16 {
            self.toggle_peripheral_tray();
            return;
        }
        if id == TRAY_FLOAT_TOGGLE as u16 && notification == BN_CLICKED as u16 {
            self.toggle_floating_strip();
            return;
        }
        if id == TRAY_ICON_SETTINGS as u16 && notification == BN_CLICKED as u16 {
            self.open_tray_settings();
            return;
        }
        if id == TRAY_RETRY_STRIP as u16 && notification == BN_CLICKED as u16 {
            self.retry_battery_strip();
            return;
        }
        if id == TRAY_STARTUP_TOGGLE as u16 && notification == BN_CLICKED as u16 {
            self.toggle_startup();
            return;
        }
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
            STATUS_DETAILS => self.show_status_details(),
            MAP_PRIMARY => {
                if let Some(device_name) = self
                    .map_primary_target()
                    .map(|tile| tile.device_name.clone())
                {
                    self.begin_preview(Command::MakePrimary {
                        expected: self.advanced.tiles.clone(),
                        device_name,
                    });
                }
            }
            REFRESH if self.advanced.page == Page::Devices => self.request_peripherals(),
            REFRESH => {
                if self.layout_state == LayoutState::Idle && !self.refreshing {
                    self.layout_notice = None;
                }
                self.refresh_devices();
            }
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
                self.layout_notice = None;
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
                self.layout_notice = None;
                self.layout_state = LayoutState::Applying;
                self.update_arrangement();
                self.set_status("Swapping displays…");
            }
            KEEP | REVERT
                if self.layout_state == LayoutState::Previewing
                    && (id == REVERT || self.preview_verified()) =>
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

    fn cancel_preview_for_user_hide(&mut self) {
        // Explicit close/Escape/minimize during Applying is a cancellation,
        // even if the Pending event has not reached this thread yet.
        if self.topology_preview_active {
            self.topology_user_cancelled = true;
            self.topology_window_recovery_armed = false;
        }
        self.revert_hidden_preview();
    }

    fn revert_hidden_preview(&mut self) {
        if self.layout_state == LayoutState::Previewing {
            self.topology_window_recovery_armed = false;
            self.layout_cancel_message = Some(
                "Display preview reverted because the confirmation window was hidden or minimized.",
            );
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
            // A display driver can minimize the HWND after the first Pending
            // message. Its subsequent WM_SIZE does not itself prove the user
            // requested minimize. Recover once during the topology settle,
            // otherwise roll back exactly as before.
            if self.topology_preview_active && !self.window_refresh_visible() {
                if !self.recover_topology_confirmation_window() {
                    self.revert_hidden_preview();
                    return;
                }
                self.reflow();
                self.reveal_focus(self.revert);
            }
            if let Some(deadline) = self.preview_started {
                let duration = deadline.saturating_duration_since(Instant::now());
                let remaining = duration.as_secs() + u64::from(duration.subsec_nanos() > 0);
                if self.preview_verified() {
                    self.set_status(&format!(
                        "Keep this display setup? Reverts in {remaining} seconds."
                    ));
                } else {
                    self.set_status(&format!(
                        "Display setup not verified yet. Reverts in {remaining} seconds."
                    ));
                }
            }
            self.update_map_controls();
        }
    }

    fn view_height(&self) -> i32 {
        // The exact same content-plan geometry is used to size the canvas
        // and place controls, avoiding DPI/compact-width scroll drift.
        let mut r = RECT::default();
        unsafe {
            GetClientRect(self.view, &mut r);
        }
        let width = if r.right > 0 { r.right } else { self.px(680) };
        self.content_plan(width, r.bottom, true).1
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
                bottom: (self.v(150) + self.view_height()).clamp(self.px(440), self.px(850)),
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
        self.window_geometry = self.read_window_geometry();
        self.reflow();
    }

    fn reflow(&mut self) {
        // Preserve a keyboard target that was already visible before its
        // responsive row moves. Do not snap back to a focused control the
        // user intentionally scrolled past.
        let retain_focus = self.revealed_content_focus();
        let mut r = RECT::default();
        unsafe {
            GetClientRect(self.hwnd, &mut r);
        }
        // At short heights conserve scroll viewport rather than reducing
        // content text. Only fixed chrome's accessibility cap adapts;
        // all native controls and page content retain their hit/line metrics.
        let short = r.bottom > 0 && r.bottom < self.px(400);
        let limit = if short { 100 } else { 150 };
        if self.chrome_limit != limit {
            self.chrome_limit = limit;
            if !self.font.is_null() {
                self.update_fonts();
            }
        }
        show_control(self.subtitle, !short);
        // Match fixed chrome to the stationary scroll viewport's content grid.
        // Query the actual scrollbar margin (not the synthetic DPI proxy).
        let mut view_rect = RECT::default();
        let mut view_client = RECT::default();
        let scrollbar = unsafe {
            GetWindowRect(self.view, &mut view_rect);
            GetClientRect(self.view, &mut view_client);
            let observed = view_rect.right - view_rect.left - view_client.right;
            if observed > 0 {
                observed
            } else {
                GetSystemMetricsForDpi(SM_CXVSCROLL, GetDpiForWindow(self.view).max(96))
            }
        };
        // Wide windows gain a true fixed navigation rail, separate from the
        // scroll canvas. Compact windows keep the single segmented control.
        let sidebar =
            r.right >= self.px(1100) && r.bottom >= self.px(560) && self.text_scale <= 150;
        let changed_sidebar = self.sidebar != sidebar;
        self.sidebar = sidebar;
        let shell = Grid::content_width(
            (r.right - scrollbar).max(0),
            self.px(dt::WINDOW_PAD),
            if sidebar {
                r.right
            } else {
                self.px(dt::CONTENT_MAX)
            },
        );
        let padding = shell.x;
        let shell_w = shell.width;
        let shell_right = shell.x + shell.width;
        let top = self.px(dt::RELATED);
        let title_h = self.chrome_px(dt::CONTROL_MIN);
        let meta_h = if short {
            0
        } else {
            self.chrome_px(dt::META.line) + self.px(dt::MICRO)
        };
        let tabs_y = top + title_h + meta_h + self.px(dt::MICRO);
        let tab_h = self.chrome_px(dt::CONTROL_MIN);
        let tab_gap = self.px(dt::MICRO);
        let nav_pad = self.px(dt::MICRO);
        let tab_icon_space = self.px(24 + dt::RELATED);
        let nav_width = if sidebar {
            self.px(208).max(
                self.advanced
                    .nav
                    .iter()
                    .map(|&h| self.button_width(h, 0))
                    .max()
                    .unwrap_or(0)
                    + tab_icon_space
                    + 2 * nav_pad,
            )
        } else {
            shell_w.min(self.px(600).max(self.chrome_px(440)))
        };
        let nav_x = if sidebar {
            padding
        } else {
            padding + (shell_w - nav_width).max(0) / 2
        };
        let nav_inside_w = (nav_width - 2 * nav_pad).max(0);
        let tab_min = self
            .advanced
            .nav
            .into_iter()
            .map(|h| self.button_width(h, 0))
            .max()
            .unwrap_or(0);
        let tab_cols = if sidebar {
            1
        } else if nav_inside_w >= 3 * tab_min + 2 * tab_gap {
            3
        } else {
            2
        };
        let tab_rows = (3 + tab_cols - 1) / tab_cols;
        let natural_nav_height = tab_rows * tab_h + (tab_rows - 1) * tab_gap + 2 * nav_pad;
        let footer = 2 * self.chrome_px(dt::META.line) + self.px(dt::RELATED);
        let header = if sidebar {
            tabs_y
        } else {
            tabs_y + natural_nav_height + self.px(dt::RELATED)
        };
        let view_x = if sidebar {
            nav_x + nav_width + self.px(dt::RELATED)
        } else {
            0
        };
        let nav_height = if sidebar {
            (r.bottom - footer - tabs_y - self.px(dt::RELATED)).max(natural_nav_height)
        } else {
            natural_nav_height
        };
        let mut layout = PositionBatch::new(self.hwnd);
        let refresh_w = self.chrome_px(112).min(shell_w.max(0) / 3);
        let available_title = (shell_w - refresh_w - self.px(dt::RELATED)).max(0);
        set_text(
            self.title,
            if self.text_size(self.title, "Kaiju’s Dashboard", None).cx <= available_title {
                "Kaiju’s Dashboard"
            } else if self.text_size(self.title, "Dashboard", None).cx <= available_title {
                "Dashboard"
            } else {
                // Very narrow, large-text chrome: the actual native window
                // caption still carries the full product name.
                "Kaiju"
            },
        );
        layout.place(self.title, padding, top, available_title, title_h);
        layout.place(self.subtitle, padding, top + title_h, shell_w, meta_h);
        layout.place(
            self.refresh,
            shell_right - refresh_w,
            top,
            refresh_w,
            self.chrome_px(dt::CONTROL_MIN),
        );
        layout.place(
            self.advanced.nav_backdrop,
            nav_x,
            tabs_y,
            nav_width,
            nav_height,
        );
        for (i, h) in self.advanced.nav.into_iter().enumerate() {
            unsafe {
                if sidebar {
                    SetPropW(h, w!("KaijuSidebarTab"), 1usize as _);
                } else {
                    RemovePropW(h, w!("KaijuSidebarTab"));
                }
                if changed_sidebar {
                    InvalidateRect(h, null(), 0);
                }
            }
            let col = i as i32 % tab_cols;
            let row = i as i32 / tab_cols;
            let row_cols = (3 - row * tab_cols).min(tab_cols);
            let row_w = nav_inside_w - (row_cols - 1) * tab_gap;
            let left = row_w * col / row_cols;
            let right = row_w * (col + 1) / row_cols;
            layout.place(
                h,
                nav_x + nav_pad + left + tab_gap * col,
                tabs_y + nav_pad + row * (tab_h + tab_gap),
                right - left,
                tab_h,
            );
        }
        layout.place(
            self.view,
            view_x,
            header,
            (r.right - view_x).max(0),
            (r.bottom - header - footer).max(0),
        );
        let status_top = r.bottom - footer + self.px(dt::MICRO);
        self.status_bounds = RECT {
            left: padding,
            top: status_top,
            right: padding + shell_w,
            bottom: status_top + footer - self.px(dt::RELATED),
        };
        self.layout_status_footer(&mut layout);
        layout.apply();
        self.layout_view();
        if let Some(focus) = retain_focus
            && unsafe { GetFocus() } == focus
        {
            self.reveal_focus(focus);
        }
    }

    fn layout_view(&mut self) {
        let mut viewport = RECT::default();
        unsafe {
            GetClientRect(self.view, &mut viewport);
        }
        // The permanent native scrollbar reserves the gutter even when
        // the page fits. Build the actual layout once and reuse it unless
        // SetScrollInfo unexpectedly changes the native client geometry.
        // Previously every resize measured every caption and row twice.
        let original = (viewport.right, viewport.bottom);
        let (mut layout, mut full_height) =
            self.content_plan(viewport.right, viewport.bottom, false);
        self.last_thumb = None;
        self.scroll_metrics = ScrollMetrics::new(full_height, viewport.bottom);
        self.scroll = self.scroll_metrics.clamp(self.scroll);
        let mut info = SCROLLINFO {
            cbSize: size_of::<SCROLLINFO>() as u32,
            fMask: SIF_RANGE | SIF_PAGE | SIF_POS | SIF_DISABLENOSCROLL,
            nMin: 0,
            nMax: self.scroll_metrics.range_max,
            nPage: self.scroll_metrics.page,
            nPos: self.scroll,
            nTrackPos: 0,
        };
        unsafe {
            SetScrollInfo(self.view, SB_VERT, &info, 1);
            GetClientRect(self.view, &mut viewport);
        }
        if (viewport.right, viewport.bottom) != original {
            (layout, full_height) = self.content_plan(viewport.right, viewport.bottom, false);
            self.scroll_metrics = ScrollMetrics::new(full_height, viewport.bottom);
            self.scroll = self.scroll_metrics.clamp(self.scroll);
            info.nMax = self.scroll_metrics.range_max;
            info.nPage = self.scroll_metrics.page;
            info.nPos = self.scroll;
            unsafe {
                SetScrollInfo(self.view, SB_VERT, &info, 1);
            }
        }
        self.close_dropdowns();
        let mut canvas = PositionBatch::new(self.view);
        canvas.place(
            self.content,
            0,
            -self.scroll,
            viewport.right,
            full_height.max(viewport.bottom),
        );
        canvas.apply();
        layout.apply();
        self.page_visibility();
    }

    fn content_plan(
        &self,
        viewport_width: i32,
        viewport_height: i32,
        measure: bool,
    ) -> (PositionBatch, i32) {
        #[cfg(test)]
        CONTENT_PLAN_CALLS.with(|calls| calls.set(calls.get() + 1));
        // Width is bounded so monitor sliders don't become comically long
        // on a large desktop; at compact widths everything remains reachable.
        let shell = Grid::content_width(
            viewport_width,
            self.px(dt::PANEL_INSET),
            self.px(dt::CONTENT_MAX),
        );
        let width = shell.width;
        let x = shell.x;
        let pad = self.px(dt::PANEL_INSET).min(width / 5);
        let inside = x + pad;
        let w = (width - 2 * pad).max(0);
        let mut y = self.px(dt::ROW_GAP);
        let mut layout = PositionBatch::new(self.content);
        layout.measure_only = measure;
        match self.advanced.page {
            Page::Displays => {
                y = self.layout_map(&mut layout, x, y, width, inside, w, viewport_height);
                y = self.layout_topology(&mut layout, x, y, width, inside, w);
                y = self.layout_display_extras(&mut layout, x, y, width, inside, w);
            }
            Page::Monitors => {
                y = self.layout_linked(&mut layout, x, y, width, inside, w);
                let section_h = self.v(dt::HEADING.line).max(
                    self.text_size(self.section, &read_control_caption(self.section), Some(w))
                        .cy,
                );
                layout.place(self.section, inside, y, w, section_h);
                y += section_h + self.px(dt::RELATED);
                if self.cards.is_empty() {
                    let empty_h = self.v(dt::BODY.line).max(
                        self.text_size(self.empty, &read_control_caption(self.empty), Some(w))
                            .cy,
                    );
                    layout.place(self.empty, inside, y, w, empty_h);
                    y += empty_h + self.px(dt::SECTION_GAP);
                } else {
                    y = self.layout_monitor_cards(&mut layout, x, y, width);
                }
                y = self.layout_preference_pair(
                    &mut layout,
                    x,
                    y,
                    width,
                    (self.advanced.preset_frame, Self::layout_presets_body),
                    (self.advanced.ddc_frame, Self::layout_ddc_body),
                );
            }
            Page::Devices => {
                y = self.layout_peripherals(&mut layout, x, y, width, inside, w);
            }
        }
        (layout, y)
    }

    // Measure actual system-font captions only during reflow (never on
    // scroll or paint). Reserve the same inset that owner-drawing uses.
    fn text_size(&self, hwnd: HWND, caption: &str, wrap_width: Option<i32>) -> SIZE {
        let chars: Vec<u16> = caption.encode_utf16().collect();
        let mut size = SIZE::default();
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            if !dc.is_null() {
                let font = SendMessageW(hwnd, WM_GETFONT, 0, 0) as HFONT;
                if !font.is_null() {
                    let old = SelectObject(dc, font);
                    if let Some(width) = wrap_width {
                        let mut rect = RECT {
                            right: width.max(1),
                            ..Default::default()
                        };
                        DrawTextW(
                            dc,
                            chars.as_ptr(),
                            chars.len() as i32,
                            &mut rect,
                            DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX,
                        );
                        size.cx = rect.right;
                        size.cy = rect.bottom;
                    } else {
                        GetTextExtentPoint32W(dc, chars.as_ptr(), chars.len() as i32, &mut size);
                    }
                    SelectObject(dc, old);
                }
                DeleteDC(dc);
            }
        }
        size
    }

    fn button_width(&self, hwnd: HWND, nominal: i32) -> i32 {
        let caption = read_control_caption(hwnd)
            .replace("&&", "\u{1}")
            .replace('&', "")
            .replace('\u{1}', "&");
        nominal.max(self.text_size(hwnd, &caption, None).cx + self.px(2 * dt::RELATED))
    }

    fn panel_header_height(&self, frame: HWND, width: i32) -> i32 {
        let text_h = self
            .text_size(frame, &read_control_caption(frame), Some(width))
            .cy;
        (self.v(dt::HEADING.line) + self.px(dt::SECTION_GAP)).max(text_h + self.px(dt::SECTION_GAP))
    }

    fn field_label(&self, l: &mut PositionBatch, label: HWND, x: i32, y: i32, w: i32) -> i32 {
        let h = self.v(dt::BODY.line).max(
            self.text_size(label, &read_control_caption(label), Some(w))
                .cy,
        );
        l.place(label, x, y, w, h);
        y + h + self.px(dt::MICRO)
    }

    fn grid_gutter(&self, width: i32) -> i32 {
        self.px(if width < self.px(600) {
            dt::RELATED
        } else {
            dt::GUTTER
        })
    }

    // A common native field/action row; at large accessibility text sizes or
    // constrained widths, stack instead of clipping the action.
    fn field_row(
        &self,
        layout: &mut PositionBatch,
        field: HWND,
        action: HWND,
        x: i32,
        y: i32,
        w: i32,
        dropdown: bool,
    ) -> i32 {
        let row = self.v(dt::CONTROL_MIN);
        let gap = self.grid_gutter(w);
        let button_w = self.button_width(action, self.v(144));
        let field_h = if dropdown { self.v(240) } else { row };
        let grid = Grid::new(w, gap);
        match grid.split_field(self.v(168), button_w) {
            FieldRow::Inline {
                field: f,
                action: a,
            } => {
                layout.place(field, x + f.x, y, f.width, field_h);
                layout.place(action, x + a.x, y, a.width, row);
                y + row + self.px(dt::ROW_GAP)
            }
            FieldRow::Stacked {
                field: f,
                action: a,
            } => {
                layout.place(field, x + f.x, y, f.width, field_h);
                layout.place(
                    action,
                    x + a.x,
                    y + row + self.px(dt::RELATED),
                    a.width,
                    row,
                );
                y + row * 2 + self.px(dt::RELATED) + self.px(dt::ROW_GAP)
            }
        }
    }

    // Keep feedback slots stable while reserving room for text that wraps
    // more often with narrow windows or larger accessibility fonts.
    fn note_height(&self, hwnd: HWND, base: i32, width: i32) -> i32 {
        let normal = i64::from(self.v(base));
        let available = i64::from(width.max(self.px(1)));
        let reference = i64::from(self.v(400));
        let wrap_factor = reference.max(available);
        let reserved = ((normal * wrap_factor + available - 1) / available)
            .min(i64::from(self.v(base * 3))) as i32;
        // Preserve the stable minimum for status changes between reflows,
        // but accommodate actual long messages at each structural layout.
        reserved.max(
            self.text_size(hwnd, &read_control_caption(hwnd), Some(width))
                .cy
                + self.px(dt::MICRO),
        )
    }

    fn layout_map(
        &self,
        l: &mut PositionBatch,
        x: i32,
        top: i32,
        width: i32,
        inside: i32,
        w: i32,
        viewport_height: i32,
    ) -> i32 {
        let mut y = top + self.panel_header_height(self.arrangement, w);
        // Keep the complete draggable diagram visible at once even when
        // large text makes the viewport short. Labels use the scaled font.
        let preferred = self.px(204) + ((width - self.px(400)).max(0) / 3).min(self.px(144));
        let map_h = if viewport_height > 0 {
            let available =
                (viewport_height - self.px(dt::PANEL_INSET)).max(viewport_height.min(self.px(80)));
            preferred.min(available)
        } else {
            preferred
        };
        l.place(self.map.hwnd, inside, y, w, map_h);
        y += map_h + self.px(dt::ROW_GAP);
        let primary_row = self.v(dt::CONTROL_MIN);
        l.place(
            self.map_primary,
            inside,
            y,
            self.button_width(self.map_primary, self.v(150)).min(w),
            primary_row,
        );
        y += primary_row + self.px(dt::RELATED);
        let note_h = self.note_height(
            self.map_hint,
            if width >= self.px(620) {
                3 * dt::META.line
            } else {
                4 * dt::META.line
            },
            w,
        );
        l.place(self.map_hint, inside, y, w, note_h);
        y += note_h + self.px(dt::RELATED);
        let row = self.v(dt::CONTROL_MIN);
        let gap = self.px(dt::RELATED);
        let primary_w = self
            .button_width(self.preview, self.v(100))
            .max(self.button_width(self.keep, 0));
        let reset_w = self
            .button_width(self.reset_map, self.v(88))
            .max(self.button_width(self.revert, 0));
        let settings_w = self.button_width(self.settings, self.v(140));
        let total = primary_w + reset_w + settings_w + 2 * gap;
        if w >= total {
            let extra = (w - total) / 3;
            let first = primary_w + extra;
            let second = reset_w + extra;
            let third = w - first - second - 2 * gap;
            for h in [self.preview, self.keep] {
                l.place(h, inside, y, first, row);
            }
            for h in [self.reset_map, self.revert] {
                l.place(h, inside + first + gap, y, second, row);
            }
            l.place(
                self.settings,
                inside + first + second + 2 * gap,
                y,
                third,
                row,
            );
            y += row + self.px(dt::ROW_GAP);
        } else {
            for h in [self.preview, self.keep] {
                l.place(h, inside, y, w, row);
            }
            y += row + self.px(dt::RELATED);
            if w >= reset_w + settings_w + gap {
                let reset = reset_w + (w - reset_w - settings_w - gap) / 2;
                for h in [self.reset_map, self.revert] {
                    l.place(h, inside, y, reset, row);
                }
                l.place(self.settings, inside + reset + gap, y, w - reset - gap, row);
                y += row + self.px(dt::ROW_GAP);
            } else {
                for h in [self.reset_map, self.revert] {
                    l.place(h, inside, y, w, row);
                }
                y += row + self.px(dt::RELATED);
                l.place(self.settings, inside, y, w, row);
                y += row + self.px(dt::ROW_GAP);
            }
        }
        if self.cards.len() >= 2 {
            let grid = Grid::new(w, self.grid_gutter(w));
            let first = grid.span(0, 8);
            let second = grid.span(8, 8);
            let action = grid.span(16, 8);
            let bw = self.button_width(self.swap, self.v(88));
            let label_height = self.v(dt::BODY.line);
            let label_gap = self.px(dt::MICRO);
            let dropdown_height = self.v(240);
            if first.width >= self.v(152) && second.width >= self.v(152) && action.width >= bw {
                l.place(
                    self.first_label,
                    inside + first.x,
                    y,
                    first.width,
                    label_height,
                );
                l.place(
                    self.second_label,
                    inside + second.x,
                    y,
                    second.width,
                    label_height,
                );
                y += label_height + label_gap;
                l.place(
                    self.first,
                    inside + first.x,
                    y,
                    first.width,
                    dropdown_height,
                );
                l.place(
                    self.second,
                    inside + second.x,
                    y,
                    second.width,
                    dropdown_height,
                );
                l.place(self.swap, inside + action.x, y, action.width, row);
                y += row + self.px(dt::ROW_GAP);
            } else {
                l.place(self.first_label, inside, y, w, label_height);
                y += label_height + label_gap;
                l.place(self.first, inside, y, w, dropdown_height);
                y += row + self.px(dt::ROW_GAP);
                l.place(self.second_label, inside, y, w, label_height);
                y += label_height + label_gap;
                y = self.field_row(l, self.second, self.swap, inside, y, w, true);
            }
        }
        let bottom = y + self.px(dt::RELATED);
        l.place(self.arrangement, x, top, width, bottom - top);
        bottom + self.px(dt::SECTION_GAP)
    }

    fn slider_value_width(&self, hwnd: HWND) -> i32 {
        self.px(64)
            .max(self.text_size(hwnd, "100%", None).cx + self.px(dt::RELATED))
    }

    // Measure both complete monitor cards before choosing a two-column row.
    // At larger accessibility text sizes the required width rises naturally;
    // navigation/child HWND order stays the same in either presentation.
    fn monitor_card_fits(&self, card: &MonitorCard, width: i32) -> bool {
        let w = width - 2 * self.px(dt::PANEL_INSET);
        if w < self
            .text_size(card.frame, &read_control_caption(card.frame), None)
            .cx
        {
            return false;
        }
        let gap = self.px(dt::RELATED);
        let label_w = card
            .sliders
            .iter()
            .map(|slider| {
                self.text_size(slider.label, &read_control_caption(slider.label), None)
                    .cx
            })
            .max()
            .unwrap_or(0)
            .max(self.v(112));
        let value_w = card
            .sliders
            .first()
            .map(|slider| self.slider_value_width(slider.value))
            .unwrap_or(self.v(64));
        card.sliders.is_empty() || w >= label_w + value_w + self.v(128) + 2 * gap
    }

    fn layout_monitor_cards(&self, l: &mut PositionBatch, x: i32, top: i32, width: i32) -> i32 {
        let pad = self.px(dt::PANEL_INSET).min(width / 5);
        let full_w = (width - 2 * pad).max(0);
        let columns = if width >= self.px(840) {
            Grid::new(width, self.px(dt::GUTTER)).two_up(self.v(400))
        } else {
            None
        };
        let mut y = top;
        let mut i = 0;
        while i < self.cards.len() {
            let card = &self.cards[i];
            if let (Some([left, right]), Some(next)) = (columns, self.cards.get(i + 1)) {
                if self.monitor_card_fits(card, left.width)
                    && self.monitor_card_fits(next, right.width)
                {
                    let left_x = x + left.x;
                    let right_x = x + right.x;
                    let left_bottom = self.layout_monitor_card_body(
                        l,
                        card,
                        y,
                        left_x + pad,
                        (left.width - 2 * pad).max(0),
                    );
                    let right_bottom = self.layout_monitor_card_body(
                        l,
                        next,
                        y,
                        right_x + pad,
                        (right.width - 2 * pad).max(0),
                    );
                    let bottom = left_bottom.max(right_bottom);
                    l.place(card.frame, left_x, y, left.width, bottom - y);
                    l.place(next.frame, right_x, y, right.width, bottom - y);
                    y = bottom + self.px(dt::SECTION_GAP);
                    i += 2;
                    continue;
                }
            }
            let bottom = self.layout_monitor_card_body(l, card, y, x + pad, full_w);
            l.place(card.frame, x, y, width, bottom - y);
            y = bottom + self.px(dt::SECTION_GAP);
            i += 1;
        }
        y
    }

    fn layout_monitor_card_body(
        &self,
        l: &mut PositionBatch,
        card: &MonitorCard,
        top: i32,
        inside: i32,
        w: i32,
    ) -> i32 {
        let mut y = top + self.panel_header_height(card.frame, w);
        if let Some(details) = card.details {
            let h = self.v(dt::META.line).max(
                self.text_size(details, &read_control_caption(details), Some(w))
                    .cy,
            );
            l.place(details, inside, y, w, h);
            y += h + self.px(dt::RELATED);
        }
        let row = self.v(dt::SLIDER_COMFORT);
        let line = self.v(dt::BODY.line);
        let gap = self.px(dt::RELATED);
        let label_w = card
            .sliders
            .iter()
            .map(|slider| {
                self.text_size(slider.label, &read_control_caption(slider.label), None)
                    .cx
            })
            .max()
            .unwrap_or(0)
            .max(self.v(112));
        let value_w = card
            .sliders
            .first()
            .map(|slider| self.slider_value_width(slider.value))
            .unwrap_or(self.v(64))
            .min(w.max(0));
        for slider in &card.sliders {
            if w >= label_w + value_w + self.v(128) + 2 * gap {
                let track_x = inside + label_w + gap;
                let value_x = inside + w - value_w;
                let center = y + (row - line) / 2;
                l.place(slider.label, inside, center, label_w, line);
                l.place(
                    slider.track,
                    track_x,
                    y,
                    (value_x - track_x - gap).max(0),
                    row,
                );
                l.place(slider.value, value_x, center, value_w, line);
                y += row + self.px(dt::RELATED);
            } else {
                let available = (w - value_w - gap).max(0);
                let caption = read_control_caption(slider.label);
                let natural = self.text_size(slider.label, &caption, None).cx;
                if natural <= available {
                    // Compact row, but the entire caption and numeric
                    // readback still fit side by side above the track.
                    let label_h =
                        line.max(self.text_size(slider.label, &caption, Some(available)).cy);
                    l.place(slider.label, inside, y, available, label_h);
                    l.place(slider.value, inside + w - value_w, y, value_w, line);
                    y += label_h + self.px(dt::MICRO);
                    l.place(slider.track, inside, y, w, row);
                    y += row + self.px(dt::RELATED);
                } else {
                    // Large text: preserve the full label line rather than
                    // allocating less space than its unbroken word needs.
                    let label_h = line.max(self.text_size(slider.label, &caption, Some(w)).cy);
                    l.place(slider.label, inside, y, w, label_h);
                    y += label_h + self.px(dt::MICRO);
                    if available >= self.px(112) {
                        l.place(slider.track, inside, y, available, row);
                        l.place(
                            slider.value,
                            inside + w - value_w,
                            y + (row - line) / 2,
                            value_w,
                            line,
                        );
                    } else {
                        l.place(slider.value, inside + w - value_w, y, value_w, line);
                        y += line + self.px(dt::MICRO);
                        l.place(slider.track, inside, y, w, row);
                    }
                    y += row + self.px(dt::RELATED);
                }
            }
        }
        if card.sliders.is_empty() && card.details.is_none() {
            y += self.px(dt::SECTION_GAP);
        }
        y + self.px(dt::ROW_GAP)
    }

    fn page_visibility(&self) {
        let displays = self.advanced.page == Page::Displays;
        let monitors = self.advanced.page == Page::Monitors;
        let devices = self.advanced.page == Page::Devices;
        let confirm = matches!(
            self.layout_state,
            LayoutState::Previewing | LayoutState::Finishing
        );
        for h in [
            self.arrangement,
            self.map.hwnd,
            self.map_hint,
            self.map_primary,
            self.settings,
        ] {
            show_control(h, displays);
        }
        for h in [
            self.first_label,
            self.second_label,
            self.first,
            self.second,
            self.swap,
        ] {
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
        let duplicating = combo_index(self.advanced.topology_mode) == Some(1);
        for h in self.advanced.displays() {
            let conditional = [
                self.advanced.topology_source_label,
                self.advanced.topology_source,
            ]
            .contains(&h);
            show_control(h, displays && (!conditional || duplicating));
        }
        for h in self.advanced.monitors() {
            show_control(h, monitors);
        }
        for h in self.devices.handles() {
            show_control(h, devices);
        }
    }

    fn update_navigation(&self) {
        for (i, title) in ["Displays", "Monitors", "Devices"].into_iter().enumerate() {
            let h = self.advanced.nav[i];
            let selected = [Page::Displays, Page::Monitors, Page::Devices][i] == self.advanced.page;
            unsafe {
                let prior = !GetPropW(h, w!("KaijuCurrentTab")).is_null();
                if selected {
                    SetPropW(h, w!("KaijuCurrentTab"), 1usize as _);
                } else {
                    RemovePropW(h, w!("KaijuCurrentTab"));
                }
                self.annotate(
                    h,
                    &if selected {
                        format!("{title}, current page")
                    } else {
                        title.to_owned()
                    },
                );
                if selected != prior {
                    InvalidateRect(h, null(), 0);
                    NotifyWinEvent(
                        EVENT_OBJECT_NAMECHANGE,
                        h,
                        OBJID_CLIENT,
                        CHILDID_SELF as i32,
                    );
                }
            }
        }
    }

    fn switch_page(&mut self, page: Page) {
        if self.advanced.page != page {
            let had_content_focus = unsafe { IsChild(self.content, GetFocus()) != 0 };
            self.map.cancel_drag();
            self.close_dropdowns();
            self.hide_page_controls();
            self.advanced.page = page;
            if page == Page::Devices {
                self.devices.dirty |=
                    self.devices.rendered_fresh != self.peripheral_reading_fresh();
                if self.devices.dirty {
                    self.rebuild_peripheral_cards();
                }
            }
            self.scroll = 0;
            self.wheel.reset();
            self.update_navigation();
            self.reflow();
            if had_content_focus {
                let tab = match page {
                    Page::Displays => 0,
                    Page::Monitors => 1,
                    Page::Devices => 2,
                };
                unsafe {
                    SetFocus(self.advanced.nav[tab]);
                }
            }
        }
        self.sync_peripheral_polling();
        if page == Page::Devices {
            self.update_peripheral_text();
            if self
                .devices
                .checked_at
                .is_none_or(|t| t.elapsed().as_millis() >= u128::from(PERIPHERALS_POLL_MS))
            {
                self.request_peripherals();
            }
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
            "Choose a display, then read modes from Windows.",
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
    fn preview_verified(&self) -> bool {
        if self.topology_preview_active {
            self.topology_preview_verified
        } else {
            self.map_fresh
        }
    }

    fn topology_window_recovery_allowed(&self) -> bool {
        // Only the first three seconds of the actual 15-second trial are
        // eligible; a late user minimize still cancels. No deadline reset.
        self.topology_preview_active
            && self.topology_window_recovery_armed
            && !self.topology_user_cancelled
            && self.preview_started.is_some_and(|deadline| {
                deadline.saturating_duration_since(Instant::now())
                    > std::time::Duration::from_secs(12)
            })
    }

    fn recover_topology_confirmation_window(&mut self) -> bool {
        if self.topology_user_cancelled {
            return false;
        }
        unsafe {
            if IsIconic(self.hwnd) != 0 {
                if !self.topology_window_recovery_allowed() || IsWindowVisible(self.hwnd) == 0 {
                    return false;
                }
                self.topology_window_recovery_armed = false;
                ShowWindow(self.hwnd, SW_RESTORE);
            }
            if !self.window_refresh_visible() {
                return false;
            }
            // Reacquire HMONITOR after the CCD change; a previously cached
            // monitor may have disappeared. Keep the confirmation controls
            // reachable on a surviving work area without moving other apps.
            let monitor = MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST);
            self.fit_confirmation_window(monitor)
        }
    }

    fn fit_confirmation_window(&mut self, monitor: HMONITOR) -> bool {
        unsafe {
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let mut rect = RECT::default();
            if monitor.is_null()
                || GetMonitorInfoW(monitor, &mut info) == 0
                || GetWindowRect(self.hwnd, &mut rect) == 0
            {
                return false;
            }
            let area = info.rcWork;
            if IsZoomed(self.hwnd) != 0 {
                if MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONULL) == monitor {
                    return true;
                }
                ShowWindow(self.hwnd, SW_RESTORE);
                if GetWindowRect(self.hwnd, &mut rect) == 0 {
                    return false;
                }
            }
            let width = (rect.right - rect.left).min(area.right - area.left);
            let height = (rect.bottom - rect.top).min(area.bottom - area.top);
            if width <= 0 || height <= 0 {
                return false;
            }
            let x = rect.left.clamp(area.left, area.right - width);
            let y = rect.top.clamp(area.top, area.bottom - height);
            if (x, y, width, height)
                != (
                    rect.left,
                    rect.top,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                )
            {
                if SetWindowPos(
                    self.hwnd,
                    null_mut(),
                    x,
                    y,
                    width,
                    height,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                ) == 0
                {
                    return false;
                }
            }
            self.window_minimized = false;
            self.window_geometry = self.read_window_geometry();
            self.window_refresh_visible()
                && MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONULL) == monitor
        }
    }

    fn desktop_name(monitor: HMONITOR) -> Option<String> {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if monitor.is_null() || unsafe { GetMonitorInfoW(monitor, &mut info.monitorInfo) } == 0 {
            return None;
        }
        let end = info.szDevice.iter().position(|&v| v == 0)?;
        String::from_utf16(&info.szDevice[..end])
            .ok()
            .filter(|name| !name.is_empty())
    }

    // Use only current, physically matched independent display tiles, not
    // a DISPLAY number alone or a guessed route when a clone map is absent.
    fn topology_confirmation_target(
        &self,
        current: &str,
        expected: &TopologyInventory,
        action: &TopologyAction,
    ) -> Option<&DisplayTile> {
        if !self.map_fresh
            || !self
                .cards
                .iter()
                .any(|c| c.monitor.device_name.eq_ignore_ascii_case(current))
        {
            return None;
        }
        let plan = topology_plan::plan(expected, action).ok()?;
        let survivors = self
            .cards
            .iter()
            .filter_map(|card| {
                let device = expected
                    .devices
                    .iter()
                    .find(|d| d.id.eq_ignore_ascii_case(&card.monitor.id))?;
                let source = device.active_source?;
                if !plan
                    .active
                    .iter()
                    .any(|(id, active)| id == &device.id && *active == source)
                {
                    return None;
                }
                self.matching_tile(&card.monitor)
            })
            .collect::<Vec<_>>();
        if survivors
            .iter()
            .any(|t| t.device_name.eq_ignore_ascii_case(current))
        {
            return None;
        }
        survivors
            .iter()
            .copied()
            .find(|t| t.primary)
            .or_else(|| survivors.first().copied())
    }

    fn move_confirmation_before_topology(
        &mut self,
        expected: &TopologyInventory,
        action: &TopologyAction,
    ) {
        let current = unsafe { MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONULL) };
        let Some(name) = Self::desktop_name(current) else {
            return;
        };
        let Some(target) = self.topology_confirmation_target(&name, expected, action) else {
            return;
        };
        let Some(x) = i32::try_from(target.width / 2)
            .ok()
            .and_then(|x| target.x.checked_add(x))
        else {
            return;
        };
        let Some(y) = i32::try_from(target.height / 2)
            .ok()
            .and_then(|y| target.y.checked_add(y))
        else {
            return;
        };
        let survivor = unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL) };
        if Self::desktop_name(survivor)
            .is_none_or(|name| !name.eq_ignore_ascii_case(&target.device_name))
        {
            return;
        }
        if survivor != current && self.fit_confirmation_window(survivor) {
            self.reflow();
        }
    }

    fn enter_preview(&mut self, deadline: Instant) {
        self.switch_page(Page::Displays);
        self.layout_state = LayoutState::Previewing;
        self.map_fresh = false;
        self.preview_started = Some(deadline);
        unsafe {
            SetTimer(self.hwnd, PREVIEW_TIMER, 250, None);
        }
        if self.topology_preview_active {
            self.reanchor_topology_widget();
            if !self.recover_topology_confirmation_window() {
                self.revert_hidden_preview();
                return;
            }
        }
        self.update_arrangement();
        self.update_preview_countdown();
        self.reflow();
        if unsafe { IsWindowVisible(self.hwnd) != 0 && IsIconic(self.hwnd) == 0 } {
            unsafe {
                SetFocus(self.revert);
            }
            self.reveal_focus(self.revert);
        } else {
            self.revert_hidden_preview();
        }
    }

    fn reanchor_topology_widget(&mut self) {
        if let Some(widget) = self.taskbar_widget.as_mut() {
            widget.taskbar_created();
        }
        self.sync_widget_timer();
    }

    fn selected_topology_device(&self) -> Option<&TopologyDevice> {
        self.advanced
            .topology
            .as_ref()?
            .devices
            .get(combo_index(self.advanced.topology_display)?)
    }

    fn topology_sources(&self) -> Vec<&TopologyDevice> {
        let Some(selected) = self.selected_topology_device() else {
            return Vec::new();
        };
        self.advanced
            .topology
            .as_ref()
            .unwrap()
            .devices
            .iter()
            .filter(|device| {
                device.id != selected.id
                    && device
                        .active_source
                        .is_some_and(|source| selected.possible_sources.contains(&source))
            })
            .collect()
    }

    fn topology_device_caption(
        &self,
        device: &TopologyDevice,
        inventory: &TopologyInventory,
    ) -> String {
        let index = inventory
            .devices
            .iter()
            .position(|d| d.id == device.id)
            .unwrap_or(0)
            + 1;
        let state = match device.active_source {
            None => "Paused",
            Some(source)
                if inventory
                    .devices
                    .iter()
                    .any(|d| d.id != device.id && d.active_source == Some(source)) =>
            {
                "Duplicated"
            }
            Some(source)
                if inventory
                    .devices
                    .iter()
                    .any(|d| d.active_source.is_some_and(|other| other != source)) =>
            {
                "Extended"
            }
            Some(_) => "Active",
        };
        // Always visibly distinguish identical monitor models, using the
        // inventory list ordinal rather than claiming a Windows screen number.
        format!("{index}. {} · {state}", device.name)
    }

    fn rebuild_topology_sources(&self) {
        let sources = self.topology_sources();
        let a = &self.advanced;

        let captions: Vec<_> = sources
            .iter()
            .map(|device| self.topology_device_caption(device, a.topology.as_ref().unwrap()))
            .collect();
        reset_combo(a.topology_source, &captions, None);
    }

    fn selected_topology_action(&self) -> Option<TopologyAction> {
        let target = self.selected_topology_device()?.id.clone();
        match combo_index(self.advanced.topology_mode)? {
            0 => Some(TopologyAction::Extend { target }),
            1 => Some(TopologyAction::Duplicate {
                target,
                from: self
                    .topology_sources()
                    .get(combo_index(self.advanced.topology_source)?)?
                    .id
                    .clone(),
            }),
            2 => Some(TopologyAction::Pause { target }),
            _ => None,
        }
    }

    fn invalidate_topology(&mut self) {
        self.advanced.topology_invalidated = true;
        set_text(
            self.advanced.topology_note,
            "Display connections changed. Refresh to continue.",
        );
    }

    fn topology_ready(&self) -> bool {
        self.layout_state == LayoutState::Idle
            && !self.refreshing
            && !self.advanced.topology_invalidated
            && !self.map.dirty()
            && !self.map.dragging()
            && !self.advanced.ddc_busy
            && !self.advanced.preset_busy
            && !self.advanced.profiles_busy
            && !self.advanced.modes_loading
            && !self.advanced.topology_loading
            && self.advanced.topology.is_some()
    }

    fn topology_can_change(&self, action: &TopologyAction) -> bool {
        let Some(inventory) = &self.advanced.topology else {
            return false;
        };
        let Ok(plan) = topology_plan::plan(inventory, action) else {
            return false;
        };
        let mut current: Vec<_> = inventory
            .devices
            .iter()
            .filter_map(|device| {
                device
                    .active_source
                    .map(|source| (device.id.clone(), source))
            })
            .collect();
        current.sort_by(|a, b| a.0.cmp(&b.0));
        current != plan.active
    }

    fn update_topology_controls(&self) {
        let a = &self.advanced;
        let ready = self.topology_ready();
        let selected = self.selected_topology_device().is_some();
        enable(
            a.topology_display,
            ready && a.topology.as_ref().is_some_and(|i| !i.devices.is_empty()),
        );
        enable(a.topology_mode, ready && selected);
        enable(
            a.topology_source,
            ready
                && selected
                && combo_index(a.topology_mode) == Some(1)
                && !self.topology_sources().is_empty(),
        );
        enable(
            a.topology_preview,
            ready
                && self
                    .selected_topology_action()
                    .is_some_and(|action| self.topology_can_change(&action)),
        );
        for (button, action) in [
            (a.topology_pc_only, TopologyAction::PcOnly),
            (a.topology_external_only, TopologyAction::ExternalOnly),
            (a.topology_extend_all, TopologyAction::ExtendAll),
        ] {
            enable(button, ready && self.topology_can_change(&action));
        }
    }

    fn update_topology_note(&self) {
        let a = &self.advanced;
        if a.topology_invalidated || a.topology_loading {
            return;
        }
        let Some(inventory) = &a.topology else { return };
        let Some(selected) = self.selected_topology_device() else {
            set_text(
                a.topology_note,
                "Choose a connected display. Changes use a timed preview.",
            );
            return;
        };
        let state = match selected.active_source {
            None => "Currently paused.".to_owned(),
            Some(source) => {
                let peers: Vec<_> = inventory
                    .devices
                    .iter()
                    .filter(|d| d.id != selected.id && d.active_source == Some(source))
                    .map(|d| d.name.as_str())
                    .collect();
                if !peers.is_empty() {
                    // A clone group shares a source; do not imply a
                    // directional relationship that Windows did not report.
                    format!("Duplicated with {}.", peers.join(", "))
                } else if inventory
                    .devices
                    .iter()
                    .any(|d| d.active_source.is_some_and(|other| other != source))
                {
                    "Currently extended.".to_owned()
                } else {
                    "Currently the only active desktop.".to_owned()
                }
            }
        };
        let detail = if combo_index(a.topology_mode) == Some(1)
            && self.topology_sources().is_empty()
        {
            "No compatible active display to duplicate.".to_owned()
        } else if let Some(action) = self.selected_topology_action() {
            match topology_plan::plan(inventory, &action) {
                Err(error) => error,
                Ok(_) if !self.topology_can_change(&action) => {
                    "This connection mode is already active.".to_owned()
                }
                Ok(_) => {
                    "Preview to test this change. Keep it or it automatically reverts.".to_owned()
                }
            }
        } else if combo_index(a.topology_mode) == Some(1) {
            "Choose an active display to duplicate from.".to_owned()
        } else {
            "Choose Extend, Duplicate, or Pause. PC screen only uses built-in displays; Second screen only uses external displays. Hardware compatibility varies.".to_owned()
        };
        set_text(a.topology_note, &format!("{state} {detail}"));
    }

    fn topology_result(&mut self, result: Result<TopologyInventory, String>) {
        self.advanced.topology_loading = false;
        // Preserve the selected physical display across successful updates,
        // never an index after reordering or removal.
        let prior = self.selected_topology_device().map(|d| d.id.clone());
        self.advanced.topology = match result {
            Ok(inventory) => Some(inventory),
            Err(error) => {
                set_text(
                    self.advanced.topology_note,
                    "Display connections unavailable. Refresh to try again.",
                );
                if self.layout_state == LayoutState::Idle {
                    self.set_status(&error);
                }
                None
            }
        };
        let a = &self.advanced;
        let (captions, index) = if let Some(inventory) = &a.topology {
            let names: Vec<_> = inventory
                .devices
                .iter()
                .map(|d| self.topology_device_caption(d, inventory))
                .collect();
            let index = prior
                .and_then(|id| inventory.devices.iter().position(|d| d.id == id))
                .or_else(|| (!names.is_empty()).then_some(0));
            (names, index)
        } else {
            (Vec::new(), None)
        };
        reset_combo(a.topology_display, &captions, index);
        // A hardware refresh is not permission to replay an old action.
        unsafe {
            SendMessageW(a.topology_mode, CB_SETCURSEL, usize::MAX, 0);
        }
        self.rebuild_topology_sources();
        self.update_topology_note();
        self.update_topology_controls();
        if self.advanced.page == Page::Displays {
            self.reflow();
        }
    }

    fn layout_topology(
        &self,
        l: &mut PositionBatch,
        x: i32,
        top: i32,
        width: i32,
        inside: i32,
        w: i32,
    ) -> i32 {
        let a = &self.advanced;
        let row = self.v(dt::CONTROL_MIN);
        let gap = self.grid_gutter(w);
        let mut y = top + self.panel_header_height(a.topology_frame, w);
        // Use measured two-column fields when they fit; reading/tab order
        // is identical when stacked at high text scale.
        let fields = [
            (a.topology_display_label, a.topology_display),
            (a.topology_mode_label, a.topology_mode),
        ];
        if let Some([left, right]) = Grid::new(w, gap).two_up(self.v(240)) {
            let mut bottom = y;
            for ((caption, field), column) in fields.into_iter().zip([left, right]) {
                let next = self.field_label(l, caption, inside + column.x, y, column.width);
                l.place(field, inside + column.x, next, column.width, self.v(240));
                bottom = bottom.max(next + row);
            }
            y = bottom + self.px(dt::ROW_GAP);
        } else {
            for (caption, field) in fields {
                y = self.field_label(l, caption, inside, y, w);
                l.place(field, inside, y, w, self.v(240));
                y += row + self.px(dt::ROW_GAP);
            }
        }
        if combo_index(a.topology_mode) == Some(1) {
            y = self.field_label(l, a.topology_source_label, inside, y, w);
            y = self.field_row(l, a.topology_source, a.topology_preview, inside, y, w, true);
        } else {
            l.place(
                a.topology_preview,
                inside,
                y,
                self.button_width(a.topology_preview, self.v(144)).min(w),
                row,
            );
            y += row + self.px(dt::ROW_GAP);
        }
        let note = self.note_height(a.topology_note, 3 * dt::META.line, w);
        l.place(a.topology_note, inside, y, w, note);
        y += note + self.px(dt::ROW_GAP);
        let buttons = [
            a.topology_pc_only,
            a.topology_external_only,
            a.topology_extend_all,
        ];
        let widths = buttons.map(|h| self.button_width(h, self.v(128)));
        if widths.iter().sum::<i32>() + 2 * gap <= w {
            let mut offset = 0;
            for (button, width) in buttons.into_iter().zip(widths) {
                l.place(button, inside + offset, y, width, row);
                offset += width + gap;
            }
            y += row + self.px(dt::RELATED);
        } else {
            for button in buttons {
                l.place(button, inside, y, w, row);
                y += row + self.px(dt::RELATED);
            }
        }
        l.place(a.topology_frame, x, top, width, y - top);
        y + self.px(dt::SECTION_GAP)
    }

    fn update_advanced_controls(&self) {
        self.update_topology_controls();
        enable(self.map_primary, self.map_primary_target().is_some());
        enable(
            self.devices.refresh,
            self.layout_state == LayoutState::Idle && self.devices.pending.is_none(),
        );

        let idle = self.layout_state == LayoutState::Idle;
        self.update_selection_controls();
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
    }

    // A pair of independent preference panels shares one grid row when
    // measured headings and the text-scaled card floors both fit.
    // Otherwise retain the vertical reading and keyboard order.
    fn layout_preference_pair(
        &self,
        l: &mut PositionBatch,
        x: i32,
        top: i32,
        width: i32,
        first: (HWND, fn(&Self, &mut PositionBatch, i32, i32, i32) -> i32),
        second: (HWND, fn(&Self, &mut PositionBatch, i32, i32, i32) -> i32),
    ) -> i32 {
        let pad = self.px(dt::PANEL_INSET).min(width / 5);
        let columns = if width >= self.px(840) {
            Grid::new(width, self.px(dt::GUTTER)).two_up(self.v(400))
        } else {
            None
        };
        if let Some([left, right]) = columns {
            let left_w = (left.width - 2 * pad).max(0);
            let right_w = (right.width - 2 * pad).max(0);
            let headings_fit = self
                .text_size(first.0, &read_control_caption(first.0), None)
                .cx
                <= left_w
                && self
                    .text_size(second.0, &read_control_caption(second.0), None)
                    .cx
                    <= right_w;
            if headings_fit {
                let left_x = x + left.x;
                let right_x = x + right.x;
                let bottom = first.1(self, l, top, left_x + pad, left_w).max(second.1(
                    self,
                    l,
                    top,
                    right_x + pad,
                    right_w,
                ));
                l.place(first.0, left_x, top, left.width, bottom - top);
                l.place(second.0, right_x, top, right.width, bottom - top);
                return bottom + self.px(dt::SECTION_GAP);
            }
        }
        let w = (width - 2 * pad).max(0);
        let mut y = top;
        for (frame, body) in [first, second] {
            let bottom = body(self, l, y, x + pad, w);
            l.place(frame, x, y, width, bottom - y);
            y = bottom + self.px(dt::SECTION_GAP);
        }
        y
    }

    fn layout_display_extras(
        &self,
        l: &mut PositionBatch,
        x: i32,
        top: i32,
        width: i32,
        inside: i32,
        w: i32,
    ) -> i32 {
        let a = &self.advanced;
        let y = self.layout_preference_pair(
            l,
            x,
            top,
            width,
            (a.layout_frame, Self::layout_saved_body),
            (a.shortcut_frame, Self::layout_shortcut_body),
        );
        let bottom = self.layout_mode_body(l, y, inside, w);
        l.place(a.mode_frame, x, y, width, bottom - y);
        bottom + self.px(dt::SECTION_GAP)
    }

    fn layout_saved_body(&self, l: &mut PositionBatch, top: i32, inside: i32, w: i32) -> i32 {
        let a = &self.advanced;
        let row = self.v(dt::CONTROL_MIN);
        let mut y = top + self.panel_header_height(a.layout_frame, w);
        y = self.field_label(l, a.profile_name_label, inside, y, w);
        y = self.field_row(l, a.profile_name, a.profile_save, inside, y, w, false);
        y = self.field_label(l, a.profile_choice_label, inside, y, w);
        y = self.field_row(l, a.profile_choice, a.profile_restore, inside, y, w, true);
        l.place(
            a.profile_remove,
            inside,
            y,
            self.button_width(a.profile_remove, self.v(110)).min(w),
            row,
        );
        y += row + self.px(dt::RELATED);
        let note_h = self.note_height(a.profile_note, 2 * dt::META.line + dt::RELATED, w);
        l.place(a.profile_note, inside, y, w, note_h);
        y += note_h + self.px(dt::RELATED);
        y
    }
    fn layout_shortcut_body(&self, l: &mut PositionBatch, top: i32, inside: i32, w: i32) -> i32 {
        let a = &self.advanced;
        let row = self.v(dt::CONTROL_MIN);
        let mut y = top + self.panel_header_height(a.shortcut_frame, w);
        y = self.field_label(l, a.hotkey_action_label, inside, y, w);
        l.place(a.hotkey_action, inside, y, w, self.v(240));
        y += row + self.px(dt::ROW_GAP);
        y = self.field_label(l, a.hotkey_chord_label, inside, y, w);
        y = self.field_row(l, a.hotkey_chord, a.hotkey_save, inside, y, w, false);
        let note_h = self.note_height(a.hotkey_hint, 3 * dt::META.line, w);
        l.place(a.hotkey_hint, inside, y, w, note_h);
        y += note_h + self.px(dt::RELATED);
        y
    }
    fn layout_mode_body(&self, l: &mut PositionBatch, top: i32, inside: i32, w: i32) -> i32 {
        let a = &self.advanced;
        let row = self.v(dt::CONTROL_MIN);
        let mut y = top + self.panel_header_height(a.mode_frame, w);
        y = self.field_label(l, a.mode_display_label, inside, y, w);
        y = self.field_row(l, a.mode_display, a.mode_read, inside, y, w, true);
        y = self.field_label(l, a.mode_pick_label, inside, y, w);
        y = self.field_row(l, a.mode_pick, a.mode_preview, inside, y, w, true);
        l.place(
            a.make_primary,
            inside,
            y,
            self.button_width(a.make_primary, self.v(150)).min(w),
            row,
        );
        y += row + self.px(dt::RELATED);
        let note_h = self.note_height(a.mode_note, 3 * dt::META.line, w);
        l.place(a.mode_note, inside, y, w, note_h);
        y += note_h + self.px(dt::RELATED);
        y
    }

    fn layout_linked(
        &self,
        l: &mut PositionBatch,
        x: i32,
        top: i32,
        width: i32,
        inside: i32,
        w: i32,
    ) -> i32 {
        let a = &self.advanced;
        let row = self.v(dt::CONTROL_MIN);
        let gap = self.grid_gutter(w);
        let mut y = top + self.panel_header_height(a.linked_frame, w);
        let dim_w = self.button_width(a.dim_all, self.v(120));
        let bright_w = self.button_width(a.brighten_all, self.v(120));
        if w >= dim_w + bright_w + gap {
            let preferred = self.v(192).max(dim_w).max(bright_w);
            let available = (w - gap) / 2;
            let (left, right) = if available >= dim_w.max(bright_w) {
                let equal = preferred.min(available);
                (equal, equal)
            } else {
                (dim_w, bright_w)
            };
            l.place(a.dim_all, inside, y, left, row);
            l.place(a.brighten_all, inside + left + gap, y, right, row);
            y += row + self.px(dt::RELATED);
        } else {
            l.place(a.dim_all, inside, y, w, row);
            y += row + self.px(dt::RELATED);
            l.place(a.brighten_all, inside, y, w, row);
            y += row + self.px(dt::RELATED);
        }
        let note_h = self.note_height(a.linked_note, 2 * dt::META.line + dt::RELATED, w);
        l.place(a.linked_note, inside, y, w, note_h);
        y += note_h + self.px(dt::RELATED);
        l.place(a.linked_frame, x, top, width, y - top);
        y + self.px(dt::SECTION_GAP)
    }

    fn layout_presets_body(&self, l: &mut PositionBatch, top: i32, inside: i32, w: i32) -> i32 {
        let a = &self.advanced;
        let row = self.v(dt::CONTROL_MIN);
        let mut y = top + self.panel_header_height(a.preset_frame, w);
        y = self.field_label(l, a.preset_name_label, inside, y, w);
        y = self.field_row(l, a.preset_name, a.preset_save, inside, y, w, false);
        y = self.field_label(l, a.preset_pick_label, inside, y, w);
        y = self.field_row(l, a.preset_pick, a.preset_apply, inside, y, w, true);
        l.place(
            a.preset_remove,
            inside,
            y,
            self.button_width(a.preset_remove, self.v(110)).min(w),
            row,
        );
        y += row + self.px(dt::RELATED);
        let note_h = self.note_height(a.preset_note, 3 * dt::META.line, w);
        l.place(a.preset_note, inside, y, w, note_h);
        y += note_h + self.px(dt::RELATED);
        y
    }
    fn layout_ddc_body(&self, l: &mut PositionBatch, top: i32, inside: i32, w: i32) -> i32 {
        let a = &self.advanced;
        let mut y = top + self.panel_header_height(a.ddc_frame, w);
        y = self.field_label(l, a.ddc_display_label, inside, y, w);
        y = self.field_row(l, a.ddc_display, a.ddc_read, inside, y, w, true);
        y = self.field_label(l, a.ddc_input_label, inside, y, w);
        y = self.field_row(l, a.ddc_input, a.ddc_input_set, inside, y, w, true);
        y = self.field_label(l, a.ddc_color_label, inside, y, w);
        y = self.field_row(l, a.ddc_color, a.ddc_color_set, inside, y, w, true);
        let note_h = self.note_height(a.ddc_note, 3 * dt::META.line, w);
        l.place(a.ddc_note, inside, y, w, note_h);
        y += note_h + self.px(dt::RELATED);
        y
    }
    fn device_card_body(
        &self,
        l: &mut PositionBatch,
        card: &DeviceCard,
        x: i32,
        top: i32,
        width: i32,
    ) -> i32 {
        let pad = self.px(dt::PANEL_INSET).min(width / 5);
        let inside = x + pad;
        let w = (width - 2 * pad).max(0);
        let mut y = top + self.panel_header_height(card.frame, w);
        let detail_h = self.v(dt::META.line).max(
            self.text_size(card.detail, &read_control_caption(card.detail), Some(w))
                .cy,
        );
        l.place(card.detail, inside, y, w, detail_h);
        y += detail_h + self.px(dt::RELATED);
        let battery_h = self.v(dt::VALUE.line).max(
            self.text_size(card.battery, &read_control_caption(card.battery), Some(w))
                .cy,
        );
        l.place(card.battery, inside, y, w, battery_h);
        y += battery_h;
        if let Some(bar) = card.bar {
            y += self.px(dt::RELATED);
            l.place(bar, inside, y, w, self.px(dt::ROW_GAP));
            y += self.px(dt::ROW_GAP);
        }
        y += self.px(dt::RELATED);
        l.place(card.taskbar_toggle, inside, y, w, self.v(dt::CONTROL_MIN));
        y + self.v(dt::CONTROL_MIN) + self.px(dt::PANEL_INSET)
    }

    fn peripheral_summary_height(&self, w: i32) -> i32 {
        let d = &self.devices;
        self.v(dt::BODY.line)
            .max(self.text_size(d.summary, &d.snapshot.summary(), Some(w)).cy)
            .max(
                self.text_size(
                    d.summary,
                    "Checking peripherals… previous readings shown.",
                    Some(w),
                )
                .cy,
            )
            .max(
                self.text_size(d.summary, &read_control_caption(d.summary), Some(w))
                    .cy,
            )
    }

    fn layout_peripherals(
        &self,
        l: &mut PositionBatch,
        x: i32,
        top: i32,
        width: i32,
        inside: i32,
        w: i32,
    ) -> i32 {
        let d = &self.devices;
        let mut y = top + self.panel_header_height(d.frame, w);
        let row = self.v(dt::CONTROL_MIN);
        let gap = self.grid_gutter(w);
        let action_w = self.button_width(d.refresh, self.v(144));
        let grid = Grid::new(w, gap);
        match grid.split_field(self.v(168), action_w) {
            FieldRow::Inline { field, action } => {
                let h = self.peripheral_summary_height(field.width);
                l.place(d.summary, inside + field.x, y, field.width, h);
                l.place(d.refresh, inside + action.x, y, action.width, row);
                y += h.max(row) + self.px(dt::RELATED);
            }
            FieldRow::Stacked { .. } => {
                let h = self.peripheral_summary_height(w);
                l.place(d.summary, inside, y, w, h);
                y += h + self.px(dt::RELATED);
                l.place(d.refresh, inside, y, w, row);
                y += row + self.px(dt::RELATED);
            }
        }
        let checked_h = self
            .v(dt::META.line)
            .max(
                self.text_size(
                    d.last_checked,
                    "Last checked: less than a minute ago",
                    Some(w),
                )
                .cy,
            )
            .max(
                self.text_size(
                    d.last_checked,
                    &read_control_caption(d.last_checked),
                    Some(w),
                )
                .cy,
            );
        l.place(d.last_checked, inside, y, w, checked_h);
        y += checked_h + self.px(dt::RELATED);
        let widget_h = self
            .v(dt::META.line)
            .max(
                self.text_size(
                    d.widget_status,
                    "Taskbar battery hidden: Windows did not report enough taskbar controls to verify a free space.",
                    Some(w),
                )
                .cy,
            )
            .max(
                self.text_size(
                    d.widget_status,
                    &read_control_caption(d.widget_status),
                    Some(w),
                )
                .cy,
            );
        l.place(d.widget_status, inside, y, w, widget_h);
        y += widget_h + self.px(dt::RELATED);
        // Three explicit local preference actions, with measured compact
        // stacking rather than truncating captions at large system text.
        let selection_buttons = [d.taskbar_toggle, d.selection_auto, d.selection_clear];
        let button_min = self
            .text_size(d.taskbar_toggle, "Show battery", None)
            .cx
            .max(self.text_size(d.taskbar_toggle, "Hide battery", None).cx)
            + self.px(dt::PANEL_INSET);
        let button_min = button_min.max(
            selection_buttons
                .iter()
                .map(|&h| self.button_width(h, self.px(112)))
                .max()
                .unwrap_or(0),
        );
        if w >= button_min.saturating_mul(3) + gap.saturating_mul(2) {
            for (i, h) in selection_buttons.into_iter().enumerate() {
                let col = Grid::new(w, gap).span(i as u8 * 8, 8);
                l.place(h, inside + col.x, y, col.width, row);
            }
            y += row + self.px(dt::RELATED);
        } else {
            for h in selection_buttons {
                l.place(h, inside, y, w, row);
                y += row + self.px(dt::RELATED);
            }
        }
        // Visibility, pinning and placement are distinct choices. Stack
        // measured controls at narrow widths or large Windows text scale.
        let placement_buttons = [d.floating_toggle, d.tray_settings, d.retry_strip];
        let placement_min = placement_buttons
            .iter()
            .map(|&h| self.button_width(h, self.px(112)))
            .max()
            .unwrap_or(0);
        if w >= placement_min.saturating_mul(3) + gap.saturating_mul(2) {
            for (i, h) in placement_buttons.into_iter().enumerate() {
                let col = Grid::new(w, gap).span(i as u8 * 8, 8);
                l.place(h, inside + col.x, y, col.width, row);
            }
            y += row + self.px(dt::RELATED);
        } else {
            for h in placement_buttons {
                l.place(h, inside, y, w, row);
                y += row + self.px(dt::RELATED);
            }
        }
        let selection_h = self
            .v(dt::META.line)
            .max(
                self.text_size(
                    d.selection_status,
                    "12 picks saved · 12 not in list",
                    Some(w),
                )
                .cy,
            )
            .max(
                self.text_size(
                    d.selection_status,
                    &read_control_caption(d.selection_status),
                    Some(w),
                )
                .cy,
            );
        l.place(d.selection_status, inside, y, w, selection_h);
        y += selection_h + self.px(dt::RELATED);
        let note_h = self.v(dt::META.line).max(
            self.text_size(d.note, &read_control_caption(d.note), Some(w))
                .cy,
        );
        l.place(d.note, inside, y, w, note_h);
        y += note_h + self.px(dt::RELATED);
        for (handle, longest) in [
            (
                d.native_diagnostic,
                "Native icon: Windows accepted notification icon; location not reported (check hidden icons). Strip: no confirmed free space.",
            ),
            (
                d.battery_diagnostic,
                "Battery diagnostic: enabled · custom 64 · previous readings / scan pending",
            ),
            (
                d.window_diagnostic,
                "Window refresh: deferred · display settings or preview in progress",
            ),
        ] {
            let h = self
                .v(dt::META.line)
                .max(self.text_size(handle, longest, Some(w)).cy)
                .max(
                    self.text_size(handle, &read_control_caption(handle), Some(w))
                        .cy,
                );
            l.place(handle, inside, y, w, h);
            y += h + self.px(dt::MICRO);
        }
        y += self.px(dt::PANEL_INSET);
        l.place(d.frame, x, top, width, y - top);
        y += self.px(dt::SECTION_GAP);
        let columns = if width >= self.px(840) {
            Grid::new(width, self.px(dt::GUTTER)).two_up(self.v(400))
        } else {
            None
        };
        let mut i = 0;
        while i < d.cards.len() {
            let card = &d.cards[i];
            if let (Some([left, right]), Some(next)) = (columns, d.cards.get(i + 1)) {
                let left_x = x + left.x;
                let right_x = x + right.x;
                let bottom = self
                    .device_card_body(l, card, left_x, y, left.width)
                    .max(self.device_card_body(l, next, right_x, y, right.width));
                l.place(card.frame, left_x, y, left.width, bottom - y);
                l.place(next.frame, right_x, y, right.width, bottom - y);
                y = bottom + self.px(dt::SECTION_GAP);
                i += 2;
            } else {
                let bottom = self.device_card_body(l, card, x, y, width);
                l.place(card.frame, x, y, width, bottom - y);
                y = bottom + self.px(dt::SECTION_GAP);
                i += 1;
            }
        }
        y
    }

    fn peripheral_reading_fresh(&self) -> bool {
        matches!(self.devices.snapshot.state, ScanState::Ready)
            && self.devices.snapshot.source_fresh_at(Instant::now())
            && self
                .devices
                .checked_at
                .is_some_and(|t| t.elapsed().as_millis() < u128::from(PERIPHERALS_POLL_MS))
    }

    fn battery_tray_enabled(&self) -> bool {
        #[cfg(test)]
        if self.battery_preference.is_none() {
            return self.mock_battery_enabled;
        }
        self.battery_preference
            .as_ref()
            .is_some_and(Preference::enabled)
    }

    fn floating_strip_enabled(&self) -> bool {
        #[cfg(test)]
        if self.floating_preference.is_none() {
            return self.mock_floating_enabled;
        }
        self.floating_preference
            .as_ref()
            .is_some_and(Preference::enabled)
    }

    fn toggle_floating_strip(&mut self) {
        let enabled = !self.floating_strip_enabled();
        if self.floating_load_failed {
            self.set_status("Floating strip preference unavailable.");
            return;
        }
        let result = match self.floating_preference.as_mut() {
            Some(pref) => pref.set(enabled),
            #[cfg(test)]
            None => {
                self.mock_floating_enabled = enabled;
                Ok(())
            }
            #[cfg(not(test))]
            None => Err("Floating strip preference could not be read.".into()),
        };
        if let Err(e) = result {
            self.set_status(&e);
            return;
        }
        self.update_taskbar_widget();
        self.update_selection_controls();
        if self.advanced.page == Page::Devices {
            self.reflow();
        }
        self.set_status(if enabled {
            "Floating strip enabled. If no safe taskbar gap exists, the strip may cover a small part of the desktop above the taskbar."
        } else {
            "Floating strip disabled. The native notification icon remains available."
        });
    }

    fn widget_preference_ready(&self) -> bool {
        // Missing files load defaults, but corrupt/future settings are NOT
        // authorization to publish a different device. Fail closed when
        // either load fails; Devices itself still supports manual scans.
        !self.preference_load_failed
            && !self.selection_load_failed
            && self.battery_tray_enabled()
            && !matches!(&self.devices.selection, Selection::Custom(picks) if picks.is_empty())
    }

    fn ensure_taskbar_widget(&mut self) {
        // Constructor failures used to be written only into the startup
        // footer and immediately erased by Refresh. Retry only when explicitly
        // enabled and a meaningful user/system event occurs, never every poll.
        #[cfg(not(test))]
        if self.taskbar_widget.is_none()
            && self.widget_preference_ready()
            && self.devices.refresh_gate.allows_polling()
        {
            match TaskbarWidget::new(self.hwnd, SHOW_DEVICES_FROM_WIDGET) {
                Ok(widget) => {
                    self.taskbar_widget = Some(widget);
                    self.widget_creation_error = false;
                    self.update_taskbar_widget();
                }
                Err(_) => self.widget_creation_error = true,
            }
        }
    }

    fn widget_enabled(&self) -> bool {
        self.devices.refresh_gate.allows_polling()
            && self.widget_preference_ready()
            && self.taskbar_widget.is_some()
    }

    fn update_selection_controls(&self) {
        let d = &self.devices;
        let editable = self.layout_state == LayoutState::Idle;
        let have_store =
            !self.selection_load_failed && (self.selection_store.is_some() || cfg!(test));
        // When picks cannot be read, disabling an already enabled global
        // preference is still allowed, but new activation is not.
        let can_toggle = !self.preference_load_failed
            && (self.battery_preference.is_some() || cfg!(test))
            && (!self.selection_load_failed || self.battery_tray_enabled());
        set_text(
            d.taskbar_toggle,
            if self.preference_load_failed {
                "Unavailable"
            } else if self.battery_tray_enabled() {
                "Hide battery"
            } else {
                "Show battery"
            },
        );
        self.annotate(
            d.taskbar_toggle,
            if self.preference_load_failed {
                "Taskbar battery preference unavailable"
            } else if self.battery_tray_enabled() {
                "Hide battery on taskbar"
            } else {
                "Show battery on taskbar"
            },
        );
        self.annotate(
            d.selection_auto,
            "Automatically show the device with the lowest battery",
        );
        self.annotate(d.selection_clear, "Clear saved taskbar device picks");
        enable(d.taskbar_toggle, editable && can_toggle);
        set_text(
            d.floating_toggle,
            if self.floating_load_failed {
                "Unavailable"
            } else if self.floating_strip_enabled() {
                "Float: On"
            } else {
                "Float: Off"
            },
        );
        self.annotate(d.floating_toggle, "Allow a separate readable battery strip above the taskbar when no free taskbar gap is available");
        enable(
            d.floating_toggle,
            editable
                && !self.floating_load_failed
                && (self.floating_preference.is_some() || cfg!(test)),
        );
        self.annotate(
            d.tray_settings,
            "Open Windows taskbar icon settings to choose visible notification icons",
        );
        self.annotate(
            d.retry_strip,
            "Retry safe placement of the battery percentage strip without rereading devices",
        );
        enable(d.tray_settings, editable);
        enable(d.retry_strip, editable && self.widget_preference_ready());
        enable(
            d.selection_auto,
            editable && have_store && !d.selection.is_auto(),
        );
        let status = if self.selection_load_failed {
            "Saved picks unavailable. Restart to retry.".to_owned()
        } else {
            match &d.selection {
                Selection::Auto => "Auto pick: lowest battery".to_owned(),
                Selection::Custom(picks) => {
                    let present = d
                        .snapshot
                        .devices
                        .iter()
                        .filter(|device| d.selection.includes(&d.snapshot, device))
                        .count();
                    if picks.is_empty() {
                        "No devices picked".to_owned()
                    } else {
                        format!(
                            "{} picks saved · {} not in list",
                            picks.len(),
                            picks.len().saturating_sub(present)
                        )
                    }
                }
            }
        };
        enable(
            d.selection_clear,
            editable
                && have_store
                && !matches!(&d.selection, Selection::Custom(picks) if picks.is_empty()),
        );
        set_text(d.selection_status, &status);
        for card in &d.cards {
            if let Some(device) = d
                .snapshot
                .devices
                .iter()
                .find(|device| device.identity() == card.identity)
            {
                let included = d.selection.includes(&d.snapshot, device);
                set_text(
                    card.taskbar_toggle,
                    if self.selection_load_failed {
                        "Unavailable"
                    } else if included {
                        "Hide device"
                    } else if device.source.is_ghub_query() {
                        "Use G HUB"
                    } else {
                        "Show device"
                    },
                );
                self.annotate(
                    card.taskbar_toggle,
                    &if self.selection_load_failed {
                        format!("Taskbar picks unavailable for {}", device.name)
                    } else {
                        format!(
                            "{} {} {}",
                            if included { "Hide" } else { "Show" },
                            device.name,
                            if included {
                                "from taskbar"
                            } else {
                                "on taskbar"
                            }
                        )
                    },
                );
                enable(card.taskbar_toggle, editable && have_store);
            } else {
                enable(card.taskbar_toggle, false);
            }
        }
    }

    fn change_taskbar_selection(&mut self, next: Selection) {
        if self.devices.selection == next {
            return;
        }
        let result = match self.selection_store.as_mut() {
            Some(store) => store.set(next.clone()),
            #[cfg(test)]
            None => Ok(()),
            #[cfg(not(test))]
            None => {
                Err("Taskbar picks could not be loaded. Restart the dashboard to retry.".into())
            }
        };
        if let Err(e) = result {
            self.set_status(&e);
            return;
        }
        self.devices.selection = next;
        self.ensure_taskbar_widget();
        self.update_selection_controls();
        self.update_taskbar_widget();
        self.sync_widget_timer();
        self.sync_peripheral_polling();
        if self.advanced.page == Page::Devices {
            self.reflow();
        }
    }

    fn open_tray_settings(&mut self) {
        if self.layout_state != LayoutState::Idle {
            self.set_status("Finish the display preview first.");
            return;
        }
        // The user explicitly chooses the OS preference. No app writes a
        // private Shell setting or simulates pinning.
        // https://learn.microsoft.com/windows/apps/develop/launch/launch-settings-app
        #[cfg(not(test))]
        let launched = unsafe {
            ShellExecuteW(
                self.hwnd,
                w!("open"),
                w!("ms-settings:taskbar"),
                null(),
                null(),
                SW_SHOWNORMAL,
            )
        } as isize
            > 32;
        #[cfg(test)]
        let launched = true;
        if launched {
            self.set_status("In Windows taskbar settings, enable the battery icon under Other system tray icons.");
        } else {
            self.set_status(
                "Could not open taskbar settings. Right-click the Windows taskbar to open them.",
            );
        }
    }

    fn retry_battery_strip(&mut self) {
        if self.layout_state != LayoutState::Idle || !self.widget_preference_ready() {
            self.set_status("Enable battery display and choose a device first.");
            return;
        }
        self.ensure_taskbar_widget();
        if let Some(widget) = self.taskbar_widget.as_mut() {
            widget.taskbar_created();
            self.sync_widget_timer();
            self.set_status(
                "Checking for a safe taskbar strip position. No new device scan required.",
            );
        } else {
            #[cfg(test)]
            {
                self.set_status(
                    "Checking for a safe taskbar strip position. No new device scan required.",
                );
            }
            #[cfg(not(test))]
            self.set_status(
                "Could not initialize the battery widget. Reopen the dashboard to retry.",
            );
        }
    }

    fn device_selection_command(&mut self, wparam: WPARAM, source: HWND) {
        if (wparam >> 16) as u16 != BN_CLICKED as u16
            || self.layout_state != LayoutState::Idle
            || self.advanced.page != Page::Devices
            || source.is_null()
            || unsafe { IsWindowEnabled(source) == 0 || IsWindowVisible(source) == 0 }
        {
            return;
        }
        let next = match wparam as u16 {
            DEVICES_TASKBAR if source == self.devices.taskbar_toggle => {
                self.toggle_peripheral_tray();
                return;
            }
            DEVICES_FLOAT if source == self.devices.floating_toggle => {
                self.toggle_floating_strip();
                return;
            }
            DEVICES_TRAY_SETTINGS if source == self.devices.tray_settings => {
                self.open_tray_settings();
                return;
            }
            DEVICES_RETRY_STRIP if source == self.devices.retry_strip => {
                self.retry_battery_strip();
                return;
            }
            DEVICES_AUTO if source == self.devices.selection_auto => Ok(Selection::Auto),
            DEVICES_CLEAR if source == self.devices.selection_clear => {
                Ok(Selection::Custom(Vec::new()))
            }
            DEVICE_TASKBAR_TOGGLE => {
                let Some(card) = self
                    .devices
                    .cards
                    .iter()
                    .find(|card| card.taskbar_toggle == source)
                else {
                    return;
                };
                let Some(device) = self
                    .devices
                    .snapshot
                    .devices
                    .iter()
                    .find(|device| device.identity() == card.identity)
                else {
                    return;
                };
                self.devices
                    .selection
                    .toggled(&self.devices.snapshot, device)
            }
            _ => return,
        };
        match next {
            Ok(next) => self.change_taskbar_selection(next),
            Err(e) => self.set_status(&e),
        }
    }

    fn update_widget_status(&self) {
        let text = if self
            .taskbar_widget
            .as_ref()
            .is_some_and(TaskbarWidget::cleanup_pending)
        {
            self.taskbar_widget
                .as_ref()
                .expect("pending cleanup")
                .availability()
        } else if self.preference_load_failed {
            "Taskbar battery preference unavailable. Widget hidden."
        } else if self.selection_load_failed {
            "Taskbar picks unavailable. Widget hidden."
        } else if !self.battery_tray_enabled() {
            "Taskbar battery: Off"
        } else if matches!(&self.devices.selection, Selection::Custom(picks) if picks.is_empty()) {
            "Taskbar battery: enabled, no devices picked. Choose Auto pick or Show device."
        } else if let Some(widget) = self.taskbar_widget.as_ref() {
            widget.availability()
        } else if self.widget_creation_error {
            "Taskbar battery: icon setup failed. Reopen the dashboard to retry."
        } else {
            "Taskbar battery is unavailable on this Windows session."
        };
        set_text(self.devices.widget_status, text);
        let native = if let Some(widget) = self.taskbar_widget.as_ref() {
            widget.diagnostics()
        } else if self.widget_creation_error {
            "Native icon: initialization failed; no registration confirmed.".into()
        } else {
            "Native icon: not initialized.".into()
        };
        set_text(self.devices.native_diagnostic, &native);
        let preference = if self.preference_load_failed {
            "unavailable"
        } else if self.battery_tray_enabled() {
            "enabled"
        } else {
            "off"
        };
        let selection = if self.selection_load_failed {
            "picks unavailable".into()
        } else {
            match &self.devices.selection {
                Selection::Auto => "auto pick".into(),
                Selection::Custom(picks) => format!("custom {} picks", picks.len()),
            }
        };
        let scan = if self.devices.pending.is_some() {
            "scan pending"
        } else if self.peripheral_reading_fresh() {
            "current battery reading"
        } else if self.devices.checked_at.is_some() {
            "previous reading / unavailable"
        } else {
            "no current reading"
        };
        set_text(
            self.devices.battery_diagnostic,
            &format!("Battery diagnostic: {preference} · {selection} · {scan}"),
        );
    }

    fn sync_widget_timer(&mut self) {
        let enabled = self.widget_enabled();
        if let Some(widget) = self.taskbar_widget.as_mut() {
            widget.refresh_anchor(enabled);
        }
        let timer_needed = enabled
            || self
                .taskbar_widget
                .as_ref()
                .is_some_and(TaskbarWidget::cleanup_pending);
        if timer_needed && !self.widget_timer_running {
            self.widget_timer_running =
                unsafe { SetTimer(self.hwnd, WIDGET_TIMER, WIDGET_POLL_MS, None) } != 0;
        } else if !timer_needed && self.widget_timer_running {
            self.widget_timer_running = false;
            unsafe {
                KillTimer(self.hwnd, WIDGET_TIMER);
            }
        }
        self.sync_peripheral_freshness_timer();
        // Hidden pages don't need their diagnostics rewritten every tick.
        // show()/switch_page() update them whenever Devices becomes visible.
        if self.advanced.page == Page::Devices
            && unsafe { IsWindowVisible(self.hwnd) != 0 && IsIconic(self.hwnd) == 0 }
        {
            self.update_widget_status();
        }
    }

    fn sync_peripheral_freshness_timer(&mut self) {
        let needed = self.devices.polling && !self.widget_timer_running;
        if needed && !self.peripheral_freshness_timer_running {
            self.peripheral_freshness_timer_running =
                unsafe { SetTimer(self.hwnd, PERIPHERAL_FRESHNESS_TIMER, WIDGET_POLL_MS, None) }
                    != 0;
        } else if !needed && self.peripheral_freshness_timer_running {
            self.peripheral_freshness_timer_running = false;
            unsafe {
                KillTimer(self.hwnd, PERIPHERAL_FRESHNESS_TIMER);
            }
        }
    }

    fn peripheral_freshness_tick(&mut self) {
        if self.peripheral_interest() {
            self.expire_peripheral_readings();
            if self.devices.refresh_gate.request_waiting() {
                self.request_peripherals();
            }
        }
    }

    fn peripheral_interest(&self) -> bool {
        self.devices.refresh_gate.allows_polling()
            && (self.widget_enabled()
                || (self.advanced.page == Page::Devices
                    && unsafe { IsWindowVisible(self.hwnd) != 0 && IsIconic(self.hwnd) == 0 }))
    }

    // A system topology or power transition invalidates the evidence, not
    // just the next poll timestamp: reject in-flight old-generation results
    // immediately and mark existing live cards/widget as stale. No blocking
    // hardware work or re-pairing takes place here.
    fn invalidate_peripheral_inventory(&mut self) {
        let checked = self.devices.checked_at.take().is_some();
        let canceled = self.devices.pending.take().is_some();
        if canceled {
            if self.window_refresh_peripheral.take().is_some() {
                self.set_window_refresh_status("skipped · battery inventory changed");
            }
            self.devices.generation = self.devices.generation.wrapping_add(1);
            self.worker.submit(Command::CancelPeripherals);
        }
        if checked || canceled {
            self.expire_peripheral_readings();
            self.update_peripheral_text();
            self.update_advanced_controls();
        }
    }

    fn peripheral_topology_changed(&mut self) {
        let interested = self.peripheral_interest();
        if self.devices.refresh_gate.topology_changed(interested) {
            self.invalidate_peripheral_inventory();
            // The already-running one-second freshness tick consumes one
            // pending intent. A burst of DBT_DEVNODES_CHANGED broadcasts can
            // therefore never enqueue one hardware scan per message.
        }
    }

    fn peripheral_suspend(&mut self) {
        self.devices.refresh_gate.suspend();
        self.invalidate_peripheral_inventory();
        self.sync_widget_timer();
        self.sync_peripheral_polling();
    }

    fn peripheral_resume(&mut self) {
        self.devices.refresh_gate.resume();
        self.ensure_taskbar_widget();
        self.invalidate_peripheral_inventory();
        // Even without a matching suspend message, do not reuse the old
        // taskbar accessory geometry or pre-resume battery report.
        if let Some(widget) = self.taskbar_widget.as_mut() {
            widget.taskbar_created();
        }
        self.sync_widget_timer();
        // Newly active interest resumes one scan. Already-open polling
        // marks a pending refresh for the next freshness tick instead.
        let interested = self.peripheral_interest();
        self.devices.refresh_gate.topology_changed(interested);
        self.sync_peripheral_polling();
    }

    fn sync_peripheral_polling(&mut self) {
        let interested = self.peripheral_interest();
        if interested && !self.devices.polling {
            self.devices.polling = true;
            unsafe {
                SetTimer(self.hwnd, PERIPHERALS_TIMER, PERIPHERALS_POLL_MS, None);
                // Poll cadence starts before a potentially slow device result.
                // Independent freshness is needed only if there is no widget tick.
            }
            if self.advanced.page == Page::Devices && self.devices.dirty {
                self.rebuild_device_cards_preserving_focus();
            }
            self.request_peripherals();
        } else if !interested {
            self.devices.refresh_gate.clear_request();
            if self.devices.polling {
                self.devices.polling = false;
                unsafe {
                    KillTimer(self.hwnd, PERIPHERALS_TIMER);
                }
                // A stopped session cannot establish current readings on reopen.
                // Discard suspended data (distinct from a failed active scan).
                self.devices.snapshot = PeripheralSnapshot::default();
                self.devices.checked_at = None;
                self.devices.dirty = true;
                self.update_peripheral_text();
                self.update_taskbar_widget();
            }
            if self.devices.pending.take().is_some() {
                if self.window_refresh_peripheral.take().is_some() {
                    self.set_window_refresh_status("skipped · battery scan canceled");
                }
                self.devices.generation = self.devices.generation.wrapping_add(1);
                self.worker.submit(Command::CancelPeripherals);
                self.update_peripheral_text();
            }
        }
        self.sync_peripheral_freshness_timer();
    }

    fn request_peripherals(&mut self) {
        if !self.peripheral_interest() || self.devices.pending.is_some() {
            return;
        }
        let combined = self.advanced.page == Page::Devices && self.window_refresh_due.is_some();
        if combined {
            self.cancel_window_refresh();
        }
        self.devices.refresh_gate.clear_request();
        self.devices.generation = self.devices.generation.wrapping_add(1);
        let generation = self.devices.generation;
        self.devices.pending = Some(generation);
        if combined {
            self.window_refresh_peripheral = Some(generation);
            self.set_window_refresh_status("reading batteries · combined with device refresh");
        }
        self.worker.submit(Command::ReadPeripherals { generation });
        self.update_peripheral_text();
        self.update_taskbar_widget();
        self.update_advanced_controls();
    }

    fn update_peripheral_text(&self) {
        let d = &self.devices;
        let summary = if d.pending.is_some() {
            if d.snapshot.devices.is_empty() {
                "Checking peripherals…".into()
            } else if self.peripheral_reading_fresh() {
                "Checking peripherals… previous readings shown.".into()
            } else {
                "Checking peripherals… previous readings are outdated.".into()
            }
        } else if matches!(d.snapshot.state, ScanState::Ready) && !self.peripheral_reading_fresh() {
            "Previous peripheral readings · refresh to update.".into()
        } else {
            d.snapshot.summary()
        };
        set_text(d.summary, &summary);
        let checked = if let Some(t) = d.checked_at {
            let seconds = t.elapsed().as_secs();
            if seconds < 60 {
                "Last checked: less than a minute ago".into()
            } else {
                format!("Last checked: {} min ago", seconds / 60)
            }
        } else if !d.snapshot.devices.is_empty() {
            "Last checked: before device change".into()
        } else {
            "Last checked: never".into()
        };
        set_text(d.last_checked, &checked);
        let note = match &d.snapshot.state {
            ScanState::Unsupported => {
                format!("No supported battery reports available. {PERIPHERAL_SOURCE_NOTE}")
            }
            ScanState::Error(e) => {
                format!("Read failed: {e}. Refresh to try again. {PERIPHERAL_SOURCE_NOTE}")
            }
            ScanState::Stale(e) => format!(
                "Read failed: {e}. Previous readings are out of date. {PERIPHERAL_SOURCE_NOTE}"
            ),
            _ => PERIPHERAL_SOURCE_NOTE.into(),
        };
        let note = if let Some(provider) = &d.snapshot.provider_note {
            format!("{note} {provider}")
        } else {
            note
        };
        set_text(d.note, &note);
        self.update_widget_status();
    }

    fn expire_peripheral_readings(&mut self) {
        if self.peripheral_reading_fresh() {
            return;
        }
        if self.widget_reading_fresh {
            self.update_taskbar_widget();
        }
        if self.advanced.page != Page::Devices
            || !self.devices.rendered_fresh
            || unsafe { IsWindowVisible(self.hwnd) == 0 || IsIconic(self.hwnd) != 0 }
        {
            return;
        }
        // A stalled scan must not leave a gauge implying a current value.
        // Rebuild once at the freshness transition, retaining the focused
        // device action by its stable key instead of a transient HWND.
        self.update_peripheral_text();
        self.rebuild_device_cards_preserving_focus();
    }

    /// A real device report can replace every card control. Restore focus
    /// by stable device identity (not the new native handle or list index).
    /// If the focused device disappeared, return to the Devices nav rather
    /// than unexpectedly selecting another device's action.
    fn rebuild_device_cards_preserving_focus(&mut self) {
        let focus = unsafe { GetFocus() };
        let remembered = self
            .devices
            .cards
            .iter()
            .find(|card| card.taskbar_toggle == focus)
            .map(|card| {
                (
                    card.identity.clone(),
                    self.revealed_content_focus() == Some(focus),
                )
            });
        self.rebuild_peripheral_cards();
        self.reflow();
        if let Some((identity, was_revealed)) = remembered {
            if self.advanced.page != Page::Devices
                || unsafe {
                    IsWindowVisible(self.hwnd) == 0
                        || IsIconic(self.hwnd) != 0
                        || GetActiveWindow() != self.hwnd
                }
            {
                return;
            }
            let matching = self
                .devices
                .cards
                .iter()
                .find(|card| card.identity == identity)
                .map(|card| card.taskbar_toggle)
                .filter(|&target| unsafe {
                    IsWindowVisible(target) != 0 && IsWindowEnabled(target) != 0
                });
            let target = matching.unwrap_or(self.advanced.nav[2]);
            unsafe {
                if IsWindowVisible(target) != 0 && IsWindowEnabled(target) != 0 {
                    // Restoring the already focused action is not a new Tab
                    // gesture. When the user manually scrolled away from it,
                    // preserve that scroll position instead of revealing it.
                    if !was_revealed && matching.is_some() {
                        SetPropW(target, w!("KaijuSkipFocusReveal"), 1usize as _);
                    }
                    SetFocus(target);
                    RemovePropW(target, w!("KaijuSkipFocusReveal"));
                }
            }
            if matching.is_some() && was_revealed && unsafe { GetFocus() } == target {
                self.reveal_focus(target);
            }
        }
    }

    fn update_taskbar_widget(&mut self) {
        let fresh = self.peripheral_reading_fresh();
        let floating = self.floating_strip_enabled();
        if let Some(widget) = self.taskbar_widget.as_mut() {
            widget.set_floating_preferred(floating);
            widget.update_selection(&self.devices.snapshot, &self.devices.selection, fresh);
            self.widget_reading_fresh = fresh;
        }
        self.update_widget_status();
    }

    fn startup_state(&self) -> Result<crate::startup::StartupState, String> {
        #[cfg(test)]
        {
            Ok(self.mock_startup_state)
        }
        #[cfg(not(test))]
        {
            crate::startup::state()
        }
    }

    fn toggle_startup(&mut self) {
        use crate::startup::StartupState;
        let result = self.startup_state().and_then(|previous| {
            let enabled = !previous.enabled();
            #[cfg(test)]
            {
                self.mock_startup_state = if enabled {
                    StartupState::Current
                } else {
                    StartupState::Off
                };
                Ok(self.mock_startup_state)
            }
            #[cfg(not(test))]
            {
                crate::startup::set_enabled(enabled)
            }
        });
        match result {
            Ok(StartupState::Current) => self.set_status("Launch at startup: on."),
            Ok(StartupState::Off) => self.set_status("Launch at startup: off."),
            Ok(StartupState::OtherCopy) => self.set_status("Startup uses another copy."),
            Err(error) => {
                // The tray menu may be used while the main window is
                // hidden; surface failures instead of silently dropping them.
                self.show();
                self.set_status(&error);
            }
        }
    }

    fn toggle_peripheral_tray(&mut self) {
        let enabled = !self.battery_tray_enabled();
        if enabled && self.selection_load_failed {
            self.set_status("Saved picks unavailable. Restart.");
            return;
        }
        if self.preference_load_failed {
            self.set_status("Battery preferences unavailable.");
            return;
        }
        let result = match self.battery_preference.as_mut() {
            Some(pref) => pref.set(enabled),
            #[cfg(test)]
            None => { self.mock_battery_enabled = enabled; Ok(()) },
            #[cfg(not(test))]
            None => Err("The taskbar battery preference could not be loaded. Restart the dashboard to retry.".into()),
        };
        if let Err(e) = result {
            self.set_status(&e);
            return;
        }
        self.ensure_taskbar_widget();
        self.update_taskbar_widget();
        self.sync_widget_timer();
        self.sync_peripheral_polling();
        self.update_selection_controls();
        if self.advanced.page == Page::Devices {
            self.reflow();
        }
        if enabled
            && matches!(&self.devices.selection, Selection::Custom(picks) if picks.is_empty())
        {
            self.set_status("Battery display enabled, but no devices selected. Choose Auto pick or Show device.");
        } else if enabled && self.taskbar_widget.is_none() {
            self.set_status(
                "Battery display enabled, but icon setup failed. Reopen the dashboard to retry.",
            );
        } else if enabled {
            self.set_status("Battery display enabled. See Devices for actual icon status; Windows controls notification-area placement.");
        } else {
            self.set_status("Taskbar battery disabled.");
        }
    }

    fn peripherals_result(&mut self, generation: u64, result: Result<PeripheralSnapshot, String>) {
        if self.devices.pending != Some(generation) {
            return;
        }
        if !self.peripheral_interest() {
            self.devices.pending = None;
            self.sync_peripheral_polling();
            return;
        }
        self.devices.pending = None;
        self.devices.checked_at = Some(Instant::now());
        let snapshot = match result {
            Ok(snapshot) => snapshot,
            Err(e) => PeripheralSnapshot::failed(Some(&self.devices.snapshot), e),
        };
        // A renewed source deadline must be stored, but identical visible
        // content should keep its native card handles and keyboard focus.
        self.devices.dirty |= !self.devices.snapshot.same_content(&snapshot);
        self.devices.snapshot = snapshot;
        if self.window_refresh_peripheral == Some(generation) {
            self.window_refresh_peripheral = None;
            self.set_window_refresh_status(
                if matches!(self.devices.snapshot.state, ScanState::Ready) {
                    "completed · battery reading"
                } else {
                    "completed · battery reading unavailable"
                },
            );
        }
        self.devices.dirty |= self.devices.rendered_fresh != self.peripheral_reading_fresh();
        self.update_peripheral_text();
        self.update_taskbar_widget();
        if self.advanced.page == Page::Devices && self.peripheral_interest() && self.devices.dirty {
            // Snapshot content changed, so this is structural reflow, not scrolling.
            self.rebuild_device_cards_preserving_focus();
        }
        self.update_advanced_controls();
    }

    fn rebuild_peripheral_cards(&mut self) {
        for card in std::mem::take(&mut self.devices.cards) {
            for h in card.handles() {
                self.clear_annotation(h);
                unsafe {
                    DestroyWindow(h);
                }
            }
        }
        let fresh = self.peripheral_reading_fresh();
        let stale = matches!(self.devices.snapshot.state, ScanState::Stale(_))
            || (matches!(self.devices.snapshot.state, ScanState::Ready) && !fresh);
        let mut cards = Vec::new();
        for device in &self.devices.snapshot.devices {
            let is_batteryhub = matches!(
                device.source,
                BatterySource::BatteryHubSnapshot | BatterySource::BatteryHubLastKnown
            );
            let last_known = device.source == BatterySource::BatteryHubLastKnown;
            let is_logitech = device.source.is_logitech();
            let estimated = device.source.is_estimate();
            let frame = group(self.content, &device.name);
            let detail = label(
                self.content,
                &format!(
                    "{} · {} · {}{}",
                    device.category.label(),
                    device.transport.label(),
                    if stale || last_known {
                        format!("Last known: {}", device.connection.label())
                    } else {
                        device.connection.label().to_owned()
                    },
                    if is_batteryhub
                        || is_logitech
                        || (device.battery.is_some() && device.is_connected())
                    {
                        format!(
                            " · {}{}",
                            device.source.label(),
                            if fresh && device.is_connected() && estimated {
                                device
                                    .voltage_mv
                                    .map(|mv| format!(" · {mv} mV (raw)"))
                                    .unwrap_or_default()
                            } else {
                                String::new()
                            }
                        )
                    } else {
                        String::new()
                    }
                ),
            );
            // Last-known/asleep companion entries do not establish today's
            // percentage or charging state, even if a malformed producer claims one.
            let level = device
                .battery
                .filter(|n| *n <= 100 && !last_known && !((is_batteryhub || is_logitech) && stale));
            let charging = if device.charging == Some(true) && !last_known && !stale {
                " · Charging"
            } else {
                ""
            };
            let caption = match level {
                _ if last_known => "Last known · Out of date".into(),
                _ if (is_batteryhub || is_logitech) && stale => {
                    "Battery unavailable · Out of date".into()
                }
                Some(value) if fresh && device.is_connected() => format!(
                    "{}{value}% battery{}{charging}{}",
                    if estimated { "~" } else { "" },
                    if estimated { " (estimated)" } else { "" },
                    if value <= 20 { " · Low battery" } else { "" }
                ),
                Some(value) if stale && device.is_connected() => {
                    format!("Last reported: {value}% · Out of date")
                }
                _ if !device.is_connected() => "Battery unavailable".into(),
                _ if stale => "Battery not reported · Out of date".into(),
                _ => "Battery not reported".into(),
            };
            let battery = label(self.content, &caption);
            let bar = level
                .filter(|_| fresh && device.is_connected())
                .map(|percent| {
                    let h = child(self.content, w!("STATIC"), "", SS_OWNERDRAW, 0, 0);
                    unsafe {
                        SetPropW(h, w!("KaijuBatteryLevel"), (usize::from(percent) + 1) as _);
                    }
                    self.annotate(
                        h,
                        &format!(
                            "{} battery level {percent} percent",
                            if estimated { "Estimated" } else { "Reported" }
                        ),
                    );
                    h
                });
            let card = DeviceCard {
                identity: device.identity(),
                taskbar_toggle: button(self.content, "Show device", DEVICE_TASKBAR_TOGGLE),
                frame,
                detail,
                battery,
                bar,
            };
            mark_label(detail, false, true);
            unsafe {
                SendMessageW(frame, WM_SETFONT, self.section_font as usize, 1);
                SendMessageW(detail, WM_SETFONT, self.meta_font as usize, 1);
                SendMessageW(battery, WM_SETFONT, self.value_font as usize, 1);
                SendMessageW(card.taskbar_toggle, WM_SETFONT, self.font as usize, 1);
                SetWindowPos(
                    frame,
                    HWND_BOTTOM,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
            cards.push(card);
        }
        self.devices.cards = cards;
        self.devices.rendered_fresh = fresh;
        self.devices.dirty = false;
        self.update_selection_controls();
        self.order_tab_controls();
        self.page_visibility();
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
                let profiles_changed = self.advanced.profiles != profiles;
                let active = bindings.active_for_profiles(&profiles);
                if let Some(hotkeys) = self.advanced.hotkeys.as_mut() {
                    hotkeys.reconcile(&active);
                } else {
                    self.advanced.hotkeys = Some(Hotkeys::register_configured(self.hwnd, &active));
                }
                if binding_changed {
                    self.advanced.bindings = Some(bindings.clone());
                    self.show_hotkey_chord();
                }
                if profiles_changed || binding_changed {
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
                    "Layout slots activate their shortcuts after a layout is saved. Leave the shortcut blank to disable it.".into()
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
                    self.advanced.linked_note,
                    &format!(
                        "Brightness steps target equal changes; hardware may round. Dim: {dim}; brighten: {bright}."
                    ),
                );
                if (binding_changed || profiles_changed) && !failures.is_empty() {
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
        readback: Option<Result<Monitor, String>>,
    ) {
        self.advanced.ddc_busy = false;
        let mut note = result.map(|c| c.message).unwrap_or_else(|e| e);
        if control == DdcControl::ColorPreset
            && let Some(readback) = readback
        {
            match readback {
                Ok(updated) if !self.display_dirty => {
                    // A targeted read is not a new topology snapshot.
                    // Preserve other monitor cards and apply it only to the
                    // same exact physical/logical identity and metadata.
                    let mut monitors: Vec<_> = self
                        .cards
                        .iter()
                        .map(|card| {
                            // The inventory metadata may predate a confirmed
                            // slider write; copy current confirmed values for
                            // unrelated controls, never overwrite them with
                            // the last inventory's cached percentages.
                            let mut monitor = card.monitor.clone();
                            for slider in &card.sliders {
                                match slider.setting {
                                    Setting::Brightness => {
                                        monitor.brightness = Some(slider.confirmed)
                                    }
                                    Setting::Volume => monitor.volume = Some(slider.confirmed),
                                    Setting::Contrast => monitor.contrast = Some(slider.confirmed),
                                }
                            }
                            monitor
                        })
                        .collect();
                    if let Some(previous) = monitors.iter_mut().find(|m| {
                        m.id == id
                            && m.id == updated.id
                            && m.device_name == updated.device_name
                            && m.connection == updated.connection
                            && m.name == updated.name
                            && m.primary == updated.primary
                    }) {
                        *previous = updated;
                        // Reuses HWNDs if capabilities were preserved;
                        // removes/rebuilds unavailable controls otherwise.
                        self.update_monitors_scoped(monitors, |device, _| device == id);
                    } else {
                        self.display_dirty = true;
                        self.invalidate_topology();
                        self.map_fresh = false;
                        note.push_str(" Display configuration changed; refreshing.");
                    }
                }
                Ok(_) => {}
                Err(error) => {
                    // Do not leave previous values editable when the target
                    // could no longer be identified / queried. A normal
                    // deferred refresh will reconcile the topology.
                    self.display_dirty = true;
                    self.invalidate_topology();
                    self.map_fresh = false;
                    note.push_str(&format!(" Monitor values could not be refreshed: {error}"));
                }
            }
        }
        if control == DdcControl::InputSource {
            self.suppress_auto_refresh = true;
            self.display_dirty = true;
            self.invalidate_topology();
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
            set_text(self.advanced.ddc_note, &note);
        }
        self.update_arrangement();
        self.schedule_display_refresh();
    }

    fn begin_preview(&mut self, command: Command) {
        self.layout_notice = None;
        self.layout_cancel_message = None;
        self.topology_user_cancelled = false;
        self.topology_window_recovery_armed =
            matches!(&command, Command::PreviewTopology { .. }) && self.window_refresh_visible();
        if let Command::PreviewTopology { expected, action } = &command {
            // If the chosen action will remove the dashboard's desktop,
            // move it to a verified surviving desktop before Windows does.
            // When routes cannot be correlated, use the post-apply recovery.
            if self.topology_window_recovery_armed {
                self.move_confirmation_before_topology(expected, action);
            }
        }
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
            || !self
                .cards
                .iter()
                .any(|card| card.monitor.brightness.is_some())
        {
            return;
        }
        // Linked changes are a single monitor-settings batch. The worker
        // first flushes earlier individual writes, then reads live levels.
        // Do not queue a storm of repeated full-group scans or invent an
        // optimistic result from stale percentages.
        let expected = self
            .cards
            .iter()
            .map(|card| (card.monitor.id.clone(), card.monitor.device_name.clone()))
            .collect();
        self.advanced.preset_busy = true;
        set_text(
            self.advanced.linked_note,
            "Reading current brightness and applying linked step…",
        );
        self.set_status("Applying linked brightness…");
        self.worker
            .submit(Command::ShiftBrightness { expected, delta });
        self.update_arrangement();
    }

    fn linked_brightness_result(
        &mut self,
        result: Result<(Vec<Monitor>, crate::presets::BatchResult), String>,
    ) {
        self.advanced.preset_busy = false;
        let mut needs_refresh = self.display_dirty;
        let note = match result {
            Ok((before, batch)) => {
                let mut rounded = 0;
                let mut failed = 0;
                // The inventory is brightness-only: never overwrite other
                // controls with stale card metadata or absent readbacks.
                // If support changed, leave the old card explicitly stale
                // and wait for a user refresh to rebuild its control rows.
                if before.len() != self.cards.len() {
                    needs_refresh = true;
                }
                if !needs_refresh {
                    for monitor in &before {
                        let Some(card) = self.cards.iter_mut().find(|c| {
                            c.monitor.id.eq_ignore_ascii_case(&monitor.id)
                                && c.monitor
                                    .device_name
                                    .eq_ignore_ascii_case(&monitor.device_name)
                        }) else {
                            needs_refresh = true;
                            break;
                        };
                        if monitor.primary != card.monitor.primary
                            || monitor.name != card.monitor.name
                            || monitor.connection != card.monitor.connection
                        {
                            needs_refresh = true;
                            break;
                        }
                        let actual = batch
                            .results
                            .iter()
                            .find(|r| r.write.id.eq_ignore_ascii_case(&monitor.id))
                            .and_then(|r| r.result.as_ref().ok().copied());
                        // Unsupported newly changed monitor rows require a
                        // full explicit inventory refresh; failed writes
                        // also mean the old confirmed value may be stale.
                        match (
                            card.sliders
                                .iter_mut()
                                .find(|s| s.setting == Setting::Brightness),
                            actual,
                        ) {
                            (Some(slider), Some(value)) => {
                                slider.confirmed = value;
                                slider.pending = None;
                                unsafe {
                                    SendMessageW(slider.track, TBM_SETPOS, 1, value as isize);
                                }
                                slider.mark_unconfirmed(false, self.accessible.as_ref());
                                slider.show_value(value);
                                card.monitor.brightness = Some(value);
                            }
                            (None, None) if monitor.brightness.is_none() => {}
                            _ => needs_refresh = true,
                        }
                    }
                }
                for entry in &batch.results {
                    match entry.result {
                        Ok(actual) if actual != entry.write.percent => rounded += 1,
                        Ok(_) => {}
                        Err(_) => failed += 1,
                    }
                }
                if failed > 0 {
                    needs_refresh = true;
                }
                let mut message = format!(
                    "Linked target: {:+} points. {}/{} confirmed; {} rounded; {} unavailable.",
                    batch.applied_delta.unwrap_or(0),
                    batch.successful_count(),
                    batch.results.len(),
                    rounded,
                    batch.skipped.len(),
                );
                if failed > 0 {
                    message.push_str(&format!(" {failed} failed."));
                    if let Some(error) = batch.results.iter().find_map(|r| r.result.as_ref().err())
                    {
                        message.push_str(&format!(" {error}"));
                    }
                }
                message
            }
            Err(error) => {
                needs_refresh = true;
                error
            }
        };
        let note = if needs_refresh {
            self.display_dirty = true;
            self.invalidate_topology();
            self.map_fresh = false;
            self.suppress_auto_refresh = true;
            self.advanced.modes = None;
            self.advanced.ddc = None;
            unsafe {
                KillTimer(self.hwnd, DISPLAY_REFRESH_TIMER);
            }
            set_text(self.section, "Monitor settings · Out of date");
            format!("{note} Refresh displays before making another change.")
        } else {
            note
        };
        set_text(self.advanced.linked_note, &note);
        self.set_status(&note);
        self.update_arrangement();
        self.reflow();
    }

    fn hotkey(&mut self, wparam: WPARAM, lparam: LPARAM) {
        let Some(action) = self
            .advanced
            .hotkeys
            .as_ref()
            .and_then(|h| h.action(wparam, lparam))
        else {
            return;
        };
        if self.layout_state != LayoutState::Idle
            || self.refreshing
            || self.advanced.profiles_busy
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
                TOPOLOGY_DISPLAY | TOPOLOGY_MODE => {
                    if id == TOPOLOGY_DISPLAY {
                        unsafe {
                            SendMessageW(self.advanced.topology_mode, CB_SETCURSEL, usize::MAX, 0);
                        }
                    }
                    self.rebuild_topology_sources();
                    self.update_topology_note();
                    self.reflow();
                }
                TOPOLOGY_SOURCE => {
                    self.update_topology_note();
                    self.reflow();
                }
                MODE_DISPLAY => {
                    self.advanced.modes = None;
                    reset_combo(self.advanced.mode_pick, &[], None);
                    set_text(
                        self.advanced.mode_note,
                        "Read modes from Windows for this display.",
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
                HOTKEY_ACTION => self.show_hotkey_chord(),
                MODE_PICK | DDC_INPUT | DDC_COLOR | PROFILE_CHOICE | PRESET_PICK => {}
                _ => return false,
            }
            self.update_advanced_controls();
            return true;
        }
        if !(TAB_DISPLAYS..=DEVICES_READ).contains(&id)
            && !(TOPOLOGY_DISPLAY..=TOPOLOGY_EXTEND_ALL).contains(&id)
        {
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
            TOPOLOGY_PREVIEW | TOPOLOGY_PC_ONLY | TOPOLOGY_EXTERNAL_ONLY | TOPOLOGY_EXTEND_ALL => {
                let action = match id {
                    TOPOLOGY_PREVIEW => self.selected_topology_action(),
                    TOPOLOGY_PC_ONLY => Some(TopologyAction::PcOnly),
                    TOPOLOGY_EXTERNAL_ONLY => Some(TopologyAction::ExternalOnly),
                    _ => Some(TopologyAction::ExtendAll),
                };
                if let Some(action) = action
                    && self.topology_ready()
                    && self.topology_can_change(&action)
                {
                    let expected = self.advanced.topology.as_ref().unwrap().clone();
                    self.topology_preview_active = true;
                    self.topology_preview_verified = false;
                    self.reanchor_topology_widget();
                    self.begin_preview(Command::PreviewTopology { expected, action });
                }
            }
            TAB_DISPLAYS => self.switch_page(Page::Displays),
            TAB_MONITORS => self.switch_page(Page::Monitors),
            TAB_DEVICES => self.switch_page(Page::Devices),
            DEVICES_READ => self.request_peripherals(),
            HOTKEY_SAVE
                if stable && self.advanced.profiles_ready && !self.advanced.profiles_busy =>
            {
                if let Some((_, action)) = combo_index(self.advanced.hotkey_action)
                    .and_then(|i| hotkey_actions().get(i).cloned())
                {
                    let value = match read_edit_text(self.advanced.hotkey_chord) {
                        Ok(value) => value,
                        Err(error) => {
                            self.set_status(&error);
                            return true;
                        }
                    };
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
                let name = match read_edit_text(self.advanced.profile_name)
                    .and_then(|value| crate::profiles::checked_name(&value).map(str::to_owned))
                {
                    Ok(value) => value,
                    Err(error) => {
                        self.set_status(&error);
                        return true;
                    }
                };
                if !self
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
            PROFILE_RESTORE
                if layout_ok && self.advanced.profiles_ready && !self.advanced.profiles_busy =>
            {
                if let Some(name) = combo_index(self.advanced.profile_choice)
                    .and_then(|i| self.advanced.profiles.get(i))
                    .map(|p| p.name.clone())
                {
                    self.begin_preview(Command::RestoreLayout(name));
                }
            }
            PROFILE_REMOVE
                if stable && self.advanced.profiles_ready && !self.advanced.profiles_busy =>
            {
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
                let name = match read_edit_text(self.advanced.preset_name)
                    .and_then(|value| crate::presets::normalize_name(&value))
                {
                    Ok(value) => value,
                    Err(error) => {
                        set_text(self.advanced.preset_note, &error);
                        return true;
                    }
                };
                if !self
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
                    set_text(self.advanced.ddc_note, "Reading controls from the monitor…");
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
            _ => {}
        }
        self.update_advanced_controls();
        true
    }

    fn order_tab_controls(&self) {
        // IsDialogMessage follows native sibling z-order and enters each
        // WS_EX_CONTROLPARENT. Put header navigation ahead of the viewport.
        let header = [
            self.refresh,
            self.advanced.nav[0],
            self.advanced.nav[1],
            self.advanced.nav[2],
            self.view,
            self.status_details,
        ];
        let mut body = vec![
            self.map.hwnd,
            self.map_primary,
            self.preview,
            self.reset_map,
            self.keep,
            self.revert,
            self.settings,
            self.first,
            self.second,
            self.swap,
            self.advanced.topology_display,
            self.advanced.topology_mode,
            self.advanced.topology_source,
            self.advanced.topology_preview,
            self.advanced.topology_pc_only,
            self.advanced.topology_external_only,
            self.advanced.topology_extend_all,
            self.advanced.profile_name,
            self.advanced.profile_save,
            self.advanced.profile_choice,
            self.advanced.profile_restore,
            self.advanced.profile_remove,
            self.advanced.hotkey_action,
            self.advanced.hotkey_chord,
            self.advanced.hotkey_save,
            self.advanced.mode_display,
            self.advanced.mode_read,
            self.advanced.mode_pick,
            self.advanced.mode_preview,
            self.advanced.make_primary,
            self.advanced.dim_all,
            self.advanced.brighten_all,
        ];
        body.extend(
            self.cards
                .iter()
                .flat_map(|c| c.sliders.iter().map(|s| s.track)),
        );
        body.extend([
            self.advanced.preset_name,
            self.advanced.preset_save,
            self.advanced.preset_pick,
            self.advanced.preset_apply,
            self.advanced.preset_remove,
            self.advanced.ddc_display,
            self.advanced.ddc_read,
            self.advanced.ddc_input,
            self.advanced.ddc_input_set,
            self.advanced.ddc_color,
            self.advanced.ddc_color_set,
            self.devices.refresh,
            self.devices.taskbar_toggle,
            self.devices.selection_auto,
            self.devices.selection_clear,
            self.devices.floating_toggle,
            self.devices.tray_settings,
            self.devices.retry_strip,
        ]);
        body.extend(self.devices.cards.iter().map(|card| card.taskbar_toggle));
        unsafe {
            for handle in header.into_iter().rev().chain(body.into_iter().rev()) {
                if !handle.is_null() {
                    SetWindowPos(
                        handle,
                        HWND_TOP,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
            }
        }
    }

    fn close_dropdowns(&self) {
        for combo in [
            self.first,
            self.second,
            self.advanced.topology_display,
            self.advanced.topology_mode,
            self.advanced.topology_source,
            self.advanced.profile_choice,
            self.advanced.hotkey_action,
            self.advanced.mode_display,
            self.advanced.mode_pick,
            self.advanced.preset_pick,
            self.advanced.ddc_display,
            self.advanced.ddc_input,
            self.advanced.ddc_color,
        ] {
            unsafe {
                if SendMessageW(combo, CB_GETDROPPEDSTATE, 0, 0) != 0 {
                    SendMessageW(combo, CB_SHOWDROPDOWN, 0, 0);
                }
            }
        }
    }

    fn hide_page_controls(&self) {
        for h in [
            self.arrangement,
            self.map.hwnd,
            self.map_hint,
            self.map_primary,
            self.settings,
            self.first,
            self.second,
            self.swap,
            self.preview,
            self.reset_map,
            self.keep,
            self.revert,
            self.section,
            self.empty,
        ] {
            show_control(h, false);
        }
        for card in &self.cards {
            show_control(card.frame, false);
            if let Some(h) = card.details {
                show_control(h, false);
            }
            for slider in &card.sliders {
                for h in [slider.label, slider.track, slider.value] {
                    show_control(h, false);
                }
            }
        }
        for h in self
            .advanced
            .displays()
            .into_iter()
            .chain(self.advanced.monitors())
            .chain(self.devices.handles())
        {
            show_control(h, false);
        }
    }

    fn scrolling_blocked(&self) -> bool {
        if self.map.dragging() {
            return true;
        }
        let capture = unsafe { GetCapture() };
        !capture.is_null()
            && capture != self.view
            && capture != self.content
            && unsafe { IsChild(self.content, capture) != 0 }
    }

    fn scroll_to(&mut self, position: i32) {
        let next = self.scroll_metrics.clamp(position);
        if next == self.scroll || self.scrolling_blocked() {
            return;
        }
        self.close_dropdowns();
        // Native controls may post focus revelation as their dropdown closes.
        // Do not allow a stale focus notification to reverse manual scrolling.
        let mut stale = MSG::default();
        unsafe {
            while PeekMessageW(&mut stale, self.hwnd, REVEAL_FOCUS, REVEAL_FOCUS, PM_REMOVE) != 0 {}
        }
        // Only change the canvas origin. Every control keeps its coordinates,
        // dimensions, focus, z-order, and native popup height.
        let moved = unsafe {
            SetWindowPos(
                self.content,
                null_mut(),
                0,
                -next,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOSENDCHANGING,
            ) != 0
        };
        if moved {
            self.scroll = next;
            let info = SCROLLINFO {
                cbSize: size_of::<SCROLLINFO>() as u32,
                fMask: SIF_POS,
                nPos: next,
                ..Default::default()
            };
            unsafe {
                SetScrollInfo(self.view, SB_VERT, &info, 1);
            }
        }
    }

    fn scroll_message(&mut self, wparam: WPARAM) {
        if self.scrolling_blocked() {
            return;
        }
        let code = wparam as u16 as i32;
        if code == SB_ENDSCROLL {
            self.last_thumb = None;
            return;
        }
        let next = match code {
            SB_LINEUP => self.scroll_metrics.scroll_by(self.scroll, -self.px(24)),
            SB_LINEDOWN => self.scroll_metrics.scroll_by(self.scroll, self.px(24)),
            SB_PAGEUP => self
                .scroll_metrics
                .scroll_by(self.scroll, -self.scroll_metrics.viewport_px),
            SB_PAGEDOWN => self
                .scroll_metrics
                .scroll_by(self.scroll, self.scroll_metrics.viewport_px),
            SB_THUMBTRACK => {
                let mut info = SCROLLINFO {
                    cbSize: size_of::<SCROLLINFO>() as u32,
                    fMask: SIF_TRACKPOS,
                    ..Default::default()
                };
                if unsafe { GetScrollInfo(self.view, SB_VERT, &mut info) } == 0 {
                    return;
                }
                // Use the true 32-bit tracked position, not HIWORD(wparam).
                let position = self.scroll_metrics.clamp(info.nTrackPos);
                self.last_thumb = Some(position);
                position
            }
            SB_THUMBPOSITION => {
                // nTrackPos is guaranteed while tracking; on release it can
                // be stale. Retain the last 32-bit position applied.
                self.last_thumb.take().unwrap_or_else(|| {
                    if self.scroll_metrics.max_offset <= u16::MAX as i32 {
                        self.scroll_metrics.clamp((wparam >> 16) as u16 as i32)
                    } else {
                        self.scroll
                    }
                })
            }
            SB_TOP => 0,
            SB_BOTTOM => self.scroll_metrics.max_offset,
            _ => return,
        };
        if !matches!(code, SB_THUMBTRACK | SB_THUMBPOSITION) {
            self.last_thumb = None;
        }
        self.wheel.reset();
        self.scroll_to(next);
    }

    fn scroll_wheel(&mut self, wparam: WPARAM, lparam: LPARAM) {
        if self.scrolling_blocked() {
            return;
        }
        // A focused control can receive a wheel message even with the cursor
        // outside the dashboard. Never adjust a hardware slider from that.
        let pointer = POINT {
            x: lparam as i16 as i32,
            y: (lparam >> 16) as i16 as i32,
        };
        let mut viewport = RECT::default();
        unsafe {
            if IsWindowVisible(self.hwnd) == 0
                || IsIconic(self.hwnd) != 0
                || GetWindowRect(self.view, &mut viewport) == 0
                || PtInRect(&viewport, pointer) == 0
            {
                return;
            }
        }
        let line_px = self.px(16);
        let next = self.wheel.apply(
            (wparam >> 16) as i16 as i32,
            self.wheel_lines,
            line_px,
            self.scroll_metrics,
            self.scroll,
        );
        self.scroll_to(next);
    }

    fn revealed_content_focus(&self) -> Option<HWND> {
        if self.scrolling_blocked() {
            return None;
        }
        unsafe {
            let focus = GetFocus();
            if focus.is_null()
                || IsChild(self.content, focus) == 0
                || IsWindowVisible(focus) == 0
                || IsWindowEnabled(focus) == 0
            {
                return None;
            }
            let mut child = RECT::default();
            if GetWindowRect(focus, &mut child) == 0 {
                return None;
            }
            MapWindowPoints(null_mut(), self.view, (&mut child as *mut RECT).cast(), 2);
            self.scroll_metrics
                .focus_is_revealed(child.top, child.bottom)
                .then_some(focus)
        }
    }

    fn reveal_focus(&mut self, focus: HWND) {
        if self.scrolling_blocked() {
            return;
        }
        unsafe {
            if focus.is_null()
                || IsChild(self.content, focus) == 0
                || IsWindowVisible(focus) == 0
                || IsWindowEnabled(focus) == 0
            {
                return;
            }
            if is_combo(focus) && SendMessageW(focus, CB_GETDROPPEDSTATE, 0, 0) != 0 {
                return;
            }
            let mut child = RECT::default();
            if GetWindowRect(focus, &mut child) == 0 {
                return;
            }
            MapWindowPoints(
                null_mut(),
                self.content,
                (&mut child as *mut RECT).cast(),
                2,
            );
            let next = self
                .scroll_metrics
                .reveal(self.scroll, child.top, child.bottom, self.px(8));
            self.scroll_to(next);
        }
    }

    fn clear_accessibility(&self) {
        self.clear_annotation(self.status);
        self.clear_annotation(self.status_details);
        self.clear_annotation(self.map.hwnd);
        self.clear_annotation(self.map_primary);
        self.clear_annotation(self.first);
        self.clear_annotation(self.second);
        for handle in self
            .advanced
            .handles()
            .into_iter()
            .chain(self.devices.handles())
        {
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
            for h in [
                self.font,
                self.heading_font,
                self.section_font,
                self.meta_font,
                self.value_font,
                self.chrome_font,
                self.chrome_meta_font,
            ] {
                if !h.is_null() {
                    DeleteObject(h);
                }
            }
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
            WM_ERASEBKGND => erase_surface(hwnd, wparam as HDC),
            WM_CTLCOLORSTATIC | WM_CTLCOLORBTN | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
                static_colors(wparam as HDC, lparam as HWND, msg, false)
            }
            WM_DRAWITEM => draw_item(lparam),
            WM_MEASUREITEM => measure_item(hwnd, lparam),
            WM_NOTIFY => slider_design::draw_notification(lparam),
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
                if GetPropW(hwnd, w!("KaijuSkipFocusReveal")).is_null() {
                    PostMessageW(parent as HWND, REVEAL_FOCUS, hwnd as usize, 0);
                }
            }
            WM_MOUSEMOVE
                if GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_TABSTOP != 0
                    && (is_button(hwnd) || slider_design::is_trackbar(hwnd)) =>
            {
                if GetPropW(hwnd, w!("KaijuHovered")).is_null() {
                    let mut track = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    if TrackMouseEvent(&mut track) != 0 {
                        SetPropW(hwnd, w!("KaijuHovered"), 1usize as _);
                        InvalidateRect(hwnd, null(), 0);
                    }
                }
            }
            WM_MOUSELEAVE => {
                if !RemovePropW(hwnd, w!("KaijuHovered")).is_null() {
                    InvalidateRect(hwnd, null(), 0);
                }
            }
            WM_MOUSEWHEEL => {
                // Open native drop-downs retain their own list scrolling;
                // closed combos and trackbars never change settings via wheel.
                if !is_combo(hwnd) || SendMessageW(hwnd, CB_GETDROPPEDSTATE, 0, 0) == 0 {
                    return SendMessageW(parent as HWND, WM_MOUSEWHEEL, wparam, lparam);
                }
            }
            WM_NCDESTROY => {
                for prop in [
                    w!("KaijuComboHeight"),
                    w!("KaijuCurrentTab"),
                    w!("KaijuHovered"),
                    w!("KaijuLabelRole"),
                    w!("KaijuNavBackdrop"),
                    w!("KaijuSidebarTab"),
                    w!("KaijuBatteryLevel"),
                    w!("KaijuSkipFocusReveal"),
                ] {
                    RemovePropW(hwnd, prop);
                }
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
        if msg == WM_ERASEBKGND {
            return erase_surface(hwnd, wparam as HDC);
        }
        if matches!(
            msg,
            WM_CTLCOLORSTATIC | WM_CTLCOLORBTN | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX
        ) {
            return static_colors(wparam as HDC, lparam as HWND, msg, true);
        }
        if msg == WM_DRAWITEM {
            return draw_item(lparam);
        }
        let window_action = WindowAction::message(msg, wparam, lparam);
        let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<Dashboard>;
        let Some(state) = state.as_ref() else {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        };
        if msg == WM_TIMER && wparam == DEFERRED_WINDOW_TIMER {
            // A MessageBox nested pump might receive multiple retry ticks.
            // Leave the request pending until the dashboard can dispatch it.
            let ready = state.try_borrow_mut().is_ok();
            if ready {
                let action = WindowAction::deferred(hwnd);
                WindowAction::clear(hwnd);
                if let Some(action) = action {
                    action.dispatch(hwnd);
                }
            }
            return 0;
        }
        if window_action == Some(WindowAction::Quit) {
            // WM_DESTROY needs its own mutable state borrow to cancel timers,
            // detach the worker and post the quit message. Do not destroy
            // the window inside an existing MessageBox command.
            let ready = state.try_borrow_mut().is_ok();
            if ready {
                WindowAction::clear(hwnd);
                DestroyWindow(hwnd);
            } else {
                WindowAction::Quit.defer(hwnd);
            }
            return 0;
        }
        let Ok(mut dashboard) = state.try_borrow_mut() else {
            // DefWindowProcW would DESTROY the window for WM_CLOSE. Close
            // is our hide-to-tray command and must wait for the outer handler.
            // A second-instance open or widget open must likewise not be lost.
            if let Some(action) = window_action {
                action.defer(hwnd);
                return 0;
            }
            // MessageBoxW has a nested pump. Do not re-enter mutable state;
            // remember topology notifications in a window property for a fresh read.
            if msg == WM_DISPLAYCHANGE || (msg == WM_DEVICECHANGE && wparam == DEVICE_NODES_CHANGED)
            {
                SetPropW(hwnd, w!("KaijuTopologyChanged"), 1usize as _);
            }
            if msg == WM_DEVICECHANGE
                && wparam == DEVICE_NODES_CHANGED
                && GetPropW(hwnd, w!("KaijuDeferredPeripheralEvent")).is_null()
            {
                SetPropW(hwnd, w!("KaijuDeferredPeripheralEvent"), 1usize as _);
                SetTimer(hwnd, DEFERRED_PERIPHERAL_TIMER, 100, None);
            }
            if msg == WM_POWERBROADCAST && matches!(wparam, PERIPHERAL_SUSPEND | PERIPHERAL_RESUME)
            {
                // Latest power event wins over an earlier pending topology
                // event during a nested dialog pump.
                let event = if wparam == PERIPHERAL_SUSPEND { 2 } else { 3 };
                SetPropW(
                    hwnd,
                    w!("KaijuDeferredPeripheralEvent"),
                    event as usize as _,
                );
                SetTimer(hwnd, DEFERRED_PERIPHERAL_TIMER, 100, None);
                return 1;
            }
            if msg == WORKER_READY {
                SetTimer(hwnd, WORKER_RETRY_TIMER, 100, None);
                return 0;
            }
            if msg == WM_TIMER && matches!(wparam, WORKER_RETRY_TIMER | DEFERRED_PERIPHERAL_TIMER) {
                return 0;
            }
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        };
        if window_action.is_some() && WindowAction::deferred(hwnd) != Some(WindowAction::Quit) {
            WindowAction::clear(hwnd);
        }
        let deferred_peripheral = RemovePropW(hwnd, w!("KaijuDeferredPeripheralEvent")) as usize;
        if deferred_peripheral != 0 || (msg == WM_TIMER && wparam == DEFERRED_PERIPHERAL_TIMER) {
            KillTimer(hwnd, DEFERRED_PERIPHERAL_TIMER);
        }
        match deferred_peripheral {
            1 => dashboard.peripheral_topology_changed(),
            2 => dashboard.peripheral_suspend(),
            3 => dashboard.peripheral_resume(),
            _ => {}
        }
        match msg {
            WM_TIMER if wparam == DEFERRED_PERIPHERAL_TIMER => {}
            SHOW_DASHBOARD => dashboard.show(),
            TRAY_CALLBACK => {
                if let Some(point) = dashboard.tray_event(wparam, lparam) {
                    let data = dashboard.tray_data();
                    let battery_enabled = dashboard.battery_tray_enabled();
                    let floating_enabled = dashboard.floating_strip_enabled();
                    let startup = dashboard.startup_state().ok();
                    drop(dashboard);
                    show_tray_menu(
                        hwnd,
                        point,
                        data,
                        battery_enabled,
                        floating_enabled,
                        startup,
                    );
                }
            }
            SHOW_DEVICES_FROM_WIDGET => {
                dashboard.show();
                if dashboard.layout_state == LayoutState::Idle {
                    dashboard.switch_page(Page::Devices);
                }
            }
            WORKER_READY => {
                KillTimer(hwnd, WORKER_RETRY_TIMER);
                dashboard.process_events();
            }
            WM_TIMER if wparam == WORKER_RETRY_TIMER => {
                KillTimer(hwnd, WORKER_RETRY_TIMER);
                dashboard.process_events();
            }
            MAP_CHANGED => {
                dashboard.sync_map_selection();
                dashboard.update_map_controls();
                dashboard.update_advanced_controls();
                dashboard.resume_window_refresh();
            }
            REVEAL_FOCUS if wparam == GetFocus() as usize => dashboard.reveal_focus(GetFocus()),
            WM_CLOSE => {
                dashboard.map.cancel_drag();
                dashboard.cancel_hidden_window_refresh();
                ShowWindow(hwnd, SW_HIDE);
                dashboard.cancel_preview_for_user_hide();
                dashboard.sync_peripheral_polling();
            }
            WM_DESTROY => {
                WindowAction::clear(hwnd);
                KillTimer(hwnd, WORKER_RETRY_TIMER);
                KillTimer(hwnd, WINDOW_SETTLE_TIMER);
                KillTimer(hwnd, DISPLAY_REFRESH_TIMER);
                KillTimer(hwnd, DEFERRED_PERIPHERAL_TIMER);
                RemovePropW(hwnd, w!("KaijuDeferredPeripheralEvent"));
                KillTimer(hwnd, PERIPHERALS_TIMER);
                KillTimer(hwnd, PERIPHERAL_FRESHNESS_TIMER);
                KillTimer(hwnd, WIDGET_TIMER);
                if dashboard.devices.pending.take().is_some() {
                    dashboard.worker.submit(Command::CancelPeripherals);
                }
                if let Some(widget) = dashboard.taskbar_widget.as_mut() {
                    widget.hide();
                }
                dashboard.clear_accessibility();
                if dashboard.tray_ready {
                    Shell_NotifyIconW(NIM_DELETE, &dashboard.tray_data());
                    dashboard.tray_ready = false;
                }
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                PostQuitMessage(0);
            }
            WM_SYSCOMMAND if wparam & 0xfff0 == SC_MINIMIZE as usize => {
                dashboard.cancel_preview_for_user_hide();
                drop(dashboard);
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            WM_ENTERSIZEMOVE => dashboard.begin_window_move(),
            WM_EXITSIZEMOVE => dashboard.end_window_move(),
            WM_MOVE => dashboard.observe_window_geometry(),
            WM_SIZE => {
                dashboard.map.cancel_drag();
                if wparam as u32 == SIZE_MINIMIZED {
                    dashboard.window_minimized = true;
                    dashboard.cancel_hidden_window_refresh();
                    if !dashboard.topology_window_recovery_allowed() {
                        dashboard.revert_hidden_preview();
                    }
                } else {
                    dashboard.reflow();
                    dashboard.observe_window_geometry();
                }
                dashboard.sync_peripheral_polling();
            }
            WM_SHOWWINDOW => {
                if wparam == 0 {
                    dashboard.cancel_hidden_window_refresh();
                    dashboard.window_geometry = dashboard.read_window_geometry();
                } else {
                    dashboard.observe_window_geometry();
                }
                dashboard.sync_peripheral_polling();
            }
            WM_POWERBROADCAST if wparam == PERIPHERAL_SUSPEND => {
                dashboard.peripheral_suspend();
                return 1;
            }
            WM_POWERBROADCAST if wparam == PERIPHERAL_RESUME => {
                // PBT_APMRESUMEAUTOMATIC arrives for every resume. The later
                // PBT_APMRESUMESUSPEND user-interaction event is not another
                // device change and must not trigger a duplicate scan.
                dashboard.peripheral_resume();
                if dashboard.layout_state == LayoutState::Idle {
                    dashboard.invalidate_topology();
                    dashboard.display_dirty = true;
                    dashboard.map_fresh = false;
                    dashboard.update_arrangement();
                    dashboard.schedule_display_refresh();
                }
                return 1;
            }
            WM_DISPLAYCHANGE | WM_DEVICECHANGE
                if msg == WM_DISPLAYCHANGE || wparam == DEVICE_NODES_CHANGED =>
            {
                if msg == WM_DEVICECHANGE {
                    dashboard.peripheral_topology_changed();
                }
                if msg == WM_DISPLAYCHANGE {
                    if let Some(widget) = dashboard.taskbar_widget.as_mut() {
                        widget.taskbar_created();
                    }
                    dashboard.sync_widget_timer();
                }
                dashboard.display_dirty = true;
                if dashboard.layout_state == LayoutState::Idle {
                    dashboard.map_fresh = false;
                    dashboard.invalidate_topology();
                    dashboard.update_arrangement();
                }
                dashboard.schedule_display_refresh();
            }
            WM_HOTKEY => dashboard.hotkey(wparam, lparam),
            WM_TIMER if wparam == WIDGET_TIMER => {
                // Selection changes do not constitute another device scan.
                // Age is measured from the real result, even if a new scan
                // remains pending or the selection was just changed.
                dashboard.peripheral_freshness_tick();
                dashboard.sync_widget_timer();
            }
            WM_TIMER if wparam == PERIPHERAL_FRESHNESS_TIMER => {
                // A queued timer message can survive KillTimer. If the
                // widget now owns the tick, it already covers freshness.
                if !dashboard.widget_timer_running {
                    dashboard.peripheral_freshness_tick();
                }
            }
            WM_TIMER if wparam == PERIPHERALS_TIMER => {
                dashboard.sync_peripheral_polling();
                if dashboard.peripheral_interest() {
                    dashboard.expire_peripheral_readings();
                    dashboard.update_peripheral_text();
                    dashboard.request_peripherals();
                }
            }
            WM_TIMER if wparam == PREVIEW_TIMER => dashboard.update_preview_countdown(),
            WM_TIMER if wparam == WINDOW_SETTLE_TIMER => dashboard.window_refresh_tick(),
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
                dashboard.scroll =
                    rescale_offset(dashboard.scroll, dashboard.dpi, wparam as u16 as u32);
                dashboard.wheel.reset();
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
                dashboard.observe_window_geometry();
            }
            WM_THEMECHANGED | WM_SYSCOLORCHANGE => {
                if theme::refresh_from_system() {
                    dashboard.update_fonts();
                    dashboard.reflow();
                    dashboard.repaint_theme();
                    if let Some(widget) = dashboard.taskbar_widget.as_ref() {
                        widget.refresh_theme();
                    }
                    dashboard.update_taskbar_widget();
                }
            }
            WM_SETTINGCHANGE => {
                if let Some(widget) = dashboard.taskbar_widget.as_mut() {
                    widget.taskbar_created();
                }
                dashboard.sync_widget_timer();
                let lines = system_wheel_lines();
                if lines != dashboard.wheel_lines {
                    dashboard.wheel_lines = lines;
                    dashboard.wheel.reset();
                }
                let changed = theme::refresh_from_system();
                if changed
                    || matches!(
                        wparam as u32,
                        0 | SPI_SETNONCLIENTMETRICS | SPI_SETICONTITLELOGFONT
                    )
                {
                    dashboard.update_fonts();
                    dashboard.reflow();
                }
                if changed {
                    dashboard.repaint_theme();
                    if let Some(widget) = dashboard.taskbar_widget.as_ref() {
                        widget.refresh_theme();
                    }
                    dashboard.update_taskbar_widget();
                }
            }
            WM_GETMINMAXINFO => {
                let info = &mut *(lparam as *mut MINMAXINFO);
                let mut frame = RECT {
                    right: dashboard.px(360),
                    bottom: dashboard.px(320),
                    ..Default::default()
                };
                AdjustWindowRectExForDpi(
                    &mut frame,
                    WINDOW_STYLE,
                    0,
                    WINDOW_EX_STYLE,
                    dashboard.dpi,
                );
                let mut min_width = frame.right - frame.left;
                let mut min_height = frame.bottom - frame.top;
                let display = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                let mut work = MONITORINFO {
                    cbSize: size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if GetMonitorInfoW(display, &mut work) != 0 {
                    min_width = min_width.min((work.rcWork.right - work.rcWork.left).max(1));
                    min_height = min_height.min((work.rcWork.bottom - work.rcWork.top).max(1));
                }
                info.ptMinTrackSize.x = min_width;
                info.ptMinTrackSize.y = min_height;
            }
            WM_COMMAND if wparam as u16 == IDCANCEL as u16 => {
                dashboard.map.cancel_drag();
                dashboard.cancel_hidden_window_refresh();
                ShowWindow(hwnd, SW_HIDE);
                dashboard.cancel_preview_for_user_hide();
                dashboard.sync_peripheral_polling();
            }
            WM_COMMAND
                if (DEVICES_TASKBAR..=DEVICE_TASKBAR_TOGGLE).contains(&(wparam as u16))
                    || matches!(
                        wparam as u16,
                        DEVICES_FLOAT | DEVICES_TRAY_SETTINGS | DEVICES_RETRY_STRIP
                    ) =>
            {
                dashboard.device_selection_command(wparam, lparam as HWND);
            }
            WM_COMMAND => {
                dashboard.command(wparam);
                dashboard.resume_window_refresh();
            }
            WM_HSCROLL if lparam != 0 => {
                dashboard.slider_changed(lparam as HWND);
                dashboard.resume_window_refresh();
            }
            WM_VSCROLL if lparam == 0 => dashboard.scroll_message(wparam),
            WM_MOUSEWHEEL => dashboard.scroll_wheel(wparam, lparam),
            WM_KEYDOWN if wparam == VK_ESCAPE as usize => {
                dashboard.map.cancel_drag();
                dashboard.cancel_hidden_window_refresh();
                ShowWindow(hwnd, SW_HIDE);
                dashboard.cancel_preview_for_user_hide();
                dashboard.sync_peripheral_polling();
            }
            _ if msg == dashboard.taskbar_created && dashboard.taskbar_created != 0 => {
                dashboard.add_tray_icon();
                dashboard.ensure_taskbar_widget();
                let fresh = dashboard.peripheral_reading_fresh();
                if let Some(widget) = dashboard.taskbar_widget.as_mut() {
                    if !fresh {
                        widget.invalidate_reading();
                    }
                    widget.explorer_restarted();
                }
                dashboard.sync_widget_timer();
                dashboard.sync_peripheral_polling();
            }
            _ => {
                // DefWindowProc synchronously sends WM_SIZE/WM_MOVE from
                // WM_WINDOWPOSCHANGED. Release state first; otherwise the
                // nested real resize cannot borrow Dashboard and is lost.
                drop(dashboard);
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
        }
    }
    0
}

fn mark_label(hwnd: HWND, background: bool, secondary: bool) {
    let role = 1usize + usize::from(background) + 2 * usize::from(secondary);
    unsafe {
        SetPropW(hwnd, w!("KaijuLabelRole"), role as _);
    }
}
fn erase_surface(hwnd: HWND, hdc: HDC) -> LRESULT {
    let mut r = RECT::default();
    unsafe {
        GetClientRect(hwnd, &mut r);
    }
    fill(hdc, r, theme::current().background);
    1
}
fn static_colors(hdc: HDC, child: HWND, msg: u32, root: bool) -> LRESULT {
    let p = theme::current();
    unsafe {
        let role = (GetPropW(child, w!("KaijuLabelRole")) as usize).saturating_sub(1);
        let background = root || role & 1 != 0;
        let secondary = role & 2 != 0;
        let control = matches!(msg, WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX);
        let bg = if control {
            p.control
        } else if background {
            p.background
        } else {
            p.surface
        };
        SetTextColor(
            hdc,
            if secondary {
                p.secondary
            } else if IsWindowEnabled(child) == 0 && control {
                p.disabled_text
            } else {
                p.text
            },
        );
        SetBkColor(hdc, bg);
        theme::brush(bg) as LRESULT
    }
}
fn measure_item(owner: HWND, lparam: LPARAM) -> LRESULT {
    let Some(item) = (unsafe { (lparam as *mut MEASUREITEMSTRUCT).as_mut() }) else {
        return 0;
    };
    if item.CtlType != ODT_COMBOBOX {
        return 0;
    }
    item.itemHeight = dip_to_px(dt::CONTROL_MIN, unsafe { GetDpiForWindow(owner) }.max(96)) as u32;
    1
}
fn read_control_caption(hwnd: HWND) -> String {
    unsafe {
        let mut chars = vec![0u16; GetWindowTextLengthW(hwnd).max(0) as usize + 1];
        let n = GetWindowTextW(hwnd, chars.as_mut_ptr(), chars.len() as i32).max(0) as usize;
        String::from_utf16_lossy(&chars[..n])
    }
}
fn draw_item(lparam: LPARAM) -> LRESULT {
    let Some(item) = (unsafe { (lparam as *const DRAWITEMSTRUCT).as_ref() }) else {
        return 0;
    };
    let p = theme::current();
    unsafe {
        let dpi = GetDpiForWindow(item.hwndItem).max(96);
        let px = |v| dip_to_px(v, dpi);
        let rect = item.rcItem;
        let font = SendMessageW(item.hwndItem, WM_GETFONT, 0, 0) as HFONT;
        let saved = SaveDC(item.hDC);
        if !font.is_null() {
            SelectObject(item.hDC, font);
        }
        if item.CtlType == ODT_COMBOBOX {
            let closed = item.itemState & ODS_COMBOBOXEDIT != 0;
            let selected = !closed && item.itemState & ODS_SELECTED != 0;
            let disabled =
                item.itemState & ODS_DISABLED != 0 || IsWindowEnabled(item.hwndItem) == 0;
            let bg = if selected { p.accent } else { p.control };
            fill(item.hDC, rect, bg);
            let caption = if item.itemID == u32::MAX {
                "Choose…".into()
            } else {
                let len = SendMessageW(item.hwndItem, CB_GETLBTEXTLEN, item.itemID as usize, 0);
                if len < 0 {
                    String::new()
                } else {
                    let mut value = vec![0u16; len as usize + 1];
                    let n = SendMessageW(
                        item.hwndItem,
                        CB_GETLBTEXT,
                        item.itemID as usize,
                        value.as_mut_ptr() as isize,
                    );
                    if n < 0 {
                        String::new()
                    } else {
                        String::from_utf16_lossy(&value[..n as usize])
                    }
                }
            };
            let fg = if selected {
                p.on_accent
            } else if disabled || item.itemID == u32::MAX {
                p.disabled_text
            } else {
                p.text
            };
            text(
                item.hDC,
                RECT {
                    left: rect.left + px(dt::RELATED),
                    right: rect.right - px(dt::MICRO),
                    ..rect
                },
                &caption,
                fg,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
            );
            if item.itemState & ODS_FOCUS != 0 {
                focus_outline(
                    item.hDC,
                    rect,
                    if selected { p.on_accent } else { p.focus },
                    px(dt::FOCUS_BORDER).max(1),
                );
            }
        } else if item.CtlType == ODT_STATIC
            && !GetPropW(item.hwndItem, w!("KaijuNavBackdrop")).is_null()
        {
            fill(item.hDC, rect, p.background);
            let mut track = rect;
            track.right -= 1;
            track.bottom -= 1;
            rounded(
                item.hDC,
                track,
                px(2 * dt::CONTROL_RADIUS),
                p.control,
                if p.appearance == Appearance::HighContrast {
                    p.border
                } else {
                    p.control
                },
                px(dt::BORDER).max(1),
            );
        } else if item.CtlType == ODT_STATIC
            && !GetPropW(item.hwndItem, w!("KaijuBatteryLevel")).is_null()
        {
            let percent = (GetPropW(item.hwndItem, w!("KaijuBatteryLevel")) as usize)
                .saturating_sub(1)
                .min(100);
            fill(item.hDC, rect, p.surface);
            let mut track = rect;
            track.right -= 1;
            track.bottom -= 1;
            rounded(
                item.hDC,
                track,
                px(dt::CONTROL_RADIUS),
                p.control,
                p.border,
                px(dt::BORDER).max(1),
            );
            let span = (track.right - track.left - 2).max(0);
            let end = track.left + 1 + (span as i64 * percent as i64 / 100) as i32;
            if end > track.left + 1 {
                let filled = RECT {
                    left: track.left + 1,
                    right: end,
                    top: track.top + 1,
                    bottom: track.bottom - 1,
                };
                let color = if percent <= 20 { p.warning } else { p.accent };
                rounded(
                    item.hDC,
                    filled,
                    px(dt::CONTROL_RADIUS),
                    color,
                    color,
                    px(dt::BORDER).max(1),
                );
            }
        } else if item.CtlType == ODT_STATIC || (item.CtlType == ODT_BUTTON && item.CtlID == 0) {
            // Decorative sections expose static text, not disabled actions.
            fill(item.hDC, rect, p.background);
            let mut frame = rect;
            frame.right -= 1;
            frame.bottom -= 1;
            rounded(
                item.hDC,
                frame,
                px(dt::CARD_RADIUS),
                p.surface,
                if p.appearance == Appearance::HighContrast {
                    p.border
                } else {
                    p.surface
                },
                px(dt::BORDER).max(1),
            );
            let header = RECT {
                left: rect.left + px(dt::PANEL_INSET),
                top: rect.top + px(dt::RELATED),
                right: rect.right - px(dt::PANEL_INSET),
                bottom: rect.bottom - px(dt::PANEL_INSET),
            };
            text(
                item.hDC,
                header,
                &read_control_caption(item.hwndItem),
                p.text,
                DT_LEFT | DT_WORDBREAK | DT_NOPREFIX,
            );
        } else if item.CtlType == ODT_BUTTON {
            let id = item.CtlID as u16;
            let nav = [TAB_DISPLAYS, TAB_MONITORS, TAB_DEVICES].contains(&id);
            let header = nav || id == REFRESH || id == STATUS_DETAILS;
            let rail = nav && !GetPropW(item.hwndItem, w!("KaijuSidebarTab")).is_null();
            let high_contrast = p.appearance == Appearance::HighContrast;
            let active = nav && !GetPropW(item.hwndItem, w!("KaijuCurrentTab")).is_null();
            let hover = !GetPropW(item.hwndItem, w!("KaijuHovered")).is_null();
            let disabled = item.itemState & ODS_DISABLED != 0;
            let pressed = item.itemState & ODS_SELECTED != 0;
            let primary = [PREVIEW, TOPOLOGY_PREVIEW, KEEP].contains(&id) && !disabled;
            let surrounding = if nav {
                p.control
            } else if header {
                p.background
            } else {
                p.surface
            };
            fill(item.hDC, rect, surrounding);
            let (bg, border, fg) = if nav {
                if active && p.appearance == Appearance::HighContrast {
                    (p.accent, p.accent, p.on_accent)
                } else if active {
                    (
                        p.raised,
                        p.raised,
                        if disabled {
                            p.disabled_text
                        } else {
                            p.accent_text
                        },
                    )
                } else if disabled {
                    (p.control, p.control, p.disabled_text)
                } else if pressed {
                    (
                        p.pressed,
                        if high_contrast { p.border } else { p.pressed },
                        p.text,
                    )
                } else if hover {
                    (
                        p.hover,
                        if high_contrast { p.border } else { p.hover },
                        p.text,
                    )
                } else {
                    (p.control, p.control, p.secondary)
                }
            } else if primary {
                (
                    if pressed {
                        p.accent_pressed
                    } else if hover {
                        p.accent_hover
                    } else {
                        p.accent
                    },
                    p.accent,
                    p.on_accent,
                )
            } else if disabled {
                (
                    p.control,
                    if high_contrast { p.border } else { p.control },
                    p.disabled_text,
                )
            } else {
                (
                    if pressed {
                        p.pressed
                    } else if hover {
                        p.hover
                    } else {
                        p.control
                    },
                    if high_contrast || [REVERT, DDC_INPUT_SET, SWAP].contains(&id) {
                        p.border
                    } else if pressed || hover {
                        p.separator
                    } else {
                        p.control
                    },
                    p.text,
                )
            };
            let mut box_rect = rect;
            box_rect.right -= 1;
            box_rect.bottom -= 1;
            // Inactive navigation sits on the shared segment surface; only
            // selection/hover/focus introduces a raised capsule.
            if !nav || active || hover || pressed {
                rounded(
                    item.hDC,
                    box_rect,
                    px(dt::CONTROL_RADIUS),
                    bg,
                    border,
                    px(if active && p.appearance == Appearance::HighContrast {
                        dt::FOCUS_BORDER
                    } else {
                        dt::BORDER
                    })
                    .max(1),
                );
            }
            let caption = read_control_caption(item.hwndItem);
            let mut label_rect = RECT {
                left: rect.left + px(dt::RELATED),
                right: rect.right - px(dt::RELATED),
                ..rect
            };
            let mut align = DT_CENTER;
            if nav {
                let glyph = match id {
                    TAB_DISPLAYS => NavGlyph::Displays,
                    TAB_MONITORS => NavGlyph::Monitors,
                    _ => NavGlyph::Devices,
                };
                let chars = caption.encode_utf16().collect::<Vec<_>>();
                let mut size = SIZE::default();
                GetTextExtentPoint32W(item.hDC, chars.as_ptr(), chars.len() as i32, &mut size);
                let glyph_size = px(20).min((rect.bottom - rect.top - px(dt::RELATED)).max(1));
                let glyph_gap = px(dt::RELATED);
                let together = size.cx + glyph_size + glyph_gap;
                if together <= label_rect.right - label_rect.left {
                    let left = if rail {
                        label_rect.left + px(dt::MICRO)
                    } else {
                        label_rect.left + (label_rect.right - label_rect.left - together) / 2
                    };
                    let top = rect.top + (rect.bottom - rect.top - glyph_size) / 2;
                    nav_glyphs::draw(
                        item.hDC,
                        glyph,
                        RECT {
                            left,
                            top,
                            right: left + glyph_size,
                            bottom: top + glyph_size,
                        },
                        fg,
                        bg,
                    );
                    label_rect.left = left + glyph_size + glyph_gap;
                    align = DT_LEFT;
                } else if rail {
                    align = DT_LEFT;
                }
                // Shape as well as colour marks the selection; the raised
                // native segment and small indicator remain visible with
                // hover, and Windows exposes the current tab by name.
                if active && !high_contrast {
                    let marker = if rail {
                        RECT {
                            left: rect.left + px(dt::MICRO),
                            right: rect.left + px(dt::MICRO) + px(2),
                            top: rect.top + px(dt::RELATED),
                            bottom: rect.bottom - px(dt::RELATED),
                        }
                    } else {
                        let cx = (rect.left + rect.right) / 2;
                        RECT {
                            left: cx - px(dt::RELATED),
                            right: cx + px(dt::RELATED),
                            top: rect.bottom - px(dt::MICRO),
                            bottom: rect.bottom - px(2),
                        }
                    };
                    fill(item.hDC, marker, p.accent);
                }
            }
            text(
                item.hDC,
                label_rect,
                &caption,
                fg,
                align | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
            );
            if item.itemState & ODS_FOCUS != 0 {
                focus_outline(
                    item.hDC,
                    rect,
                    if primary || (nav && active && p.appearance == Appearance::HighContrast) {
                        p.on_accent
                    } else {
                        p.focus
                    },
                    px(dt::FOCUS_BORDER).max(1),
                );
            }
        } else {
            RestoreDC(item.hDC, saved);
            return 0;
        }
        RestoreDC(item.hDC, saved);
    }
    1
}
fn focus_outline(hdc: HDC, mut rect: RECT, color: u32, thickness: i32) {
    unsafe {
        InflateRect(&mut rect, -thickness - 1, -thickness - 1);
        let pen = CreatePen(PS_SOLID as i32, thickness, color);
        if !pen.is_null() {
            let prev = SelectObject(hdc, pen);
            let brush = SelectObject(hdc, GetStockObject(NULL_BRUSH));
            RoundRect(
                hdc,
                rect.left,
                rect.top,
                rect.right,
                rect.bottom,
                thickness * 3,
                thickness * 3,
            );
            SelectObject(hdc, brush);
            SelectObject(hdc, prev);
            DeleteObject(pen);
        }
    }
}

fn show_tray_menu(
    hwnd: HWND,
    point: POINT,
    data: NOTIFYICONDATAW,
    battery_enabled: bool,
    floating_enabled: bool,
    startup: Option<crate::startup::StartupState>,
) {
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        AppendMenuW(menu, MF_STRING, TRAY_OPEN as usize, w!("&Open dashboard"));
        AppendMenuW(
            menu,
            MF_STRING
                | if battery_enabled {
                    MF_CHECKED
                } else {
                    MF_UNCHECKED
                },
            TRAY_BATTERY_TOGGLE as usize,
            w!("Show &battery on taskbar"),
        );
        AppendMenuW(
            menu,
            MF_STRING
                | if floating_enabled {
                    MF_CHECKED
                } else {
                    MF_UNCHECKED
                },
            TRAY_FLOAT_TOGGLE as usize,
            w!("Allow &floating battery strip"),
        );
        AppendMenuW(
            menu,
            MF_STRING,
            TRAY_ICON_SETTINGS as usize,
            w!("Taskbar &icon settings"),
        );
        AppendMenuW(
            menu,
            MF_STRING
                | if battery_enabled {
                    MF_ENABLED
                } else {
                    MF_GRAYED
                },
            TRAY_RETRY_STRIP as usize,
            w!("&Retry battery strip"),
        );
        let (flags, caption) = match startup {
            Some(crate::startup::StartupState::Off) => (MF_UNCHECKED, w!("&Launch at startup")),
            Some(crate::startup::StartupState::Current) => (MF_CHECKED, w!("&Launch at startup")),
            Some(crate::startup::StartupState::OtherCopy) => {
                (MF_CHECKED, w!("&Launch at startup (other copy)"))
            }
            None => (
                MF_GRAYED | MF_UNCHECKED,
                w!("Launch at startup (unavailable)"),
            ),
        };
        AppendMenuW(
            menu,
            MF_STRING | flags,
            TRAY_STARTUP_TOGGLE as usize,
            caption,
        );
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
            TRAY_BATTERY_TOGGLE => {
                PostMessageW(hwnd, WM_COMMAND, TRAY_BATTERY_TOGGLE as usize, 0);
            }
            TRAY_FLOAT_TOGGLE => {
                PostMessageW(hwnd, WM_COMMAND, TRAY_FLOAT_TOGGLE as usize, 0);
            }
            TRAY_STARTUP_TOGGLE => {
                PostMessageW(hwnd, WM_COMMAND, TRAY_STARTUP_TOGGLE as usize, 0);
            }
            TRAY_ICON_SETTINGS => {
                PostMessageW(hwnd, WM_COMMAND, TRAY_ICON_SETTINGS as usize, 0);
            }
            TRAY_RETRY_STRIP => {
                PostMessageW(hwnd, WM_COMMAND, TRAY_RETRY_STRIP as usize, 0);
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
#[cfg(test)]
fn control_text(hwnd: HWND) -> String {
    read_control_caption(hwnd)
}

// Allow every backend-valid profile/preset name, including supplementary
// Unicode characters. Actual name and chord validation remains in storage.
// Win32 EM_SETLIMITTEXT doesn't limit WM_SETTEXT, so also bound readback.
const EDIT_TEXT_LIMIT: usize = 256;
fn read_edit_text(hwnd: HWND) -> Result<String, String> {
    unsafe {
        if IsWindow(hwnd) == 0 {
            return Err("The edit field is no longer available.".into());
        }
        SetLastError(0);
        let length = GetWindowTextLengthW(hwnd).max(0) as usize;
        if length == 0 && GetLastError() != 0 {
            return Err("Could not read the edit field. Try again.".into());
        }
        if length > EDIT_TEXT_LIMIT {
            return Err("The entered text is too long. Shorten it before saving.".into());
        }
        let mut text = vec![0u16; length + 1];
        SetLastError(0);
        let copied = GetWindowTextW(hwnd, text.as_mut_ptr(), text.len() as i32).max(0) as usize;
        if copied != length || (copied == 0 && GetLastError() != 0) {
            return Err("Could not read the complete edit field. Try again.".into());
        }
        String::from_utf16(&text[..copied]).map_err(|_| {
            "The entered text contains invalid Unicode. Correct it before saving.".into()
        })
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
fn system_wheel_lines() -> u32 {
    let mut lines = 3u32;
    unsafe {
        SystemParametersInfoW(
            SPI_GETWHEELSCROLLLINES,
            0,
            (&mut lines as *mut u32).cast(),
            0,
        );
    }
    lines
}
fn is_button(hwnd: HWND) -> bool {
    unsafe {
        let mut name = [0u16; 16];
        let len = GetClassNameW(hwnd, name.as_mut_ptr(), name.len() as i32);
        len > 0 && String::from_utf16_lossy(&name[..len as usize]).eq_ignore_ascii_case("Button")
    }
}
fn is_combo(hwnd: HWND) -> bool {
    unsafe {
        let mut name = [0u16; 32];
        let len = GetClassNameW(hwnd, name.as_mut_ptr(), name.len() as i32);
        len > 0 && String::from_utf16_lossy(&name[..len as usize]).eq_ignore_ascii_case("ComboBox")
    }
}

struct Placement {
    hwnd: HWND,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    combo: bool,
}
struct PositionBatch {
    parent: HWND,
    items: Vec<Placement>,
    measure_only: bool,
}
impl PositionBatch {
    fn new(parent: HWND) -> Self {
        Self {
            parent,
            items: vec![],
            measure_only: false,
        }
    }
    fn place(&mut self, hwnd: HWND, x: i32, y: i32, width: i32, height: i32) {
        if hwnd.is_null() || self.measure_only {
            return;
        }
        let w = width.max(0);
        let h = height.max(0);
        let combo = is_combo(hwnd);
        unsafe {
            let mut current = RECT::default();
            let got_rect = GetWindowRect(hwnd, &mut current) != 0;
            if got_rect {
                MapWindowPoints(
                    null_mut(),
                    self.parent,
                    (&mut current as *mut RECT).cast(),
                    2,
                );
                // ComboBox reports collapsed HWND height, whereas SetWindowPos's
                // requested height controls its expanded list. Compare the last
                // successful list height, not the short collapsed window.
                let same_height = if combo {
                    GetPropW(hwnd, w!("KaijuComboHeight")) as usize == h as usize + 1
                } else {
                    current.bottom - current.top == h
                };
                if current.left == x
                    && current.top == y
                    && current.right - current.left == w
                    && same_height
                {
                    return;
                }
            }
        }
        self.items.push(Placement {
            hwnd,
            x,
            y,
            w,
            h,
            combo,
        });
    }
    fn apply(self) {
        if self.items.is_empty() {
            return;
        }
        unsafe {
            let mut batch = BeginDeferWindowPos(self.items.len() as i32);
            if !batch.is_null() {
                for p in &self.items {
                    batch = DeferWindowPos(
                        batch,
                        p.hwnd,
                        null_mut(),
                        p.x,
                        p.y,
                        p.w,
                        p.h,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                    if batch.is_null() {
                        break;
                    }
                }
            }
            let ok = !batch.is_null() && EndDeferWindowPos(batch) != 0;
            for p in &self.items {
                // DeferWindowPos's failure abandons the batch. Still lay the
                // controls out safely, without MoveWindow's synchronous redraw.
                let moved = ok
                    || SetWindowPos(
                        p.hwnd,
                        null_mut(),
                        p.x,
                        p.y,
                        p.w,
                        p.h,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    ) != 0;
                if moved && p.combo {
                    SetPropW(p.hwnd, w!("KaijuComboHeight"), (p.h as usize + 1) as _);
                    SendMessageW(
                        p.hwnd,
                        CB_SETDROPPEDWIDTH,
                        p.w.max(dip_to_px(380, GetDpiForWindow(p.hwnd))) as usize,
                        0,
                    );
                }
            }
        }
    }
}

fn child(parent: HWND, class: PCWSTR, text: &str, style: u32, ex_style: u32, id: u16) -> HWND {
    let text = wide(text);
    unsafe {
        let hwnd = CreateWindowExW(
            ex_style,
            class,
            text.as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS | style,
            0,
            0,
            0,
            0,
            parent,
            id as usize as HMENU,
            GetModuleHandleW(null()),
            null::<c_void>(),
        );
        if !hwnd.is_null() {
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

fn group(parent: HWND, caption: &str) -> HWND {
    child(
        parent,
        w!("STATIC"),
        caption,
        WS_GROUP | SS_OWNERDRAW | SS_NOPREFIX,
        0,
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
        SendMessageW(handle, EM_SETLIMITTEXT, EDIT_TEXT_LIMIT, 0);
    }
    handle
}
fn combo(parent: HWND, id: u16) -> HWND {
    child(
        parent,
        w!("COMBOBOX"),
        "",
        WS_TABSTOP
            | WS_VSCROLL
            | CBS_DROPDOWNLIST as u32
            | CBS_OWNERDRAWFIXED as u32
            | CBS_HASSTRINGS as u32,
        0,
        id,
    )
}

fn set_text(hwnd: HWND, value: &str) {
    if read_control_caption(hwnd) == value {
        return;
    }
    let text = wide(value);
    unsafe {
        SetWindowTextW(hwnd, text.as_ptr());
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn last_error(context: &str) -> String {
    format!("{context}: {}", std::io::Error::last_os_error())
}

#[cfg(test)]
#[path = "ui_smoke_tests.rs"]
mod smoke_tests;
