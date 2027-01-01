//! Fluent-inspired appearance on a native Win32 trackbar (not a replacement
//! control). The system owns range, mouse capture, keyboard and MSAA semantics.
//! See <https://fluent2.microsoft.design/components/web/react/core/slider/usage/>,
//! <https://fluent2.microsoft.design/shapes/> and
//! <https://learn.microsoft.com/windows/win32/controls/nm-customdraw-trackbar>.
//! All dimensions use the shared 4-DIP rhythm; paint inside the native hitbox.

#[path = "slider_geometry.rs"]
mod geometry;
use geometry::{BoxRect, PaintGeometry, layout};

use std::ptr::null;
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, RECT},
    Graphics::Gdi::*,
    UI::{
        Controls::*,
        HiDpi::GetDpiForWindow,
        Input::KeyboardAndMouse::{GetCapture, GetFocus, IsWindowEnabled},
        WindowsAndMessaging::*,
    },
};
use windows_sys::core::w;

use crate::design_tokens as dt;
use crate::display_map::{fill, rounded};
use crate::theme::{self, Appearance, Palette};

// Request a generously sized native thumb inside the 44–48 DIP slider row;
// the actual rectangle returned by Windows is the final authority on size.
const NATIVE_THUMB_LENGTH: i32 = dt::LARGE;
const VISUAL_THUMB_SIZE: i32 = 5 * dt::UNIT;
const INNER_DOT_SIZE: i32 = 2 * dt::UNIT;
const TRACK_HEIGHT: i32 = dt::MICRO;
// windows-sys does not export this Win32 trackbar message (WM_USER).
const TBM_GETPOS: u32 = WM_USER;

fn px(value: i32, dpi: u32) -> i32 {
    let scale = dpi.max(96);
    ((i64::from(value) * i64::from(scale) + 48) / 96).clamp(1, i64::from(i32::MAX)) as i32
}

pub fn is_trackbar(hwnd: HWND) -> bool {
    let mut class = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32) }.max(0) as usize;
    class[..n]
        .iter()
        .copied()
        .eq("msctls_trackbar32".encode_utf16())
}

/// Call once after creating TRACKBAR_CLASSW + TBS_FIXEDLENGTH. The native
/// class remains focusable, keyboard-controlled, and MSAA-readable.
pub fn configure(hwnd: HWND, initial: u8, dpi: u32) {
    if hwnd.is_null() {
        return;
    }
    unsafe {
        SendMessageW(hwnd, TBM_SETRANGEMIN, 0, 0);
        SendMessageW(hwnd, TBM_SETRANGEMAX, 0, 100);
        SendMessageW(hwnd, TBM_SETLINESIZE, 0, 1);
        SendMessageW(hwnd, TBM_SETPAGESIZE, 0, 10);
        SendMessageW(hwnd, TBM_SETPOS, 1, initial.min(100) as isize);
    }
    update_dpi(hwnd, dpi);
}

/// Native thumb length is a pixel-valued parameter; refresh after a real DPI
/// change, without reconfiguring range or resetting the current value.
pub fn update_dpi(hwnd: HWND, dpi: u32) {
    if hwnd.is_null() {
        return;
    }
    unsafe {
        let length = px(NATIVE_THUMB_LENGTH, dpi) as usize;
        if GetWindowLongW(hwnd, GWL_STYLE) as u32 & TBS_FIXEDLENGTH != 0
            && SendMessageW(hwnd, TBM_GETTHUMBLENGTH, 0, 0) != length as isize
        {
            SendMessageW(hwnd, TBM_SETTHUMBLENGTH, length, 0);
        }
        InvalidateRect(hwnd, null(), 0);
    }
}

impl From<RECT> for BoxRect {
    fn from(value: RECT) -> Self {
        Self {
            left: value.left,
            top: value.top,
            right: value.right,
            bottom: value.bottom,
        }
    }
}

impl From<BoxRect> for RECT {
    fn from(value: BoxRect) -> Self {
        Self {
            left: value.left,
            top: value.top,
            right: value.right,
            bottom: value.bottom,
        }
    }
}

#[derive(Clone, Copy)]
struct AppearanceState {
    enabled: bool,
    focused: bool,
    hovered: bool,
    pressed: bool,
}

fn draw_focus(dc: HDC, bounds: BoxRect, dpi: u32, color: u32) {
    let stroke = px(dt::FOCUS_BORDER, dpi);
    // The outline follows the actual keyboard control, not just the knob.
    let pad = stroke.saturating_add(px(dt::BORDER, dpi));
    let rect = RECT {
        left: bounds.left.saturating_add(pad),
        top: bounds.top.saturating_add(pad),
        right: bounds.right.saturating_sub(pad),
        bottom: bounds.bottom.saturating_sub(pad),
    };
    if rect.right <= rect.left || rect.bottom <= rect.top {
        return;
    }
    unsafe {
        let pen = CreatePen(PS_SOLID, stroke, color);
        if pen.is_null() {
            return;
        }
        let previous_pen = SelectObject(dc, pen);
        let previous_brush = SelectObject(dc, GetStockObject(NULL_BRUSH));
        if !previous_pen.is_null()
            && previous_pen as isize != -1
            && !previous_brush.is_null()
            && previous_brush as isize != -1
        {
            let radius = px(dt::CONTROL_RADIUS, dpi);
            RoundRect(
                dc,
                rect.left,
                rect.top,
                rect.right,
                rect.bottom,
                radius,
                radius,
            );
        }
        if !previous_brush.is_null() && previous_brush as isize != -1 {
            SelectObject(dc, previous_brush);
        }
        if !previous_pen.is_null() && previous_pen as isize != -1 {
            SelectObject(dc, previous_pen);
        }
        DeleteObject(pen);
    }
}

