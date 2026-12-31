// A small, double-buffered native desktop layout canvas. Coordinates in this
// module are presentation only; layout.rs is the source of truth for validation.
use std::cell::RefCell;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, GetFocus, GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_DOWN, VK_LEFT,
    VK_RIGHT, VK_SHIFT, VK_SPACE, VK_UP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::core::{PCWSTR, w};

use crate::layout::snap_move;
use crate::model::{DisplayPosition, DisplayTile};

#[path = "map_selection.rs"]
mod selection;

const CLASS: PCWSTR = w!("KaijusDashboardDisplayMap");
pub const MAP_CHANGED: u32 = WM_APP + 5;

pub const BACKGROUND: u32 = rgb(15, 22, 35);
pub const CARD: u32 = rgb(23, 33, 48);
pub const MAP_BG: u32 = rgb(11, 18, 29);
pub const BORDER: u32 = rgb(46, 65, 87);
pub const TEXT: u32 = rgb(231, 242, 252);
pub const MUTED: u32 = rgb(159, 180, 201);
pub const ACCENT: u32 = rgb(70, 218, 224);
pub const LIME: u32 = rgb(173, 228, 112);
pub const AMBER: u32 = rgb(255, 189, 112);

pub const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    r as u32 | ((g as u32) << 8) | ((b as u32) << 16)
}

#[derive(Clone, Copy)]
struct Transform {
    scale: f64,
    left: f64,
    top: f64,
}

impl Transform {
    // Fit all monitors while leaving room for moving one by a reasonable
    // distance. Negative logical positions stay negative in the inverse map.
    fn fit(tiles: &[DisplayTile], width: i32, height: i32, pad: i32) -> Self {
        if tiles.is_empty() {
            return Self {
                scale: 1.0,
                left: 0.0,
                top: 0.0,
            };
        }
        let min_x = tiles.iter().map(|t| i64::from(t.x)).min().unwrap_or(0) as f64;
        let min_y = tiles.iter().map(|t| i64::from(t.y)).min().unwrap_or(0) as f64;
        let max_x = tiles
            .iter()
            .map(|t| i64::from(t.x) + i64::from(t.width))
            .max()
            .unwrap_or(1) as f64;
        let max_y = tiles
            .iter()
            .map(|t| i64::from(t.y) + i64::from(t.height))
            .max()
            .unwrap_or(1) as f64;
        let span_x = (max_x - min_x).max(1.0);
        let span_y = (max_y - min_y).max(1.0);
        let avail_x = (width - 2 * pad).max(1) as f64;
        let avail_y = (height - 2 * pad).max(1) as f64;
        let scale = (avail_x / span_x).min(avail_y / span_y).max(0.00001);
        Self {
            scale,
            left: (width as f64 - span_x * scale) / 2.0 - min_x * scale,
            top: (height as f64 - span_y * scale) / 2.0 - min_y * scale,
        }
    }

    fn rect(&self, tile: &DisplayTile) -> RECT {
        let left = (f64::from(tile.x) * self.scale + self.left).round() as i32;
        let top = (f64::from(tile.y) * self.scale + self.top).round() as i32;
        RECT {
            left,
            top,
            right: ((f64::from(tile.x) + f64::from(tile.width)) * self.scale + self.left).round()
                as i32,
            bottom: ((f64::from(tile.y) + f64::from(tile.height)) * self.scale + self.top).round()
                as i32,
        }
    }

    fn delta(&self, px: i32) -> i32 {
        (f64::from(px) / self.scale).round() as i32
    }
}

struct Drag {
    device: String,
    original: DisplayTile,
    start: POINT,
    transform: Transform,
    candidate: Option<Vec<DisplayPosition>>,
    ghost: Option<DisplayTile>,
    moved: bool,
}

#[derive(Default)]
struct State {
    original: Vec<DisplayTile>,
    draft: Vec<DisplayTile>,
    selected: Option<String>,
    drag: Option<Drag>,
    enabled: bool,
    font: HFONT,
    note: String,
    names: Vec<(String, String)>,
}

