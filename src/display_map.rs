// A small, double-buffered native desktop layout canvas. Coordinates in this
// module are presentation only; layout.rs is the source of truth for validation.
use std::cell::RefCell;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, GetFocus, GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_CONTROL, VK_DOWN,
    VK_ESCAPE, VK_LEFT, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_UP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::core::{PCWSTR, w};

use crate::design_tokens as tokens;
use crate::layout::{snap_move, snap_move_to_edge};
use crate::model::{DisplayPosition, DisplayTile};
use crate::theme::{self, Palette};
#[path = "map_detail.rs"]
mod map_detail;
use map_detail::{Detail, Edge, LogicalRect, detail, shared_edge};

#[path = "map_paint_policy.rs"]
mod paint_policy;
#[path = "map_selection.rs"]
mod selection;
use paint_policy::{Extent, PaintAction, PaintPolicy, first_dot};

const CLASS: PCWSTR = w!("KaijusDashboardDisplayMap");
pub const MAP_CHANGED: u32 = WM_APP + 5;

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
    requested: Option<(i32, i32)>,
}

#[derive(Default)]
struct State {
    original: Vec<DisplayTile>,
    draft: Vec<DisplayTile>,
    selected: Option<String>,
    drag: Option<Drag>,
    enabled: bool,
    font: HFONT,
    number_font: HFONT,
    note: String,
    names: Vec<(String, String)>,
    disabled_reason: Option<String>,
    extent: Option<(i32, i32)>,
    paint_cache: PaintCache,
}

impl State {
    fn replace_names(&mut self, names: Vec<(String, String)>) -> bool {
        if self.names == names {
            return false;
        }
        self.names = names;
        self.paint_cache.policy.invalidate();
        true
    }

    /// A scrolled child may receive WM_SIZE without a size change. Preserve
    /// the capture, transform and staged placements in that case.
    fn resized(&mut self, extent: (i32, i32)) -> Option<bool> {
        if self.extent == Some(extent) {
            return None;
        }
        self.extent = Some(extent);
        let cancelled = self.drag.take().is_some();
        if cancelled {
            self.note = "Drag cancelled. Existing staged arrangement kept.".into();
        }
        self.paint_cache.policy.invalidate();
        Some(cancelled)
    }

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

    fn number(&self, tile: &DisplayTile) -> usize {
        self.original
            .iter()
            .position(|x| x.device_name.eq_ignore_ascii_case(&tile.device_name))
            .map_or(0, |index| index + 1)
    }

    fn name<'a>(&'a self, tile: &'a DisplayTile) -> &'a str {
        self.names
            .iter()
            .find(|(id, _)| id.eq_ignore_ascii_case(&tile.device_name))
            .map(|(_, name)| name.as_str())
            .unwrap_or(tile.device_name.as_str())
    }

    fn caption(&self, tile: &DisplayTile) -> String {
        format!("{}  •  {}", self.number(tile), self.name(tile))
    }

    fn selection_caption(&self, tile: &DisplayTile) -> String {
        format!(
            "Selected {} · {} × {}{}",
            self.caption(tile),
            tile.width,
            tile.height,
            if tile.primary { " · Primary" } else { "" }
        )
    }

    fn stage(&mut self, positions: &[DisplayPosition]) {
        self.apply_positions(positions);
        self.note = if self.is_dirty() {
            "Arrangement staged. Preview to apply temporarily.".into()
        } else {
            "Matches the current Windows arrangement.".into()
        };
    }

    /// Update from a concrete pointer sample. The candidate is derived
    /// from the frozen drag transform and staged arrangement, never from
    /// the already-snapped ghost or the most recent WM_MOUSEMOVE alone.
    fn update_drag(&mut self, point: POINT) -> Option<(bool, bool)> {
        let drag = self.drag.as_mut()?;
        let dx = point.x.saturating_sub(drag.start.x);
        let dy = point.y.saturating_sub(drag.start.y);
        if !drag.moved && dx.unsigned_abs().max(dy.unsigned_abs()) <= 3 {
            return None;
        }
        drag.moved = true;
        let x = drag.original.x.saturating_add(drag.transform.delta(dx));
        let y = drag.original.y.saturating_add(drag.transform.delta(dy));
        if drag.requested == Some((x, y)) {
            return None;
        }
        drag.requested = Some((x, y));
        let mut ghost = drag.original.clone();
        ghost.x = x;
        ghost.y = y;
        drag.ghost = Some(ghost);
        let candidate = snap_move(&self.draft, &drag.device, x, y).ok();
        let note = if candidate.is_none() {
            "No valid connected edge here; keep displays touching."
        } else if drag.original.primary {
            "Connected. Primary stays the Windows desktop origin."
        } else {
            "Snapped to a connected edge. Release to stage."
        };
        let redraw = drag.original.primary || candidate.is_none() || drag.candidate != candidate;
        drag.candidate = candidate;
        let note_changed = self.note != note;
        if note_changed {
            self.note = note.into();
        }
        Some((redraw, note_changed))
    }

    fn finish_drag(&mut self, point: POINT) -> bool {
        // Windows can coalesce mouse-move messages. WM_LBUTTONUP has the
        // actual final pointer coordinates, even if no move was delivered
        // at that position. Stage exactly this endpoint or keep the draft.
        self.update_drag(point);
        let Some(drag) = self.drag.take() else {
            return false;
        };
        if drag.moved {
            if let Some(positions) = drag.candidate {
                self.stage(&positions);
            } else {
                self.note = "No valid placement. Existing staged arrangement kept.".into();
            }
        }
        true
    }