fn draw_slider(
    dc: HDC,
    bounds: BoxRect,
    g: PaintGeometry,
    dpi: u32,
    p: Palette,
    state: AppearanceState,
) {
    let border = px(dt::BORDER, dpi);
    let ring = px(dt::FOCUS_BORDER, dpi);
    let high_contrast = p.appearance == Appearance::HighContrast;
    // Contrast themes can intentionally choose disparate highlight colors.
    // Use their configured foreground/background pair for a filled-vs-hollow
    // slider, while normal themes keep the semantic accent states.
    let active = if !state.enabled {
        p.disabled_text
    } else if high_contrast {
        p.text
    } else if state.pressed {
        p.accent_pressed
    } else if state.hovered {
        p.accent_hover
    } else {
        p.accent
    };
    fill(dc, bounds.into(), p.surface);
    let track_outline = if high_contrast { p.text } else { p.border };
    rounded(
        dc,
        g.track.into(),
        g.track.height(),
        p.control,
        track_outline,
        border,
    );
    if let Some(active_track) = g.fill {
        let radius = active_track.height().min(active_track.width());
        rounded(dc, active_track.into(), radius, active, active, border);
    }

    let outline = if state.enabled { active } else { track_outline };
    let interior = if state.enabled { p.raised } else { p.control };
    let stroke = ring.min((g.knob.width() / 3).max(1));
    rounded(dc, g.knob.into(), g.knob.width(), interior, outline, stroke);
    if state.enabled {
        // Ring + center dot directly show an adjustable value. Disabled
        // controls retain the outline but are hollow, not only recolored.
        let inner_size =
            px(INNER_DOT_SIZE, dpi).min(g.knob.width().saturating_sub(stroke * 2 + border * 2));
        if inner_size >= 2 {
            let inner = g.knob.centered_square(inner_size);
            rounded(
                dc,
                inner.into(),
                inner.width(),
                active,
                active,
                border.min(inner.width() / 2),
            );
        }
    }

    if state.enabled && state.focused {
        draw_focus(dc, bounds, dpi, p.focus);
    }
}

/// WM_NOTIFY handler for native horizontal trackbars only. Return default
/// processing for other controls, unsupported geometry or lesser paint stages.
pub fn draw_notification(lparam: LPARAM) -> LRESULT {
    let Some(header) = (unsafe { (lparam as *const NMHDR).as_ref() }) else {
        return 0;
    };
    if header.code != NM_CUSTOMDRAW {
        return 0;
    }
    let hwnd = header.hwndFrom;
    if !is_trackbar(hwnd) {
        return CDRF_DODEFAULT as LRESULT;
    }
    unsafe {
        let item = &*(lparam as *const NMCUSTOMDRAW);
        if item.dwDrawStage != CDDS_PREPAINT
            || GetWindowLongW(hwnd, GWL_STYLE) as u32 & TBS_VERT != 0
            || item.hdc.is_null()
        {
            return CDRF_DODEFAULT as LRESULT;
        }
        let mut bounds = RECT::default();
        let mut channel = RECT::default();
        let mut thumb = RECT::default();
        GetClientRect(hwnd, &mut bounds);
        SendMessageW(
            hwnd,
            TBM_GETCHANNELRECT,
            0,
            (&mut channel as *mut RECT) as isize,
        );
        SendMessageW(
            hwnd,
            TBM_GETTHUMBRECT,
            0,
            (&mut thumb as *mut RECT) as isize,
        );
        let position = SendMessageW(hwnd, TBM_GETPOS, 0, 0) as i32;
        let min = SendMessageW(hwnd, TBM_GETRANGEMIN, 0, 0) as i32;
        let max = SendMessageW(hwnd, TBM_GETRANGEMAX, 0, 0) as i32;
        let dpi = GetDpiForWindow(hwnd).max(96);
        let Some(g) = layout(
            bounds.into(),
            channel.into(),
            thumb.into(),
            position,
            min,
            max,
            px(TRACK_HEIGHT, dpi),
            px(VISUAL_THUMB_SIZE, dpi),
        ) else {
            return CDRF_DODEFAULT as LRESULT;
        };
        let state = AppearanceState {
            enabled: IsWindowEnabled(hwnd) != 0,
            focused: GetFocus() == hwnd,
            // The existing focus subclass registers only paint-time hover;
            // it leaves all mouse, key, capture and accessibility handling native.
            hovered: !GetPropW(hwnd, w!("KaijuHovered")).is_null(),
            pressed: GetCapture() == hwnd,
        };
        let saved = SaveDC(item.hdc);
        if saved == 0 {
            return CDRF_DODEFAULT as LRESULT;
        }
        draw_slider(item.hdc, bounds.into(), g, dpi, theme::current(), state);
        RestoreDC(item.hdc, saved);
        CDRF_SKIPDEFAULT as LRESULT
    }
}