impl State {
    fn is_dirty(&self) -> bool {
        self.original.iter().any(|t| {
            self.draft
                .iter()
                .find(|d| d.device_name.eq_ignore_ascii_case(&t.device_name))
                .is_some_and(|d| (d.x, d.y) != (t.x, t.y))
        })
    }

    fn apply_positions(&mut self, positions: &[DisplayPosition]) {
        for tile in &mut self.draft {
            if let Some(position) = positions
                .iter()
                .find(|p| p.device_name.eq_ignore_ascii_case(&tile.device_name))
            {
                tile.x = position.x;
                tile.y = position.y;
            }
        }
    }

    fn caption(&self, tile: &DisplayTile) -> String {
        let number = self
            .original
            .iter()
            .position(|x| x.device_name.eq_ignore_ascii_case(&tile.device_name))
            .map(|n| n + 1)
            .unwrap_or(0);
        let name = self
            .names
            .iter()
            .find(|(id, _)| id.eq_ignore_ascii_case(&tile.device_name))
            .map(|(_, name)| name.as_str())
            .unwrap_or(tile.device_name.as_str());
        format!("{number}  •  {name}")
    }

    fn stage(&mut self, positions: &[DisplayPosition]) {
        self.apply_positions(positions);
        self.note = if self.is_dirty() {
            "Arrangement staged. Preview to apply temporarily.".into()
        } else {
            "Matches the current Windows arrangement.".into()
        };
    }

    fn note(&self) -> String {
        if !self.note.is_empty() {
            return self.note.clone();
        }
        if self.original.is_empty() {
            return "Waiting for the Windows display arrangement…".into();
        }
        if self.original.len() == 1 {
            return "Only one display is currently available.".into();
        }
        if !self.enabled {
            return "Arrangement controls are temporarily unavailable.".into();
        }
        if let Some(tile) = self.selected.as_ref().and_then(|id| {
            self.draft
                .iter()
                .find(|d| d.device_name.eq_ignore_ascii_case(id))
        }) {
            return format!("{} — drag, or use arrow keys to nudge.", self.caption(tile));
        }
        "Drag a display to move it. Tab to the map; Space selects a display.".into()
    }
}

pub struct DisplayMap {
    pub hwnd: HWND,
}

impl DisplayMap {
    pub fn register() -> bool {
        unsafe {
            let class = WNDCLASSW {
                lpfnWndProc: Some(map_proc),
                hInstance: GetModuleHandleW(null()),
                hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                lpszClassName: CLASS,
                ..Default::default()
            };
            RegisterClassW(&class) != 0
        }
    }