    fn note(&self) -> String {
        if let Some(reason) = &self.disabled_reason {
            return reason.clone();
        }
        let selected = self.selected.as_ref().and_then(|id| {
            self.draft
                .iter()
                .find(|d| d.device_name.eq_ignore_ascii_case(id))
        });
        if !self.note.is_empty() {
            return if let Some(tile) = selected {
                format!("{}  |  {}", self.selection_caption(tile), self.note)
            } else {
                self.note.clone()
            };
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
        if let Some(tile) = selected {
            return format!(
                "{}  |  Drag, nudge with arrows, or use Ctrl+arrow to move to another edge.",
                self.selection_caption(tile)
            );
        }
        "Select a display to make it primary, or drag to arrange it. Space selects; Ctrl+arrow moves to another edge.".into()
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
            .with_state(|state| state.replace_names(names))
            .unwrap_or(false)
        {
            self.repaint();
        }
    }

    pub fn set_editable(&self, editable: bool, reason: Option<&str>) {
        let changed = self
            .with_state(|state| {
                let changed = state.enabled != editable;
                if changed {
                    state.drag = None;
                    state.note.clear();
                    state.enabled = editable;
                }
                state.disabled_reason = if editable {
                    None
                } else {
                    reason.map(str::to_owned)
                };
                changed
            })
            .unwrap_or(false);
        if !editable {
            self.end_capture();
        }
        if changed {
            self.repaint();
        }
    }

    /// The dashboard owns both fonts. The map restores the previous DC font
    /// after every draw; it does not keep either selected in a cached surface.
    pub fn set_fonts(&self, body: HFONT, number: HFONT) {
        if self
            .with_state(|state| {
                if state.font == body && state.number_font == number {
                    return false;
                }
                state.font = body;
                state.number_font = number;
                true
            })
            .unwrap_or(false)
        {
            self.repaint();
        }
    }

    pub fn accessibility_description(&self) -> String {
        self.with_state(|state| {
            let selection = state.selected.as_ref().and_then(|id| {
                state.draft.iter().find(|tile| tile.device_name.eq_ignore_ascii_case(id))
            }).map(|tile| format!("{}. Desktop position {}, {}. ", state.selection_caption(tile), tile.x, tile.y)).unwrap_or_default();
            if !state.enabled || state.draft.len() < 2 {
                return format!("Display arrangement map. {selection}Read only. {}", state.note());
            }
            format!("Display arrangement map. {selection}{} Space chooses the next display. Arrow keys nudge; Ctrl+arrow moves to another connected edge. Escape cancels an active drag. Preview layout applies staged changes temporarily.", state.note)
        }).unwrap_or_default()
    }

    pub fn theme_changed(&self) {
        // The palette identity also invalidates the cached backdrop, not just
        // scene pixels. This is a repaint request, not a hardware action.
        self.repaint();
    }

    pub fn reset(&self) {
        let changed = self
            .with_state(|state| {
                let changed = state.drag.is_some() || state.is_dirty();
                state.drag = None;
                state.draft = state.original.clone();
                state.note.clear();
                changed
            })
            .unwrap_or(false);
        self.end_capture();
        if changed {
            self.repaint();
        }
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
        let changed = self
            .with_state(|state| {
                if state.drag.take().is_some() {
                    state.note = "Drag cancelled. Existing staged arrangement kept.".into();
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
        self.end_capture();
        if changed {
            self.repaint();
        }
    }

    fn end_capture(&self) {
        unsafe {
            if GetCapture() == self.hwnd {
                ReleaseCapture();
            }
        }
    }

    fn repaint(&self) {
        self.with_state(|state| repaint_state(self.hwnd, state));
    }
}

fn coordinates(lparam: LPARAM) -> POINT {
    POINT {
        x: lparam as i16 as i32,
        y: (lparam >> 16) as i16 as i32,
    }
}

fn repaint_state(hwnd: HWND, state: &mut State) {
    state.paint_cache.policy.invalidate();
    unsafe {
        InvalidateRect(hwnd, null(), 0);
    }
}

fn notify_parent(hwnd: HWND) {
    unsafe {
        PostMessageW(GetAncestor(hwnd, GA_ROOT), MAP_CHANGED, 0, 0);
    }
}

fn notify(hwnd: HWND, state: &mut State) {
    repaint_state(hwnd, state);
    notify_parent(hwnd);
}

fn transform_for(tiles: &[DisplayTile], rect: RECT, dpi: i32) -> Transform {
    let pad = dip(tokens::SECTION_GAP, dpi).max(tokens::ROW_GAP);
    Transform::fit(tiles, rect.right - rect.left, rect.bottom - rect.top, pad)
}

fn transform(hwnd: HWND, tiles: &[DisplayTile]) -> Transform {
    let mut rect = RECT::default();
    unsafe {
        GetClientRect(hwnd, &mut rect);
    }
    transform_for(tiles, rect, unsafe { GetDpiForWindow(hwnd) }.max(96) as i32)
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
        // SetFocus from a mouse handler can synchronously re-enter WndProc
        // while the state is borrowed. Always invalidate focus exposure; the
        // retained scene compares actual focus when painting.
        if matches!(msg, WM_SETFOCUS | WM_KILLFOCUS) {
            InvalidateRect(hwnd, null(), 0);
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let Some(state) = raw.as_ref() else {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        };
        let Ok(mut state) = state.try_borrow_mut() else {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        };
        match msg {
            WM_PAINT => paint(hwnd, &mut state),
            WM_PRINTCLIENT => {
                // Native PrintWindow/screenshot and print paths use a supplied
                // offscreen DC. Do not call BeginPaint or contaminate live cache.
                let dc = wparam as HDC;
                let mut rect = RECT::default();
                GetClientRect(hwnd, &mut rect);
                if !dc.is_null() && rect.right > rect.left && rect.bottom > rect.top {
                    let dpi = GetDpiForWindow(hwnd).max(96) as i32;
                    let palette = theme::current();
                    draw_background(dc, rect, rect, dpi, palette);
                    draw_scene(dc, &state, rect, dpi, GetFocus() == hwnd, palette);
                }
            }
            WM_GETDLGCODE => {
                let mut flags = DLGC_WANTARROWS | DLGC_WANTCHARS;
                if state.drag.is_some() && wparam == VK_ESCAPE as usize {
                    // The parent dialog must not turn Escape into a close
                    // operation while the map has an active captured drag.
                    flags |= DLGC_WANTMESSAGE;
                }
                return flags as LRESULT;
            }
            WM_SIZE => {
                let mut rect = RECT::default();
                GetClientRect(hwnd, &mut rect);
                if let Some(cancelled) = state.resized((rect.right, rect.bottom)) {
                    if cancelled {
                        if GetCapture() == hwnd {
                            ReleaseCapture();
                        }
                        notify_parent(hwnd);
                    }
                    InvalidateRect(hwnd, null(), 0);
                }
            }
            WM_CAPTURECHANGED | WM_CANCELMODE | WM_DPICHANGED_BEFOREPARENT => {
                if state.drag.take().is_some() {
                    state.note = "Drag cancelled. Existing staged arrangement kept.".into();
                    if GetCapture() == hwnd {
                        ReleaseCapture();
                    }
                    notify(hwnd, &mut state);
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
                        requested: None,
                    });
                    SetCapture(hwnd);
                    if GetCapture() != hwnd {
                        state.drag = None;
                        state.note =
                            "Mouse capture unavailable. Existing staged arrangement kept.".into();
                    }
                    notify(hwnd, &mut state);
                }
            }
            WM_MOUSEMOVE => {
                if let Some((redraw, note_changed)) = state.update_drag(coordinates(lparam)) {
                    if redraw {
                        repaint_state(hwnd, &mut state);
                    }
                    // The parent need only update text/buttons when the note
                    // changes, not once per raw pointer sample.
                    if note_changed {
                        notify_parent(hwnd);
                    }
                }
            }
            WM_LBUTTONUP => {
                if state.drag.is_some() && GetCapture() != hwnd {
                    state.drag = None;
                    state.note = "Drag cancelled. Existing staged arrangement kept.".into();
                    notify(hwnd, &mut state);
                    return 0;
                }
                if state.finish_drag(coordinates(lparam)) {
                    if GetCapture() == hwnd {
                        ReleaseCapture();
                    }
                    notify(hwnd, &mut state);
                }
            }
            WM_KEYDOWN | WM_CHAR => {
                if msg == WM_KEYDOWN && wparam == VK_ESCAPE as usize && state.drag.take().is_some()
                {
                    state.note = "Drag cancelled. Existing staged arrangement kept.".into();
                    if GetCapture() == hwnd {
                        ReleaseCapture();
                    }
                    notify(hwnd, &mut state);
                    return 0;
                }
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
                    notify(hwnd, &mut state);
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
                    let moved = if GetKeyState(VK_CONTROL as i32) < 0 {
                        snap_move_to_edge(&state.draft, &tile.device_name, (dx, dy))
                    } else {
                        snap_move(
                            &state.draft,
                            &tile.device_name,
                            tile.x.saturating_add(dx),
                            tile.y.saturating_add(dy),
                        )
                    };
                    match moved {
                        Ok(positions)
                            if positions
                                .iter()
                                .zip(&state.draft)
                                .all(|(p, t)| (p.x, p.y) == (t.x, t.y)) =>
                        {
                            state.note =
                                "No connected nudge here. Ctrl+arrow can move to another edge."
                                    .into();
                        }
                        Ok(positions) => state.stage(&positions),
                        Err(error) => state.note = error,
                    }
                    notify(hwnd, &mut state);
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
        // DC_BRUSH belongs to GDI, not us. Reuse it for solid fills instead
        // of creating/deleting an HBRUSH for every scrolled child repaint.
        let brush = GetStockObject(DC_BRUSH);
        if valid_gdi(brush) {
            let selected = SelectObject(dc, brush);
            if valid_gdi(selected) {
                let previous = SetDCBrushColor(dc, color);
                FillRect(dc, &rect, brush);
                SetDCBrushColor(dc, previous);
                SelectObject(dc, selected);
            }
        }
    }
}

pub fn rounded(dc: HDC, rect: RECT, radius: i32, color: u32, border: u32, thickness: i32) {
    unsafe {
        if rect.right <= rect.left || rect.bottom <= rect.top {
            return;
        }
        let brush = GetStockObject(DC_BRUSH);
        let owns_pen = thickness > 1;
        let pen = if owns_pen {
            CreatePen(PS_SOLID, thickness, border)
        } else {
            GetStockObject(DC_PEN)
        };
        if !valid_gdi(brush) || !valid_gdi(pen) {
            if owns_pen && valid_gdi(pen) {
                DeleteObject(pen);
            }
            return;
        }
        let old_brush = SelectObject(dc, brush);
        let old_pen = SelectObject(dc, pen);
        if valid_gdi(old_brush) && valid_gdi(old_pen) {
            let previous_brush_color = SetDCBrushColor(dc, color);
            let previous_pen_color = if !owns_pen {
                Some(SetDCPenColor(dc, border))
            } else {
                None
            };
            RoundRect(
                dc,
                rect.left,
                rect.top,
                rect.right,
                rect.bottom,
                radius,
                radius,
            );
            SetDCBrushColor(dc, previous_brush_color);
            if let Some(previous) = previous_pen_color {
                SetDCPenColor(dc, previous);
            }
        }
        if valid_gdi(old_pen) {
            SelectObject(dc, old_pen);
        }
        if valid_gdi(old_brush) {
            SelectObject(dc, old_brush);
        }
        if owns_pen {
            DeleteObject(pen);
        }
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

fn dip(n: i32, dpi: i32) -> i32 {
    (n * dpi + 48) / 96
}

fn draw_background(dc: HDC, rect: RECT, clip: RECT, dpi: i32, palette: Palette) {
    fill(dc, rect, palette.map_bg);
    // The quiet grid makes alignment intuitive without taking attention away
    // from the actual monitor outlines. It is cached by size, DPI and palette.
    let step = dip(tokens::SECTION_GAP, dpi).max(1);
    if palette.map_grid == palette.map_bg {
        return;
    }
    let top = first_dot(dip(tokens::RELATED, dpi), step, clip.top.max(rect.top));
    let left = first_dot(dip(tokens::RELATED, dpi), step, clip.left.max(rect.left));
    unsafe {
        for y in (top..clip.bottom.min(rect.bottom)).step_by(step as usize) {
            for x in (left..clip.right.min(rect.right)).step_by(step as usize) {
                SetPixelV(dc, x, y, palette.map_grid);
            }
        }
    }
}

/// Visual seams only. Preserve the raw proportional rectangle for hit-testing,
/// coordinates and inverse drag transforms. Scale the complete 4-DIP seam
/// once, then split it, so e.g. a 125%-DPI seam is exactly 5 pixels instead of
/// two independently rounded 3-pixel halves. Very small tiles retain room.
fn painted_tile_rect(mut raw: RECT, dpi: i32) -> RECT {
    let seam = dip(tokens::MICRO, dpi).max(0);
    let limit = ((raw.right - raw.left).min(raw.bottom - raw.top) / 5).max(0);
    let lead = (seam / 2).min(limit);
    let trail = (seam - seam / 2).min(limit);
    raw.left += lead;
    raw.top += lead;
    raw.right -= trail;
    raw.bottom -= trail;
    raw
}

fn draw_scene(dc: HDC, state: &State, rect: RECT, dpi: i32, focused: bool, palette: Palette) {
    let previous_font = if !state.font.is_null() {
        unsafe { SelectObject(dc, state.font) }
    } else {
        null_mut()
    };
    draw_contents(dc, state, rect, dpi, focused, palette);
    if valid_gdi(previous_font) {
        unsafe {
            SelectObject(dc, previous_font);
        }
    }
}

fn draw_contents(dc: HDC, state: &State, rect: RECT, dpi: i32, focused: bool, palette: Palette) {
    if state.draft.is_empty() {
        text(
            dc,
            rect,
            "No displays detected",
            palette.secondary,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
        if focused {
            draw_focus(dc, rect, dpi, palette.focus);
        }
        return;
    }
    let tx = state
        .drag
        .as_ref()
        .map(|d| d.transform)
        .unwrap_or_else(|| transform_for(&state.draft, rect, dpi));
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
    for tile in &tiles {
        let r = painted_tile_rect(tx.rect(tile), dpi);
        if r.right <= r.left || r.bottom <= r.top {
            continue;
        }
        let selected = state
            .selected
            .as_ref()
            .is_some_and(|s| s.eq_ignore_ascii_case(&tile.device_name));
        draw_tile(dc, state, tile, r, selected, dpi, palette);
    }
    // A tactile seam only appears on actual positive-length shared edges
    // during a valid drag. It never invents a connection across a gap.
    if let Some(drag) = &state.drag {
        if drag.moved && drag.candidate.is_some() {
            if let Some(tile) = tiles
                .iter()
                .find(|t| t.device_name.eq_ignore_ascii_case(&drag.device))
            {
                for other in tiles
                    .iter()
                    .filter(|t| !t.device_name.eq_ignore_ascii_case(&drag.device))
                {
                    if let Some(edge) = shared_edge(logical_rect(tile), logical_rect(other)) {
                        draw_joint(dc, edge, tx, dpi, palette.map_selected_border);
                    }
                }
            }
        }
        if drag.candidate.is_none() {
            if let Some(ghost) = &drag.ghost {
                draw_invalid(dc, tx.rect(ghost), dpi, palette);
            }
        }
    }
    if focused {
        draw_focus(dc, rect, dpi, palette.focus);
    }
}

fn draw_focus(dc: HDC, mut rect: RECT, dpi: i32, color: u32) {
    // Match the dashboard's semantic 2-DIP focus outline, rather than
    // XOR-drawing a theme-dependent one-pixel dotted rectangle.
    let thickness = dip(tokens::FOCUS_BORDER, dpi).max(1);
    let inset = dip(tokens::MICRO, dpi).max(thickness + 1);
    unsafe {
        InflateRect(&mut rect, -inset, -inset);
        if rect.right <= rect.left || rect.bottom <= rect.top {
            return;
        }
        let pen = CreatePen(PS_SOLID, thickness, color);
        let brush = GetStockObject(NULL_BRUSH);
        if valid_gdi(pen) && valid_gdi(brush) {
            let old_pen = SelectObject(dc, pen);
            let old_brush = SelectObject(dc, brush);
            if valid_gdi(old_pen) && valid_gdi(old_brush) {
                let radius = dip(tokens::CONTROL_RADIUS, dpi).max(1);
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
            if valid_gdi(old_brush) {
                SelectObject(dc, old_brush);
            }
            if valid_gdi(old_pen) {
                SelectObject(dc, old_pen);
            }
        }
        if valid_gdi(pen) {
            DeleteObject(pen);
        }
    }
}

fn line_height(dc: HDC, dpi: i32) -> i32 {
    let mut metrics = TEXTMETRICW::default();
    unsafe {
        if GetTextMetricsW(dc, &mut metrics) != 0 {
            return metrics.tmHeight.max(dip(tokens::BODY.size, dpi));
        }
    }
    dip(tokens::BODY.line, dpi).max(1)
}

fn text_width(dc: HDC, value: &str) -> i32 {
    let chars: Vec<u16> = value.encode_utf16().collect();
    let mut size = windows_sys::Win32::Foundation::SIZE::default();
    if chars.is_empty() {
        return 0;
    }
    if unsafe { GetTextExtentPoint32W(dc, chars.as_ptr(), chars.len() as i32, &mut size) } == 0 {
        i32::MAX
    } else {
        size.cx
    }
}

fn use_font<T>(dc: HDC, font: HFONT, action: impl FnOnce() -> T) -> T {
    let previous = if font.is_null() {
        null_mut()
    } else {
        unsafe { SelectObject(dc, font) }
    };
    let output = action();
    if valid_gdi(previous) {
        unsafe {
            SelectObject(dc, previous);
        }
    }
    output
}

const CENTER_LINE: u32 = DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX;
const LEFT_LINE: u32 = DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX;

/// Draw a monitor-shaped tile without changing its proportions or shrinking
/// the system font. Compact portraits retain a legible number and explicit
/// selection/primary cues; their full details live in the selected-map note.
fn draw_tile(
    dc: HDC,
    state: &State,
    tile: &DisplayTile,
    r: RECT,
    selected: bool,
    dpi: i32,
    p: Palette,
) {
    let px = |n| dip(n, dpi);
    let w = r.right - r.left;
    let h = r.bottom - r.top;
    let base = if selected {
        p.map_tile_selected
    } else {
        p.map_tile
    };
    let border = if selected {
        p.map_selected_border
    } else {
        p.map_border
    };
    let detail_text = if selected { p.text } else { p.secondary };
    rounded(
        dc,
        r,
        px(tokens::CONTROL_RADIUS).min(w.min(h) / 2).max(1),
        base,
        border,
        if selected {
            px(tokens::FOCUS_BORDER).max(2)
        } else {
            px(tokens::BORDER).max(1)
        },
    );

    // A small top rail distinguishes the primary monitor by shape, even when
    // the tile is too tiny for the full word. Larger tiles name it explicitly.
    if tile.primary && w >= px(tokens::ROW_GAP) && h >= px(tokens::RELATED) {
        let rail = px(tokens::SECTION_GAP).min(w - px(tokens::RELATED)).max(1);
        let x = r.left + (w - rail) / 2;
        fill(
            dc,
            RECT {
                left: x,
                top: r.top + px(tokens::MICRO),
                right: x + rail,
                bottom: r.top + px(tokens::MICRO) + px(tokens::FOCUS_BORDER).max(1),
            },
            p.map_primary,
        );
    }

    // A map tile is proportional to desktop geometry, not an ordinary
    // UI card. Switch to MICRO padding on small tiles before reducing the
    // amount of annotation; never shrink text or snap real display edges.
    let roomy = w.min(h) >= px(tokens::LARGE * 2);
    let pad = px(if roomy {
        tokens::RELATED
    } else {
        tokens::MICRO
    });
    let horizontal_pad = pad.min(w / 5);
    let top_pad = if tile.primary {
        px(if roomy {
            tokens::ROW_GAP
        } else {
            tokens::RELATED
        })
    } else {
        pad
    }
    .min(h / 4);
    let bottom_pad = pad.min(h / 4);
    let content = RECT {
        left: r.left + horizontal_pad,
        top: r.top + top_pad,
        right: r.right - horizontal_pad,
        bottom: r.bottom - bottom_pad,
    };
    let available_w = content.right - content.left;
    let available_h = content.bottom - content.top;
    if available_w <= 0 || available_h <= 0 {
        return;
    }
    let number = state.number(tile).to_string();
    let body_h = line_height(dc, dpi);
    let gap = px(tokens::MICRO).max(1);
    let number_h = use_font(dc, state.number_font, || line_height(dc, dpi)).max(body_h);
    let number_w = text_width(dc, &number);
    let heading_w = use_font(dc, state.number_font, || text_width(dc, &number));
    let resolution = format!("{} × {}", tile.width, tile.height);
    let primary_w = if tile.primary {
        text_width(dc, "Primary").saturating_add(px(tokens::RELATED))
    } else {
        0
    };
    let check_w = if selected { px(tokens::PANEL_INSET) } else { 0 };
    let compact_w = text_width(dc, "00 · AAA")
        .max(number_w.saturating_add(px(tokens::PANEL_INSET)))
        .saturating_add(check_w);
    let full_w = text_width(dc, "Display 00")
        .max(text_width(dc, &resolution))
        .max(
            heading_w
                .saturating_add(primary_w)
                .saturating_add(check_w)
                .saturating_add(px(tokens::RELATED)),
        );
    let style = detail(
        available_w,
        available_h,
        body_h,
        number_h,
        gap,
        number_w,
        compact_w,
        full_w,
    );

    match style {
        Detail::Full => {
            let header = RECT {
                bottom: content.top + number_h,
                ..content
            };
            let reserved = check_w + primary_w;
            use_font(dc, state.number_font, || {
                text(
                    dc,
                    RECT {
                        right: header.right - reserved,
                        ..header
                    },
                    &number,
                    p.text,
                    LEFT_LINE,
                );
            });
            if tile.primary {
                text(
                    dc,
                    RECT {
                        left: header.right - reserved,
                        right: header.right - check_w,
                        ..header
                    },
                    "Primary",
                    p.map_primary,
                    DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }
            if selected {
                draw_check(
                    dc,
                    header.right - px(tokens::ROW_GAP),
                    header.top + (number_h - px(tokens::ROW_GAP)) / 2,
                    dpi,
                    border,
                );
            }
            let name_row = RECT {
                top: header.bottom + gap,
                bottom: header.bottom + gap + body_h,
                ..content
            };
            text(
                dc,
                name_row,
                state.name(tile),
                p.text,
                LEFT_LINE | DT_END_ELLIPSIS,
            );
            let detail_row = RECT {
                top: name_row.bottom + gap,
                bottom: name_row.bottom + gap + body_h,
                ..content
            };
            text(
                dc,
                detail_row,
                &resolution,
                detail_text,
                LEFT_LINE | DT_END_ELLIPSIS,
            );
        }
        Detail::Compact => {
            let top = content.top + (available_h - 2 * body_h - gap) / 2;
            let title = format!("{} · {}", number, state.name(tile));
            let row = RECT {
                top,
                bottom: top + body_h,
                right: content.right - check_w,
                ..content
            };
            text(dc, row, &title, p.text, LEFT_LINE | DT_END_ELLIPSIS);
            if selected {
                draw_check(
                    dc,
                    content.right - px(tokens::ROW_GAP),
                    top + (body_h - px(tokens::ROW_GAP)) / 2,
                    dpi,
                    border,
                );
            }
            let primary_detail = format!("Primary · {resolution}");
            let (detail, color) = if tile.primary && text_width(dc, &primary_detail) <= available_w
            {
                (primary_detail.as_str(), p.map_primary)
            } else if tile.primary {
                ("Primary", p.map_primary)
            } else if text_width(dc, &resolution) <= available_w {
                (resolution.as_str(), detail_text)
            } else {
                ("", detail_text)
            };
            text(
                dc,
                RECT {
                    top: row.bottom + gap,
                    bottom: row.bottom + gap + body_h,
                    ..content
                },
                detail,
                color,
                LEFT_LINE,
            );
        }
        Detail::Number => {
            // Preserve one clear identifier at the supported system type size.
            // A selected tile has a thicker outline and check when there is
            // enough space; the full label remains outside the diagram.
            let primary_text = tile.primary
                && text_width(dc, "Primary") <= available_w
                && available_h >= 2 * body_h + gap;
            let selected_icon = selected
                && available_w >= px(tokens::PANEL_INSET)
                && !primary_text
                && available_h >= body_h + px(tokens::PANEL_INSET);
            let extra_h = if primary_text {
                body_h + gap
            } else if selected_icon {
                px(tokens::PANEL_INSET)
            } else {
                0
            };
            let top = content.top + (available_h - body_h - extra_h) / 2;
            let row = RECT {
                top,
                bottom: top + body_h,
                ..content
            };
            text(dc, row, &number, p.text, CENTER_LINE);
            if primary_text {
                text(
                    dc,
                    RECT {
                        top: row.bottom + gap,
                        bottom: row.bottom + gap + body_h,
                        ..content
                    },
                    "Primary",
                    p.map_primary,
                    CENTER_LINE,
                );
            } else if selected_icon {
                draw_check(
                    dc,
                    content.left + (available_w - px(tokens::ROW_GAP)) / 2,
                    row.bottom + px(tokens::MICRO),
                    dpi,
                    border,
                );
            }
        }
        Detail::None => {}
    }
}

fn polyline(dc: HDC, points: &[POINT], color: u32, width: i32) {
    unsafe {
        let pen = CreatePen(PS_SOLID, width.max(1), color);
        if !valid_gdi(pen) {
            return;
        }
        let previous = SelectObject(dc, pen);
        if valid_gdi(previous) {
            Polyline(dc, points.as_ptr(), points.len() as i32);
            SelectObject(dc, previous);
        }
        DeleteObject(pen);
    }
}

fn draw_check(dc: HDC, x: i32, y: i32, dpi: i32, color: u32) {
    let px = |n| dip(n, dpi);
    polyline(
        dc,
        &[
            POINT {
                x: x + px(1),
                y: y + px(5),
            },
            POINT {
                x: x + px(4),
                y: y + px(8),
            },
            POINT {
                x: x + px(11),
                y: y + px(1),
            },
        ],
        color,
        px(tokens::FOCUS_BORDER),
    );
}

fn logical_rect(tile: &DisplayTile) -> LogicalRect {
    let left = i64::from(tile.x);
    let top = i64::from(tile.y);
    LogicalRect {
        left,
        top,
        right: left + i64::from(tile.width),
        bottom: top + i64::from(tile.height),
    }
}

fn draw_joint(dc: HDC, edge: Edge, tx: Transform, dpi: i32, color: u32) {
    let x = |v: i64| (v as f64 * tx.scale + tx.left).round() as i32;
    let y = |v: i64| (v as f64 * tx.scale + tx.top).round() as i32;
    let across = dip(tokens::MICRO, dpi).max(1);
    let half = dip(tokens::FOCUS_BORDER, dpi).max(1);
    match edge {
        Edge::Vertical {
            x: logical,
            from,
            to,
        } if y(to).saturating_sub(y(from)) >= 2 * half => {
            let center = y(from + (to - from) / 2);
            let coordinate = x(logical);
            fill(
                dc,
                RECT {
                    left: coordinate.saturating_sub(across),
                    top: center.saturating_sub(half),
                    right: coordinate.saturating_add(across),
                    bottom: center.saturating_add(half),
                },
                color,
            );
        }
        Edge::Horizontal {
            y: logical,
            from,
            to,
        } if x(to).saturating_sub(x(from)) >= 2 * half => {
            let center = x(from + (to - from) / 2);
            let coordinate = y(logical);
            fill(
                dc,
                RECT {
                    left: center.saturating_sub(half),
                    top: coordinate.saturating_sub(across),
                    right: center.saturating_add(half),
                    bottom: coordinate.saturating_add(across),
                },
                color,
            );
        }
        _ => {}
    }
}

fn draw_invalid(dc: HDC, r: RECT, dpi: i32, p: Palette) {
    if r.right <= r.left || r.bottom <= r.top {
        return;
    }
    // A dashed, transparent invalid outline retains context behind the ghost.
    unsafe {
        // PS_DASH is a cosmetic pen; preserve its one-pixel dash pattern.
        let pen = CreatePen(PS_DASH, tokens::BORDER, p.map_invalid_border);
        let brush = GetStockObject(NULL_BRUSH);
        if valid_gdi(pen) && valid_gdi(brush) {
            let old_pen = SelectObject(dc, pen);
            let old_brush = SelectObject(dc, brush);
            if valid_gdi(old_pen) && valid_gdi(old_brush) {
                let radius = dip(tokens::CONTROL_RADIUS, dpi);
                let old_mode = SetBkMode(dc, TRANSPARENT as i32);
                RoundRect(dc, r.left, r.top, r.right, r.bottom, radius, radius);
                if old_mode != 0 {
                    SetBkMode(dc, old_mode);
                }
            }
            if valid_gdi(old_brush) {
                SelectObject(dc, old_brush);
            }
            if valid_gdi(old_pen) {
                SelectObject(dc, old_pen);
            }
        }
        if valid_gdi(pen) {
            DeleteObject(pen);
        }
    }
    let px = |n| dip(n, dpi);
    let line = line_height(dc, dpi);
    let width = text_width(dc, "No connection").saturating_add(px(tokens::ROW_GAP));
    let badge_w = width.min((r.right - r.left).saturating_sub(px(tokens::RELATED)));
    if badge_w >= px(tokens::SECTION_GAP) && r.bottom - r.top >= line + px(tokens::ROW_GAP) {
        let left = r.left + (r.right - r.left - badge_w) / 2;
        let badge = RECT {
            left,
            top: r.top + px(tokens::MICRO),
            right: left + badge_w,
            bottom: r.top + px(tokens::MICRO) + line + px(tokens::MICRO),
        };
        rounded(
            dc,
            badge,
            px(tokens::CONTROL_RADIUS),
            p.map_invalid,
            p.map_invalid_border,
            px(tokens::BORDER).max(1),
        );
        if badge_w >= width {
            text(dc, badge, "No connection", p.map_invalid_text, CENTER_LINE);
        } else {
            let x = left + (badge_w - px(10)) / 2;
            let y = badge.top + (badge.bottom - badge.top - px(10)) / 2;
            polyline(
                dc,
                &[
                    POINT { x, y },
                    POINT {
                        x: x + px(10),
                        y: y + px(10),
                    },
                ],
                p.map_invalid_text,
                px(tokens::FOCUS_BORDER),
            );
            polyline(
                dc,
                &[POINT { x: x + px(10), y }, POINT { x, y: y + px(10) }],
                p.map_invalid_text,
                px(tokens::FOCUS_BORDER),
            );
        }
    }
}

fn valid_gdi(handle: HGDIOBJ) -> bool {
    !handle.is_null() && handle as isize != -1
}

/// GDI memory DC with exactly one selected owned bitmap. Never hold an app
/// font selected between paints. Restore the stock bitmap before destruction.
struct Surface {
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
}

impl Surface {
    fn new(dc: HDC, extent: Extent) -> Option<Self> {
        unsafe {
            let buffer = CreateCompatibleDC(dc);
            if buffer.is_null() {
                return None;
            }
            let bitmap = CreateCompatibleBitmap(dc, extent.width, extent.height);
            if bitmap.is_null() {
                DeleteDC(buffer);
                return None;
            }
            let previous = SelectObject(buffer, bitmap);
            if !valid_gdi(previous) {
                DeleteObject(bitmap);
                DeleteDC(buffer);
                return None;
            }
            Some(Self {
                dc: buffer,
                bitmap,
                previous,
            })
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.previous);
            // Delete the DC first so the bitmap cannot remain selected even
            // if restoring the prior stock object failed.
            DeleteDC(self.dc);
            DeleteObject(self.bitmap);
        }
    }
}

struct Surfaces {
    background: Surface,
    scene: Surface,
}

#[derive(Default)]
struct PaintCache {
    policy: PaintPolicy,
    surfaces: Option<Surfaces>,
    palette: Option<Palette>,
}

impl PaintCache {
    fn paint(
        &mut self,
        dc: HDC,
        state: &State,
        rect: RECT,
        clip: RECT,
        extent: Extent,
        focused: bool,
        palette: Palette,
    ) -> bool {
        if self.palette != Some(palette) {
            self.surfaces = None;
            self.policy.discard();
            self.palette = Some(palette);
        }
        // Avoid giant allocations if an unusual RDP/driver reports an enormous
        // HWND. Normal desktop map dimensions are far below this generous cap.
        if i64::from(extent.width) * i64::from(extent.height) > 16_000_000 {
            self.surfaces = None;
            self.policy.discard();
            return false;
        }
        let action = self.policy.action(extent, focused);
        if action == PaintAction::Rebuild || self.surfaces.is_none() {
            self.surfaces = None;
            self.policy.discard();
            let Some(background) = Surface::new(dc, extent) else {
                return false;
            };
            let Some(scene) = Surface::new(dc, extent) else {
                return false;
            };
            draw_background(background.dc, rect, rect, extent.dpi, palette);
            self.surfaces = Some(Surfaces { background, scene });
        }
        let Some(surfaces) = self.surfaces.as_ref() else {
            return false;
        };
        if self.policy.action(extent, focused) != PaintAction::CopyDamage {
            if unsafe {
                BitBlt(
                    surfaces.scene.dc,
                    0,
                    0,
                    extent.width,
                    extent.height,
                    surfaces.background.dc,
                    0,
                    0,
                    SRCCOPY,
                )
            } == 0
            {
                self.surfaces = None;
                self.policy.discard();
                return false;
            }
            draw_scene(surfaces.scene.dc, state, rect, extent.dpi, focused, palette);
            self.policy.composed(extent, focused);
        }
        // Copy only the damaged rectangular bounding box; BeginPaint further
        // clips to exactly the invalidated pixels.
        let copied = unsafe {
            BitBlt(
                dc,
                clip.left,
                clip.top,
                clip.right - clip.left,
                clip.bottom - clip.top,
                surfaces.scene.dc,
                clip.left,
                clip.top,
                SRCCOPY,
            )
        } != 0;
        if !copied {
            self.surfaces = None;
            self.policy.discard();
        }
        copied
    }
}

fn paint(hwnd: HWND, state: &mut State) {
    unsafe {
        let mut paint = PAINTSTRUCT::default();
        let dc = BeginPaint(hwnd, &mut paint);
        let mut rect = RECT::default();
        GetClientRect(hwnd, &mut rect);
        let clip = RECT {
            left: paint.rcPaint.left.max(rect.left),
            top: paint.rcPaint.top.max(rect.top),
            right: paint.rcPaint.right.min(rect.right),
            bottom: paint.rcPaint.bottom.min(rect.bottom),
        };
        if !dc.is_null() && clip.right > clip.left && clip.bottom > clip.top {
            let extent = Extent {
                width: rect.right,
                height: rect.bottom,
                dpi: GetDpiForWindow(hwnd).max(96) as i32,
            };
            let focused = GetFocus() == hwnd;
            let palette = theme::current();
            let mut cache = std::mem::take(&mut state.paint_cache);
            if !cache.paint(dc, state, rect, clip, extent, focused, palette) {
                draw_background(dc, rect, clip, extent.dpi, palette);
                draw_scene(dc, state, rect, extent.dpi, focused, palette);
            }
            state.paint_cache = cache;
        }
        EndPaint(hwnd, &paint);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tile() -> DisplayTile {
        DisplayTile {
            device_name: "DISPLAY1".into(),
            route_key: "example route".into(),
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            primary: true,
        }
    }

    #[test]
    fn stock_brush_and_pen_paint_correct_pixels_and_restore_dc_state() {
        // Offscreen 32-bit DIB only: no desktop/window or physical monitor
        // changes. This also exercises the stock brush used by UI buttons.
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            assert!(!dc.is_null());
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: 64,
                    biHeight: -64,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            assert!(!bitmap.is_null() && !bits.is_null());
            let previous = SelectObject(dc, bitmap);
            assert!(valid_gdi(previous));
            let _surface = Surface {
                dc,
                bitmap,
                previous,
            };
            let prior_brush = GetCurrentObject(dc, OBJ_BRUSH as u32);
            let prior_pen = GetCurrentObject(dc, OBJ_PEN as u32);
            let full = RECT {
                left: 0,
                top: 0,
                right: 64,
                bottom: 64,
            };
            let palette = Palette::dark();
            draw_background(dc, full, full, 96, palette);
            assert_eq!(GetPixel(dc, 0, 0), palette.map_bg);
            assert_eq!(GetPixel(dc, 8, 8), palette.map_grid);
            assert_eq!(GetPixel(dc, 9, 8), palette.map_bg);
            let box_rect = RECT {
                left: 12,
                top: 12,
                right: 52,
                bottom: 52,
            };
            for thickness in [1, 2] {
                rounded(
                    dc,
                    box_rect,
                    8,
                    palette.map_tile,
                    palette.map_selected_border,
                    thickness,
                );
                assert_eq!(GetPixel(dc, 32, 32), palette.map_tile);
                assert_eq!(GetPixel(dc, 32, 12), palette.map_selected_border);
                assert_eq!(GetPixel(dc, 0, 0), palette.map_bg);
                assert_eq!(GetCurrentObject(dc, OBJ_BRUSH as u32), prior_brush);
                assert_eq!(GetCurrentObject(dc, OBJ_PEN as u32), prior_pen);
            }

            // The themed map focus ring must be a meaningful contrast role,
            // and drawing it must restore the caller's pen and brush.
            for p in [
                Palette::light(),
                Palette::dark(),
                Palette::contrast_from_colors(0, 0x00FFFFFF, 0x0000FFFF, 0),
            ] {
                fill(dc, full, p.map_bg);
                draw_focus(dc, full, 96, p.focus);
                assert_eq!(GetPixel(dc, 32, tokens::MICRO), p.focus);
                assert_eq!(GetPixel(dc, 32, 32), p.map_bg);
                assert_eq!(GetCurrentObject(dc, OBJ_BRUSH as u32), prior_brush);
                assert_eq!(GetCurrentObject(dc, OBJ_PEN as u32), prior_pen);
            }

            // Verify actual cached BitBlt damage boundaries on GDI itself.
            // Empty state lets this stay independent of a real HWND.
            let mut cache = PaintCache::default();
            let state = State::default();
            let extent = Extent {
                width: 64,
                height: 64,
                dpi: 96,
            };
            let first = RECT {
                left: 0,
                top: 0,
                right: 16,
                bottom: 16,
            };
            let second = RECT {
                left: 48,
                top: 48,
                right: 64,
                bottom: 64,
            };
            fill(dc, full, palette.warning);
            assert!(cache.paint(dc, &state, full, first, extent, false, palette));
            assert_eq!(GetPixel(dc, 8, 8), palette.map_grid);
            assert_eq!(GetPixel(dc, 24, 24), palette.warning);
            let (back, scene) = {
                let surfaces = cache.surfaces.as_ref().unwrap();
                (surfaces.background.bitmap, surfaces.scene.bitmap)
            };
            assert!(cache.paint(dc, &state, full, second, extent, false, palette));
            assert_eq!(GetPixel(dc, 56, 56), palette.map_grid);
            assert_eq!(GetPixel(dc, 24, 24), palette.warning);
            let surfaces = cache.surfaces.as_ref().unwrap();
            assert_eq!(
                (surfaces.background.bitmap, surfaces.scene.bitmap),
                (back, scene)
            );

            // Appearance change is part of cache identity even at the same
            // extent and focus; no old dark grid can survive in light mode.
            let light = Palette::light();
            assert!(cache.paint(dc, &state, full, first, extent, false, light));
            assert_eq!(GetPixel(dc, 8, 8), light.map_grid);
            assert_eq!(GetPixel(dc, 9, 8), light.map_bg);
            assert_eq!(GetPixel(dc, 24, 24), palette.warning);
            let high =
                Palette::contrast_from_colors(0x00000000, 0x00FFFFFF, 0x0000FFFF, 0x00000000);
            assert!(cache.paint(dc, &state, full, first, extent, false, high));
            assert_eq!(
                GetPixel(dc, 8, 8),
                high.map_bg,
                "no decorative grid in contrast theme"
            );
            assert_eq!(GetPixel(dc, 9, 8), high.map_bg);
        }
    }

    #[test]
    fn map_seam_scales_once_without_changing_proportional_hit_geometry() {
        let main = tile();
        let portrait = DisplayTile {
            device_name: "DISPLAY2".into(),
            route_key: "example portrait".into(),
            x: -1080,
            y: 0,
            width: 1080,
            height: 1920,
            primary: false,
        };
        let full = RECT {
            left: 0,
            top: 0,
            right: 640,
            bottom: 340,
        };
        for dpi in [96, 120, 144, 192] {
            let tx = transform_for(&[main.clone(), portrait.clone()], full, dpi);
            let raw_main = tx.rect(&main);
            let raw_portrait = tx.rect(&portrait);
            assert_eq!(raw_portrait.right, raw_main.left);
            let visible_main = painted_tile_rect(raw_main, dpi);
            let visible_portrait = painted_tile_rect(raw_portrait, dpi);
            assert_eq!(
                visible_main.left - visible_portrait.right,
                dip(tokens::MICRO, dpi),
                "one seam, not two rounded halves"
            );
            let edge = POINT {
                x: raw_main.left,
                y: (raw_main.top + raw_main.bottom) / 2,
            };
            assert!(within(raw_main, edge));
            assert!(!within(raw_portrait, edge));
            assert!(!within(visible_main, edge));
            assert_eq!(tx.rect(&main).left, raw_main.left);
        }
        // A tiny high-DPI display rectangle must not disappear due to padding.
        let tiny = RECT {
            left: 10,
            top: 20,
            right: 13,
            bottom: 22,
        };
        let visible = painted_tile_rect(tiny, 192);
        assert!(visible.right > visible.left && visible.bottom > visible.top);
    }

    #[test]
    fn relabeling_recomposes_cached_scene_but_unchanged_names_do_not() {
        let t = tile();
        let mut state = State {
            original: vec![t.clone()],
            draft: vec![t.clone()],
            ..Default::default()
        };
        let extent = Extent {
            width: 600,
            height: 200,
            dpi: 96,
        };
        state.paint_cache.policy.composed(extent, false);
        assert_eq!(
            state.paint_cache.policy.action(extent, false),
            PaintAction::CopyDamage
        );
        let names = vec![(t.device_name.clone(), "Main monitor".into())];
        assert!(state.replace_names(names.clone()));
        assert_eq!(state.caption(&t), "1  •  Main monitor");
        assert_eq!(
            state.paint_cache.policy.action(extent, false),
            PaintAction::Compose
        );
        state.paint_cache.policy.composed(extent, false);
        assert!(!state.replace_names(names));
        assert_eq!(
            state.paint_cache.policy.action(extent, false),
            PaintAction::CopyDamage
        );
        assert!(state.replace_names(vec![(t.device_name.clone(), "Portrait".into())]));
        assert_eq!(state.caption(&t), "1  •  Portrait");
        assert_eq!(
            state.paint_cache.policy.action(extent, false),
            PaintAction::Compose
        );
    }

    #[test]
    fn mixed_layout_draws_distinct_primary_and_selected_tiles_in_both_appearances() {
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            assert!(!dc.is_null());
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: 440,
                    biHeight: -260,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            assert!(!bitmap.is_null() && !bits.is_null());
            let previous = SelectObject(dc, bitmap);
            assert!(valid_gdi(previous));
            let _surface = Surface {
                dc,
                bitmap,
                previous,
            };
            let a = tile();
            let b = DisplayTile {
                device_name: "DISPLAY2".into(),
                route_key: "portrait route".into(),
                x: -1080,
                y: 0,
                width: 1080,
                height: 1920,
                primary: false,
            };
            let c = DisplayTile {
                device_name: "DISPLAY3".into(),
                route_key: "right route".into(),
                x: 1920,
                y: 0,
                width: 1280,
                height: 720,
                primary: false,
            };
            let state = State {
                original: vec![a.clone(), b.clone(), c.clone()],
                draft: vec![a.clone(), b.clone(), c.clone()],
                selected: Some(b.device_name.clone()),
                names: vec![
                    (a.device_name.clone(), "Main".into()),
                    (b.device_name.clone(), "Portrait".into()),
                ],
                enabled: true,
                ..Default::default()
            };
            let full = RECT {
                left: 0,
                top: 0,
                right: 440,
                bottom: 260,
            };
            let tx = transform_for(&state.draft, full, 96);
            for p in [
                Palette::light(),
                Palette::dark(),
                Palette::contrast_from_colors(0x00000000, 0x00FFFFFF, 0x0000FFFF, 0x00000000),
            ] {
                draw_background(dc, full, full, 96, p);
                draw_scene(dc, &state, full, 96, false, p);
                let primary = tx.rect(&a);
                let portrait = tx.rect(&b);
                let normal = tx.rect(&c);
                assert_eq!(
                    GetPixel(
                        dc,
                        (primary.left + primary.right) / 2,
                        primary.top + tokens::MICRO / 2 + tokens::MICRO
                    ),
                    p.map_primary
                );
                assert_eq!(
                    GetPixel(dc, portrait.left + 6, portrait.bottom - 8),
                    p.map_tile_selected
                );
                assert_eq!(GetPixel(dc, normal.left + 7, normal.bottom - 8), p.map_tile);
                assert_eq!(GetPixel(dc, 0, 0), p.map_bg);
                assert!(state.note().contains("Portrait"));
                assert!(state.note().contains("1080 × 1920"));
            }
        }
    }

    #[test]
    fn mouse_up_stages_the_actual_end_point_even_with_coalesced_moves() {
        let a = tile();
        let b = DisplayTile {
            device_name: "DISPLAY2".into(),
            route_key: "second".into(),
            x: a.width as i32,
            y: 0,
            primary: false,
            ..a.clone()
        };
        let mut state = State {
            original: vec![a.clone(), b.clone()],
            draft: vec![a.clone(), b.clone()],
            enabled: true,
            drag: Some(Drag {
                device: b.device_name.clone(),
                original: b.clone(),
                start: POINT::default(),
                transform: Transform {
                    scale: 1.0,
                    left: 0.0,
                    top: 0.0,
                },
                candidate: None,
                ghost: None,
                moved: false,
                requested: None,
            }),
            ..Default::default()
        };
        // A delivered move toward the left stages a possible swap; the
        // final release is above the main display, with no move in between.
        state.update_drag(POINT {
            x: -(b.x + b.width as i32),
            y: 0,
        });
        assert_ne!(
            state.drag.as_ref().unwrap().candidate.as_ref().unwrap()[1].x,
            b.x
        );
        assert!(state.finish_drag(POINT {
            x: -b.x,
            y: -(b.height as i32)
        }));
        assert_eq!(
            (state.draft[1].x, state.draft[1].y),
            (0, -(b.height as i32))
        );
        assert!(state.drag.is_none());
        assert!(state.is_dirty());
    }

    #[test]
    fn mouse_up_can_stage_without_a_move_and_a_click_is_not_a_drag() {
        let a = tile();
        let b = DisplayTile {
            device_name: "DISPLAY2".into(),
            route_key: "second".into(),
            x: a.width as i32,
            y: 0,
            primary: false,
            ..a.clone()
        };
        let make_drag = || Drag {
            device: b.device_name.clone(),
            original: b.clone(),
            start: POINT::default(),
            transform: Transform {
                scale: 1.0,
                left: 0.0,
                top: 0.0,
            },
            candidate: None,
            ghost: None,
            moved: false,
            requested: None,
        };
        let mut state = State {
            original: vec![a.clone(), b.clone()],
            draft: vec![a, b.clone()],
            drag: Some(make_drag()),
            ..Default::default()
        };
        assert!(state.finish_drag(POINT { x: 2, y: 2 }));
        assert!(!state.is_dirty(), "click must not stage a change");
        state.drag = Some(make_drag());
        assert!(state.finish_drag(POINT {
            x: -b.x,
            y: -(b.height as i32)
        }));
        assert!(state.is_dirty(), "release can be first movement sample");
        assert_eq!(
            (state.draft[1].x, state.draft[1].y),
            (0, -(b.height as i32))
        );
    }

    #[test]
    fn repeated_size_notifications_do_not_cancel_drag_or_change_stage() {
        let t = tile();
        let mut state = State {
            original: vec![t.clone()],
            draft: vec![t.clone()],
            extent: Some((600, 200)),
            drag: Some(Drag {
                device: t.device_name.clone(),
                original: t.clone(),
                start: POINT::default(),
                transform: Transform::fit(&[t.clone()], 600, 200, 24),
                candidate: None,
                ghost: None,
                moved: false,
                requested: None,
            }),
            ..Default::default()
        };
        let extent = Extent {
            width: 600,
            height: 200,
            dpi: 96,
        };
        state.paint_cache.policy.composed(extent, false);
        assert_eq!(state.resized((600, 200)), None);
        assert!(state.drag.is_some());
        assert_eq!(
            state.paint_cache.policy.action(extent, false),
            PaintAction::CopyDamage
        );
        assert_eq!(state.resized((620, 200)), Some(true));
        assert!(state.drag.is_none());
        assert_eq!(state.draft, vec![t]);
        assert_eq!(
            state.paint_cache.policy.action(extent, false),
            PaintAction::Compose
        );
    }
}