    pub fn create(parent: HWND) -> Self {
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                CLASS,
                w!("Display arrangement map"),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP,
                0,
                0,
                0,
                0,
                parent,
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            )
        };
        if !hwnd.is_null() {
            let state = Box::new(RefCell::new(State::default()));
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
            }
        }
        Self { hwnd }
    }

    fn with_state<T>(&self, f: impl FnOnce(&mut State) -> T) -> Option<T> {
        let state = unsafe {
            (GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *const RefCell<State>).as_ref()?
        };
        let mut state = state.try_borrow_mut().ok()?;
        Some(f(&mut state))
    }

    pub fn set_tiles(&self, tiles: Vec<DisplayTile>) {
        let changed = self
            .with_state(|state| {
                // A harmless reordered observation must not interrupt a drag or
                // reshuffle its staged positions. A real topology change clears
                // the stale drag and preserves selection only by physical route.
                if selection::same_observation(&state.original, &tiles) {
                    return false;
                }
                state.selected =
                    selection::carry_selection(state.selected.as_deref(), &state.original, &tiles);
                state.drag = None;
                state.original = tiles.clone();
                state.draft = tiles;
                state.note.clear();
                true
            })
            .unwrap_or(false);
        if changed {
            self.end_capture();
            self.repaint();
        }
    }

    pub fn set_names(&self, names: Vec<(String, String)>) {
        if self
            .with_state(|state| {
                if state.names == names {
                    return false;
                }
                state.names = names;
                true
            })
            .unwrap_or(false)
        {
            self.repaint();
        }
    }

    pub fn set_editable(&self, editable: bool, reason: Option<&str>) {
        self.with_state(|state| {
            if state.enabled != editable {
                state.drag = None;
                state.note.clear();
            }
            state.enabled = editable;
            if let Some(reason) = reason {
                state.note = reason.to_owned();
            }
        });
        if !editable {
            self.end_capture();
        }
        self.repaint();
    }

    pub fn set_font(&self, font: HFONT) {
        self.with_state(|state| state.font = font);
        self.repaint();
    }

    pub fn reset(&self) {
        self.with_state(|state| {
            state.drag = None;
            state.draft = state.original.clone();
            state.note.clear();
        });
        self.end_capture();
        self.repaint();
    }

    pub fn proposal(&self) -> Option<(Vec<DisplayTile>, Vec<DisplayPosition>)> {
        self.with_state(|state| {
            if !state.enabled || !state.is_dirty() || state.drag.is_some() {
                return None;
            }
            Some((
                state.original.clone(),
                state
                    .draft
                    .iter()
                    .map(|t| DisplayPosition {
                        device_name: t.device_name.clone(),
                        x: t.x,
                        y: t.y,
                    })
                    .collect(),
            ))
        })
        .flatten()
    }

    /// The current explicitly selected display; never infer selection from a
    /// reused DISPLAYn name after hotplug or topology change.
    pub fn selected_device(&self) -> Option<String> {
        self.with_state(|state| state.selected.clone()).flatten()
    }

    pub fn dirty(&self) -> bool {
        self.with_state(|state| state.is_dirty()).unwrap_or(false)
    }

    pub fn dragging(&self) -> bool {
        self.with_state(|state| state.drag.is_some())
            .unwrap_or(false)
    }

    pub fn note(&self) -> String {
        self.with_state(|state| state.note()).unwrap_or_default()
    }

    pub fn cancel_drag(&self) {
        self.with_state(|state| {
            state.drag = None;
        });
        self.end_capture();
        self.repaint();
    }

    fn end_capture(&self) {
        unsafe {
            if GetCapture() == self.hwnd {
                ReleaseCapture();
            }
        }
    }

    fn repaint(&self) {
        unsafe {
            InvalidateRect(self.hwnd, null(), 0);
        }
    }
}

fn coordinates(lparam: LPARAM) -> POINT {
    POINT {
        x: lparam as i16 as i32,
        y: (lparam >> 16) as i16 as i32,
    }
}

fn notify(hwnd: HWND) {
    unsafe {
        InvalidateRect(hwnd, null(), 0);
        PostMessageW(GetAncestor(hwnd, GA_ROOT), MAP_CHANGED, 0, 0);
    }
}

fn transform(hwnd: HWND, tiles: &[DisplayTile]) -> Transform {
    let mut rect = RECT::default();
    unsafe {
        GetClientRect(hwnd, &mut rect);
    }
    let pad = ((unsafe { GetDpiForWindow(hwnd) }.max(96) as i32 * 24 + 48) / 96).max(12);
    Transform::fit(tiles, rect.right, rect.bottom, pad)
}

fn within(rect: RECT, point: POINT) -> bool {
    point.x >= rect.left && point.x < rect.right && point.y >= rect.top && point.y < rect.bottom
}

unsafe extern "system" fn map_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut RefCell<State>;
        if msg == WM_NCDESTROY {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            if !raw.is_null() {
                drop(Box::from_raw(raw));
            }
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        if msg == WM_ERASEBKGND {
            return 1;
        }
        let Some(state) = raw.as_ref() else {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        };
        let Ok(mut state) = state.try_borrow_mut() else {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        };
        match msg {
            WM_PAINT => paint(hwnd, &state),
            WM_GETDLGCODE => return (DLGC_WANTARROWS | DLGC_WANTCHARS) as LRESULT,
            WM_SETFOCUS | WM_KILLFOCUS => {
                InvalidateRect(hwnd, null(), 0);
            }
            WM_SIZE | WM_CAPTURECHANGED | WM_CANCELMODE => {
                if state.drag.take().is_some() {
                    state.note = "Drag cancelled. Existing staged arrangement kept.".into();
                    if GetCapture() == hwnd {
                        ReleaseCapture();
                    }
                    notify(hwnd);
                }
            }
            WM_LBUTTONDOWN => {
                SetFocus(hwnd);
                if !state.enabled || state.draft.len() < 2 {
                    return 0;
                }
                let point = coordinates(lparam);
                let tx = transform(hwnd, &state.draft);
                if let Some(tile) = state
                    .draft
                    .iter()
                    .rev()
                    .find(|t| within(tx.rect(t), point))
                    .cloned()
                {
                    let device = tile.device_name.clone();
                    state.selected = Some(device.clone());
                    state.note.clear();
                    state.drag = Some(Drag {
                        device,
                        original: tile,
                        start: point,
                        transform: tx,
                        candidate: None,
                        ghost: None,
                        moved: false,
                    });
                    SetCapture(hwnd);
                    notify(hwnd);
                }
            }
            WM_MOUSEMOVE => {
                let point = coordinates(lparam);
                if let Some(mut drag) = state.drag.take() {
                    let dx = point.x.saturating_sub(drag.start.x);
                    let dy = point.y.saturating_sub(drag.start.y);
                    if dx.abs().max(dy.abs()) > 3 || drag.moved {
                        drag.moved = true;
                        let x = drag.original.x.saturating_add(drag.transform.delta(dx));
                        let y = drag.original.y.saturating_add(drag.transform.delta(dy));
                        let mut ghost = drag.original.clone();
                        ghost.x = x;
                        ghost.y = y;
                        drag.ghost = Some(ghost);
                        match snap_move(&state.draft, &drag.device, x, y) {
                            Ok(candidate) => {
                                drag.candidate = Some(candidate);
                                state.note = if drag.original.primary {
                                    "Connected. Primary stays the Windows desktop origin.".into()
                                } else {
                                    "Snapped to a connected edge. Release to stage.".into()
                                };
                            }
                            Err(_) => {
                                drag.candidate = None;
                                state.note =
                                    "No valid connected edge here; keep displays touching.".into();
                            }
                        }
                        notify(hwnd);
                    }
                    state.drag = Some(drag);
                }
            }
            WM_LBUTTONUP => {
                if let Some(drag) = state.drag.take() {
                    if drag.moved {
                        if let Some(positions) = drag.candidate {
                            state.stage(&positions);
                        } else {
                            state.note =
                                "No valid placement. Existing staged arrangement kept.".into();
                        }
                    }
                    if GetCapture() == hwnd {
                        ReleaseCapture();
                    }
                    notify(hwnd);
                }
            }
            WM_KEYDOWN | WM_CHAR => {
                if !state.enabled || state.draft.len() < 2 || state.drag.is_some() {
                    return 0;
                }
                if wparam == VK_SPACE as usize && msg == WM_KEYDOWN {
                    let selected = state.selected.as_ref().and_then(|id| {
                        state
                            .draft
                            .iter()
                            .position(|t| t.device_name.eq_ignore_ascii_case(id))
                    });
                    let next = selected.map(|i| (i + 1) % state.draft.len()).unwrap_or(0);
                    state.selected = Some(state.draft[next].device_name.clone());
                    state.note.clear();
                    notify(hwnd);
                    return 0;
                }
                if msg != WM_KEYDOWN {
                    return 0;
                }
                let step = if GetKeyState(VK_SHIFT as i32) < 0 {
                    160
                } else {
                    32
                };
                let (dx, dy) = match wparam as u16 {
                    VK_LEFT => (-step, 0),
                    VK_RIGHT => (step, 0),
                    VK_UP => (0, -step),
                    VK_DOWN => (0, step),
                    _ => return DefWindowProcW(hwnd, msg, wparam, lparam),
                };
                let tile = state
                    .selected
                    .as_ref()
                    .and_then(|id| {
                        state
                            .draft
                            .iter()
                            .find(|t| t.device_name.eq_ignore_ascii_case(id))
                    })
                    .cloned()
                    .or_else(|| state.draft.first().cloned());
                if let Some(tile) = tile {
                    state.selected = Some(tile.device_name.clone());
                    match snap_move(
                        &state.draft,
                        &tile.device_name,
                        tile.x.saturating_add(dx),
                        tile.y.saturating_add(dy),
                    ) {
                        Ok(positions) => state.stage(&positions),
                        Err(error) => state.note = error,
                    }
                    notify(hwnd);
                }
            }
            _ => return DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
    0
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

pub fn fill(dc: HDC, rect: RECT, color: u32) {
    unsafe {
        let brush = CreateSolidBrush(color);
        FillRect(dc, &rect, brush);
        DeleteObject(brush);
    }
}

pub fn rounded(dc: HDC, rect: RECT, radius: i32, color: u32, border: u32, thickness: i32) {
    unsafe {
        if rect.right <= rect.left || rect.bottom <= rect.top {
            return;
        }
        let brush = CreateSolidBrush(color);
        let pen = CreatePen(PS_SOLID, thickness, border);
        let old_brush = SelectObject(dc, brush);
        let old_pen = SelectObject(dc, pen);
        RoundRect(
            dc,
            rect.left,
            rect.top,
            rect.right,
            rect.bottom,
            radius,
            radius,
        );
        SelectObject(dc, old_pen);
        SelectObject(dc, old_brush);
        DeleteObject(pen);
        DeleteObject(brush);
    }
}

pub fn text(dc: HDC, mut rect: RECT, text: &str, color: u32, flags: u32) {
    let chars = wide(text);
    unsafe {
        SetTextColor(dc, color);
        SetBkMode(dc, TRANSPARENT as i32);
        DrawTextW(dc, chars.as_ptr(), -1, &mut rect, flags);
    }
}

fn draw_map(hwnd: HWND, dc: HDC, state: &State, rect: RECT) {
    fill(dc, rect, MAP_BG);
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96) as i32;
    let px = |n: i32| (n * dpi + 48) / 96;
    let step = px(16).max(1);
    // Low contrast dotted guide grid. One pen, no per-dot GDI allocations.
    unsafe {
        for y in (px(8)..rect.bottom).step_by(step as usize) {
            for x in (px(8)..rect.right).step_by(step as usize) {
                SetPixelV(dc, x, y, rgb(36, 54, 73));
            }
        }
        if !state.font.is_null() {
            SelectObject(dc, state.font);
        }
    }
    if state.draft.is_empty() {
        text(
            dc,
            rect,
            "No display map available",
            MUTED,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
        return;
    }
    let tx = state
        .drag
        .as_ref()
        .map(|d| d.transform)
        .unwrap_or_else(|| transform(hwnd, &state.draft));
    let mut tiles = state.draft.clone();
    // Valid snapped position is shown on the same fixed transform until release.
    if let Some(drag) = &state.drag {
        if let Some(positions) = &drag.candidate {
            for tile in &mut tiles {
                if let Some(p) = positions
                    .iter()
                    .find(|p| p.device_name.eq_ignore_ascii_case(&tile.device_name))
                {
                    tile.x = p.x;
                    tile.y = p.y;
                }
            }
            if drag.original.primary {
                if let Some(ghost) = &drag.ghost {
                    // Windows always normalizes the physical primary to (0,0).
                    // While dragging it, draw the whole relative arrangement under
                    // the pointer rather than making the primary appear immovable.
                    for tile in &mut tiles {
                        tile.x = tile.x.saturating_add(ghost.x);
                        tile.y = tile.y.saturating_add(ghost.y);
                    }
                }
            }
        }
    }
    for (index, tile) in tiles.iter().enumerate() {
        let mut r = tx.rect(tile);
        let inset = px(2).min(((r.right - r.left).min(r.bottom - r.top) / 5).max(0));
        r.left += inset;
        r.top += inset;
        r.right -= inset;
        r.bottom -= inset;
        let selected = state
            .selected
            .as_ref()
            .is_some_and(|s| s.eq_ignore_ascii_case(&tile.device_name));
        let border = if selected {
            ACCENT
        } else if tile.primary {
            LIME
        } else {
            BORDER
        };
        let base = if selected {
            rgb(23, 69, 83)
        } else {
            rgb(29, 48, 67)
        };
        rounded(
            dc,
            r,
            px(12),
            base,
            border,
            if selected { px(2).max(1) } else { 1 },
        );
        let w = r.right - r.left;
        let h = r.bottom - r.top;
        if w < px(16) || h < px(16) {
            continue;
        }
        let title = if w >= px(114) {
            state.caption(tile)
        } else {
            format!("{}", index + 1)
        };
        let line = RECT {
            left: r.left + px(5),
            top: r.top + px(3),
            right: r.right - px(5),
            bottom: if h >= px(55) {
                r.top + h / 2
            } else {
                r.bottom - px(3)
            },
        };
        text(
            dc,
            line,
            &title,
            TEXT,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
        if h >= px(55) && w >= px(54) {
            let subtitle = if tile.primary {
                format!("PRIMARY  ·  {} × {}", tile.width, tile.height)
            } else {
                format!("{} × {}", tile.width, tile.height)
            };
            let details = RECT {
                left: r.left + px(4),
                top: r.top + h / 2,
                right: r.right - px(4),
                bottom: r.bottom - px(4),
            };
            text(
                dc,
                details,
                &subtitle,
                if tile.primary { LIME } else { MUTED },
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
            );
        }
    }
    // A distinct rejected-position ghost, never committed on mouse release.
    if let Some(Drag {
        candidate: None,
        ghost: Some(ghost),
        ..
    }) = &state.drag
    {
        let r = tx.rect(ghost);
        rounded(dc, r, px(10), rgb(72, 46, 38), AMBER, px(2).max(1));
        text(
            dc,
            r,
            "Invalid placement",
            AMBER,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
        );
    }
    if unsafe { GetFocus() } == hwnd {
        unsafe {
            let mut outline = rect;
            InflateRect(&mut outline, -2, -2);
            DrawFocusRect(dc, &outline);
        }
    }
}

fn paint(hwnd: HWND, state: &State) {
    unsafe {
        let mut paint = PAINTSTRUCT::default();
        let dc = BeginPaint(hwnd, &mut paint);
        let mut rect = RECT::default();
        GetClientRect(hwnd, &mut rect);
        if rect.right > 0 && rect.bottom > 0 {
            let buffer = CreateCompatibleDC(dc);
            let bitmap = CreateCompatibleBitmap(dc, rect.right, rect.bottom);
            if !buffer.is_null() && !bitmap.is_null() {
                let old = SelectObject(buffer, bitmap);
                draw_map(hwnd, buffer, state, rect);
                BitBlt(dc, 0, 0, rect.right, rect.bottom, buffer, 0, 0, SRCCOPY);
                SelectObject(buffer, old);
            } else {
                draw_map(hwnd, dc, state, rect);
            }
            if !bitmap.is_null() {
                DeleteObject(bitmap);
            }
            if !buffer.is_null() {
                DeleteDC(buffer);
            }
        }
        EndPaint(hwnd, &paint);
    }
}
