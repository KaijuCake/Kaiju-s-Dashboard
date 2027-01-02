//! Native Windows-only regression smoke through the real Dashboard window
//! procedure and the real common controls. The worker is an in-memory channel:
//! no display configuration, DDC/CI, audio endpoints, registry, profile files,
//! tray icons, global hotkeys or real input injection are used.
//
// Keep one fixture/test on one thread: Win32 class registration, focus and
// message-queue state are thread-affine. Optional previews are captured
// exclusively from this fixture's own HWND using an offscreen DIB, never
// the desktop or another application's window. No physical hardware is tested.
use super::*;
use std::cell::{Cell, Ref, RefMut};
use std::sync::mpsc::{Receiver, Sender};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{SetActiveWindow, SetFocus};

// CI desktop may be ~1024px wide. Allow this fixture HWND to extend
// offscreen for real larger client geometry. Preserve production minimums;
// no physical display, work area or other HWND is changed.
unsafe extern "system" fn mock_wide_window(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _data: usize,
) -> LRESULT {
    unsafe {
        let result = DefSubclassProc(hwnd, msg, wparam, lparam);
        if msg == WM_GETMINMAXINFO && lparam != 0 {
            let info = &mut *(lparam as *mut MINMAXINFO);
            info.ptMaxTrackSize.x = info.ptMaxTrackSize.x.max(4096);
            info.ptMaxTrackSize.y = info.ptMaxTrackSize.y.max(4096);
        } else if msg == WM_NCDESTROY {
            RemoveWindowSubclass(hwnd, Some(mock_wide_window), id);
        }
        result
    }
}

struct Fixture {
    hwnd: HWND,
    state: Box<RefCell<Dashboard>>,
    commands: Receiver<Command>,
    events: Sender<Event>,
    old_dpi_context: DPI_AWARENESS_CONTEXT,
    _com: LiveCom,
}

impl Fixture {
    fn new() -> Self {
        unsafe {
            let old_dpi_context =
                SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let com = LiveCom(CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) >= 0);
            assert!(com.0, "native accessibility smoke could not initialize COM");
            let accessible: IAccPropServices = CoCreateInstance(
                &CLSID_AccPropServices,
                None,
                windows::Win32::System::Com::CLSCTX_INPROC_SERVER,
            )
            .expect("native MSAA property services unavailable");
            let common = INITCOMMONCONTROLSEX {
                dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_BAR_CLASSES | ICC_STANDARD_CLASSES,
            };
            assert_ne!(
                InitCommonControlsEx(&common),
                0,
                "common controls unavailable"
            );
            assert!(
                DisplayMap::register(),
                "could not register real display-map class"
            );
            let instance = GetModuleHandleW(null());
            let classes: [(PCWSTR, WNDPROC); 2] = [
                (WINDOW_CLASS, Some(window_proc)),
                (VIEW_CLASS, Some(view_proc)),
            ];
            for (name, procedure) in classes {
                let class = WNDCLASSW {
                    lpfnWndProc: procedure,
                    hInstance: instance,
                    hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                    hbrBackground: CreateSolidBrush(crate::theme::current().surface),
                    lpszClassName: name,
                    ..Default::default()
                };
                assert_ne!(
                    RegisterClassW(&class),
                    0,
                    "{}",
                    last_error("Native smoke test could not register the dashboard class")
                );
            }
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE,
                WINDOW_CLASS,
                w!("Dashboard native smoke (mock hardware)"),
                WINDOW_STYLE,
                30,
                30,
                640,
                600,
                null_mut(),
                null_mut(),
                instance,
                null(),
            );
            assert!(
                !hwnd.is_null(),
                "{}; a window-capable Windows desktop/session is required",
                last_error("Native smoke test could not create a Win32 window")
            );
            let (worker, commands, events) = Worker::test_channel();
            let state = Box::new(RefCell::new(
                Dashboard::new_with_worker(hwnd, Some(accessible), worker)
                    .expect("could not construct the real Dashboard controls"),
            ));
            SetWindowLongPtrW(
                hwnd,
                GWLP_USERDATA,
                (&*state as *const RefCell<Dashboard>) as isize,
            );
            assert_ne!(
                SetWindowSubclass(hwnd, Some(mock_wide_window), 0x4b57, 0),
                0,
                "mock large-window test constraints"
            );
            {
                let mut dashboard = state.borrow_mut();
                dashboard.initial_resize = false;
                // deterministic 96-DPI starting point; later exercise a
                // simulated WM_DPICHANGED without changing system settings.
                dashboard.dpi = 96;
                dashboard.update_fonts();
                dashboard.reflow();
            }
            ShowWindow(hwnd, SW_SHOWNORMAL);
            assert_ne!(IsWindowVisible(hwnd), 0, "test dashboard is not visible");
            let fixture = Self {
                hwnd,
                state,
                commands,
                events,
                old_dpi_context,
                _com: com,
            };
            fixture.resize_client(600, 440);
            fixture.pump();
            fixture
        }
    }

    fn dashboard(&self) -> Ref<'_, Dashboard> {
        self.state.borrow()
    }

    fn dashboard_mut(&self) -> RefMut<'_, Dashboard> {
        self.state.borrow_mut()
    }

    fn pump(&self) {
        unsafe {
            let mut msg = MSG::default();
            // Avoid a hanging test in the event of an accidental message
            // self-post loop. Normal dispatch always empties this queue.
            for _ in 0..10_000 {
                if PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) == 0 {
                    return;
                }
                assert_ne!(msg.message, WM_QUIT, "unexpected dashboard shutdown");
                // Geometry-only regression cases deliberately resize hundreds
                // of times. Test the settle timer explicitly below, with a
                // deterministic monotonic deadline rather than CI run speed.
                if msg.hwnd == self.hwnd
                    && msg.message == WM_TIMER
                    && msg.wParam == WINDOW_SETTLE_TIMER
                {
                    continue;
                }
                if IsDialogMessageW(self.hwnd, &msg) == 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            panic!("native dashboard message queue never became empty");
        }
    }

    fn event(&self, event: Event) {
        self.events.send(event).expect("mock worker disconnected");
        unsafe { SendMessageW(self.hwnd, WORKER_READY, 0, 0) };
        self.pump();
    }

    fn events(&self, events: impl IntoIterator<Item = Event>) {
        for event in events {
            self.events.send(event).expect("mock worker disconnected");
        }
        unsafe { SendMessageW(self.hwnd, WORKER_READY, 0, 0) };
        self.pump();
    }

    fn click(&self, button: HWND) {
        assert_visible(button);
        assert_ne!(unsafe { IsWindowEnabled(button) }, 0, "button is disabled");
        unsafe { SendMessageW(button, BM_CLICK, 0, 0) };
        self.pump();
    }

    fn tab(&self, page: Page) {
        let i = match page {
            Page::Displays => 0,
            Page::Monitors => 1,
            Page::Devices => 2,
        };
        let button = self.dashboard().advanced.nav[i];
        self.click(button);
        assert!(
            self.dashboard().advanced.page == page,
            "tab click did not change page"
        );
    }

    fn scroll_message(&self, code: i32) {
        let view = self.dashboard().view;
        unsafe { SendMessageW(view, WM_VSCROLL, code as usize, 0) };
        self.pump();
    }

    fn wheel(&self, hwnd: HWND, delta: i16) {
        // Send only to this window, with a synthetic delta and a real screen
        // point on the target. Never use SendInput or touch a user's mouse.
        let rect = screen_rect(hwnd);
        let x = rect.left + (rect.right - rect.left) / 2;
        let y = rect.top + (rect.bottom - rect.top) / 2;
        let point = ((y as u16 as u32) << 16) | (x as u16 as u32);
        unsafe {
            SendMessageW(
                hwnd,
                WM_MOUSEWHEEL,
                (u32::from(delta as u16) << 16) as usize,
                point as isize,
            );
        }
        self.pump();
    }

    fn resize_client(&self, width: i32, height: i32) {
        unsafe {
            let mut rect = RECT {
                right: width,
                bottom: height,
                ..Default::default()
            };
            assert_ne!(
                AdjustWindowRectExForDpi(
                    &mut rect,
                    WINDOW_STYLE,
                    0,
                    WINDOW_EX_STYLE,
                    self.dashboard().dpi,
                ),
                0
            );
            assert_ne!(
                SetWindowPos(
                    self.hwnd,
                    null_mut(),
                    0,
                    0,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                ),
                0
            );
            self.pump();
        }
    }

    fn drain_commands(&self) -> Vec<Command> {
        self.commands.try_iter().collect()
    }

    fn choose(&self, combo: HWND, index: usize) {
        assert_visible(combo);
        assert_ne!(unsafe { IsWindowEnabled(combo) }, 0, "combo is disabled");
        unsafe {
            assert_eq!(SendMessageW(combo, CB_SETCURSEL, index, 0), index as isize);
            let id = GetDlgCtrlID(combo) as u16;
            SendMessageW(
                GetParent(combo),
                WM_COMMAND,
                (usize::from(CBN_SELCHANGE as u16) << 16) | usize::from(id),
                combo as isize,
            );
        }
        self.pump();
    }

    fn track_to(&self, track: HWND, percent: u8) {
        assert_visible(track);
        assert_ne!(unsafe { IsWindowEnabled(track) }, 0, "slider is disabled");
        unsafe {
            SendMessageW(track, TBM_SETPOS, 1, percent as isize);
            SendMessageW(
                GetParent(track),
                WM_HSCROLL,
                TB_THUMBTRACK as usize | (usize::from(percent) << 16),
                track as isize,
            );
        }
        self.pump();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        unsafe {
            // Clear the borrowed pointer *before* destroying child windows.
            // The test did not add a tray icon; don't execute tray cleanup.
            if IsWindow(self.hwnd) != 0 {
                self.state.borrow().clear_accessibility();
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                DestroyWindow(self.hwnd);
            }
            if !self.old_dpi_context.is_null() {
                SetThreadDpiAwarenessContext(self.old_dpi_context);
            }
        }
    }
}

fn screen_rect(hwnd: HWND) -> RECT {
    assert!(!hwnd.is_null(), "missing HWND");
    let mut rect = RECT::default();
    assert_ne!(
        unsafe { GetWindowRect(hwnd, &mut rect) },
        0,
        "GetWindowRect failed"
    );
    rect
}

fn relative_rect(hwnd: HWND, parent: HWND) -> (i32, i32, i32, i32) {
    let mut r = screen_rect(hwnd);
    unsafe { MapWindowPoints(null_mut(), parent, (&mut r as *mut RECT).cast(), 2) };
    (r.left, r.top, r.right, r.bottom)
}

fn client_rect(hwnd: HWND) -> RECT {
    let mut r = RECT::default();
    assert_ne!(unsafe { GetClientRect(hwnd, &mut r) }, 0);
    r
}

fn assert_visible(hwnd: HWND) {
    assert_ne!(
        unsafe { IsWindowVisible(hwnd) },
        0,
        "expected visible control"
    );
    let r = screen_rect(hwnd);
    assert!(
        r.right > r.left && r.bottom > r.top,
        "control has zero size"
    );
}

fn assert_hidden(hwnd: HWND) {
    assert_eq!(
        unsafe { IsWindowVisible(hwnd) },
        0,
        "hidden tab leaked a control"
    );
}

fn verify_native_slider_keyboard(f: &Fixture, track: HWND, id: &str) {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_END, VK_HOME, VK_RIGHT};
    assert_eq!(unsafe { SendMessageW(track, TBM_GETRANGEMIN, 0, 0) }, 0);
    assert_eq!(unsafe { SendMessageW(track, TBM_GETRANGEMAX, 0, 0) }, 100);
    f.dashboard_mut().reveal_focus(track);
    unsafe {
        SetActiveWindow(f.hwnd);
        SetFocus(track);
    }
    f.pump();
    assert_eq!(unsafe { GetFocus() }, track);
    f.drain_commands();
    for (key, expected) in [(VK_RIGHT, 42), (VK_HOME, 0), (VK_END, 100)] {
        unsafe {
            SendMessageW(track, WM_KEYDOWN, key as usize, 0);
            SendMessageW(track, WM_KEYUP, key as usize, 0);
        }
        f.pump();
        assert_eq!(track_value(track), expected);
        msaa_assertion(track, Some(expected));
        assert_eq!(
            full_control_text(f.dashboard().cards[0].sliders[0].value),
            format!("{expected}%")
        );
        let commands = f.drain_commands();
        let writes: Vec<_> = commands
            .iter()
            .filter_map(|command| match command {
                Command::Set {
                    id: target,
                    setting: Setting::Brightness,
                    percent,
                    request,
                } if target == id => Some((*percent, *request)),
                _ => None,
            })
            .collect();
        assert_eq!(
            writes.len(),
            1,
            "one keyboard value change must request one write"
        );
        assert_eq!(writes[0].0, expected);
        assert_eq!(
            commands
                .iter()
                .filter(|c| matches!(c, Command::Set { .. }))
                .count(),
            1
        );
        f.event(Event::SetResult {
            id: id.to_owned(),
            setting: Setting::Brightness,
            percent: expected,
            request: writes[0].1,
            result: Ok(expected),
        });
    }

    // Exercise the real common-control thumb hit rectangle and its native
    // window proc. These are messages to our own mock HWND, not global input.
    // Re-reveal after the final readback, because a prior notification can
    // reflow the canvas. The native thumb and channel must be fully inside
    // the actual clipped viewport before exercising them.
    f.dashboard_mut().reveal_focus(track);
    f.pump();
    assert_visible(track);
    assert_ne!(unsafe { IsWindowEnabled(track) }, 0);
    let view = f.dashboard().view;
    let visible = relative_rect(track, view);
    let viewport = client_rect(view);
    let client = client_rect(track);
    assert!(
        visible.0 >= 0
            && visible.1 >= 0
            && visible.2 <= viewport.right
            && visible.3 <= viewport.bottom,
        "native drag fixture thumb is clipped: track {visible:?}, viewport {}x{}",
        viewport.right,
        viewport.bottom
    );
    let mut thumb = RECT::default();
    let mut channel = RECT::default();
    unsafe {
        SendMessageW(
            track,
            TBM_GETTHUMBRECT,
            0,
            (&mut thumb as *mut RECT) as isize,
        );
        SendMessageW(
            track,
            TBM_GETCHANNELRECT,
            0,
            (&mut channel as *mut RECT) as isize,
        );
    }
    assert!(thumb.right > thumb.left && thumb.bottom > thumb.top);
    assert!(channel.right > channel.left);
    let thumb_tuple = (thumb.left, thumb.top, thumb.right, thumb.bottom);
    let channel_tuple = (channel.left, channel.top, channel.right, channel.bottom);
    assert!(
        thumb.left >= 0
            && thumb.top >= 0
            && thumb.right <= client.right
            && thumb.bottom <= client.bottom,
        "native thumb rectangle outside track client: {thumb_tuple:?}, {}x{}",
        client.right,
        client.bottom
    );
    eprintln!(
        "Native drag fixture: track {visible:?} viewport {}x{}, client {}x{}, thumb {thumb_tuple:?}, channel {channel_tuple:?}",
        viewport.right, viewport.bottom, client.right, client.bottom
    );

    let point =
        |x: i32, y: i32| -> isize { (x as u16 as usize | ((y as u16 as usize) << 16)) as isize };
    let y = (thumb.top + thumb.bottom) / 2;
    let start = point((thumb.left + thumb.right) / 2, y);
    let middle = point((channel.left + channel.right) / 2, y);
    f.drain_commands();
    // Deliver this pointer gesture in one synchronous own-HWND transaction.
    // A message queue pump *while the native thumb still holds capture* can
    // dispatch unrelated desktop-origin mouse movement on a Windows runner
    // and invalidate a synthetic pointer path. Query real control position
    // and its synchronous parent notifications before releasing; then pump.
    let (capture_down, capture_move, dragged) = unsafe {
        SendMessageW(track, WM_LBUTTONDOWN, 1, start);
        let capture_down = GetCapture() == track;
        SendMessageW(track, WM_MOUSEMOVE, 1, middle);
        (capture_down, GetCapture() == track, track_value(track))
    };
    eprintln!(
        "Native drag fixture: captured on press {capture_down}, on move {capture_move}, immediate readback {dragged}"
    );
    assert!(
        capture_down && capture_move,
        "native thumb did not capture its own pointer gesture: down={capture_down}, move={capture_move}, thumb={thumb_tuple:?}, channel={channel_tuple:?}"
    );
    assert!(
        (35..=65).contains(&dragged),
        "native thumb did not drag to midpoint synchronously: {dragged}; thumb={thumb_tuple:?}, channel={channel_tuple:?}"
    );
    assert_eq!(
        full_control_text(f.dashboard().cards[0].sliders[0].value),
        format!("{dragged}%")
    );
    let writes = f.drain_commands();
    assert_eq!(
        writes
            .iter()
            .filter(|c| matches!(c, Command::Set { .. }))
            .count(),
        1,
        "one native drag move must issue one coalescible brightness request"
    );
    let request = writes
        .iter()
        .find_map(|c| match c {
            Command::Set {
                id: target,
                setting: Setting::Brightness,
                percent,
                request,
            } if target == id && *percent == dragged => Some(*request),
            _ => None,
        })
        .expect("drag did not target the selected mock brightness device");
    unsafe {
        SendMessageW(track, WM_LBUTTONUP, 0, middle);
        assert_ne!(
            GetCapture(),
            track,
            "native thumb did not release its pointer capture"
        );
    }
    f.pump();
    assert_eq!(
        track_value(track),
        dragged,
        "released thumb readback changed after processing queued messages"
    );
    assert!(
        !f.drain_commands()
            .iter()
            .any(|c| matches!(c, Command::Set { .. })),
        "native thumb release reissued unchanged brightness"
    );
    f.event(Event::SetResult {
        id: id.to_owned(),
        setting: Setting::Brightness,
        percent: dragged,
        request,
        result: Ok(dragged),
    });
}

fn track_value(hwnd: HWND) -> u8 {
    unsafe { SendMessageW(hwnd, TBM_GETPOS, 0, 0) as u8 }
}

fn scroll_info(view: HWND) -> SCROLLINFO {
    let mut info = SCROLLINFO {
        cbSize: size_of::<SCROLLINFO>() as u32,
        fMask: SIF_RANGE | SIF_PAGE | SIF_POS | SIF_TRACKPOS,
        ..Default::default()
    };
    assert_ne!(
        unsafe { GetScrollInfo(view, SB_VERT, &mut info) },
        0,
        "no viewport scroll info"
    );
    info
}

fn max_scroll(info: &SCROLLINFO) -> i32 {
    (info.nMax - (info.nPage.saturating_sub(1) as i32)).max(info.nMin)
}

fn monitor(index: usize) -> Monitor {
    Monitor {
        id: format!("mock-target-{index}"),
        device_name: format!(r"\\.\DISPLAY{}", index + 1),
        name: if index == 0 {
            "Built-in display".into()
        } else {
            format!("Mock panel {index}")
        },
        connection: if index == 0 {
            "Built-in".into()
        } else {
            "DisplayPort".into()
        },
        primary: index == 0,
        brightness: (index != 7).then_some(20 + index as u8 * 5),
        volume: (index > 0 && index != 7).then_some(30),
        contrast: (index > 0 && index != 7).then_some(60),
    }
}

fn tiles(monitors: &[Monitor]) -> Vec<DisplayTile> {
    monitors
        .iter()
        .enumerate()
        .map(|(index, monitor)| DisplayTile {
            device_name: monitor.device_name.clone(),
            route_key: format!("mock-source{index}:mock-route{index}:{}", monitor.id),
            x: index as i32 * 1280,
            y: 0,
            width: 1280,
            height: 720,
            primary: monitor.primary,
        })
        .collect()
}

struct Counts {
    layout: Cell<u32>,
    positions: Cell<u32>,
    paints: Cell<u32>,
}

unsafe extern "system" fn track_messages(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    data: usize,
) -> LRESULT {
    unsafe {
        let counts = &*(data as *const Counts);
        if matches!(msg, WM_WINDOWPOSCHANGED | WM_SIZE | WM_MOVE | WM_SHOWWINDOW) {
            counts.layout.set(counts.layout.get() + 1);
        }
        if msg == WM_WINDOWPOSCHANGED {
            counts.positions.set(counts.positions.get() + 1);
        }
        if msg == WM_PAINT {
            counts.paints.set(counts.paints.get() + 1);
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}

struct CountGuard {
    hwnd: HWND,
    counts: Box<Counts>,
}
impl CountGuard {
    fn watch(hwnd: HWND) -> Self {
        let counts = Box::new(Counts {
            layout: Cell::new(0),
            positions: Cell::new(0),
            paints: Cell::new(0),
        });
        assert_ne!(
            unsafe {
                SetWindowSubclass(
                    hwnd,
                    Some(track_messages),
                    0x4B44,
                    (&*counts as *const Counts) as usize,
                )
            },
            0
        );
        Self { hwnd, counts }
    }
}
impl Drop for CountGuard {
    fn drop(&mut self) {
        unsafe {
            RemoveWindowSubclass(self.hwnd, Some(track_messages), 0x4B44);
        }
    }
}

#[test]
fn native_dashboard_scroll_tabs_focus_and_mock_controls() {
    let f = Fixture::new();
    let monitors: Vec<_> = (0..8).map(monitor).collect();
    f.events([
        Event::Topology(Ok(independent_mock_topology(&monitors))),
        Event::DisplayMap(Ok(tiles(&monitors))),
        Event::Monitors(monitors.clone()),
        Event::Presets(Ok(vec!["Desk".into(), "Travel".into()])),
    ]);

    // Initial page has only the display controls, and both native map and
    // first/second selection combos respond to their real parents.
    let (map, mode_combo, first_slider, last_slider, view, content) = {
        let d = f.dashboard();
        assert_eq!(d.cards.len(), 8);
        assert!(d.advanced.page == Page::Displays);
        assert_visible(d.map.hwnd);
        assert_visible(d.advanced.mode_display);
        assert_hidden(d.cards[0].sliders[0].track);
        (
            d.map.hwnd,
            d.advanced.mode_display,
            d.cards[0].sliders[0].track,
            d.cards[6].sliders[0].track,
            d.view,
            d.content,
        )
    };
    assert_eq!(unsafe { GetParent(content) }, view);
    assert_eq!(unsafe { GetParent(map) }, content);
    assert_eq!(unsafe { GetParent(first_slider) }, content);
    assert_eq!(unsafe { SendMessageW(mode_combo, CB_GETCOUNT, 0, 0) }, 8);

    // Scrolling moves the parent content surface exactly once, not each
    // child. Test 200 rapid direction reversals, and inspect a native child
    // message counter rather than asserting a flaky wall-clock benchmark.
    f.tab(Page::Monitors);
    assert_hidden(map);
    assert_visible(first_slider);
    assert_eq!(track_value(first_slider), 20);
    let initial_child = relative_rect(first_slider, content);
    let initial_content = relative_rect(content, view);
    assert_eq!(initial_content.1, 0);
    let initial_info = scroll_info(view);
    assert!(
        max_scroll(&initial_info) > 500,
        "fixture must overflow the viewport"
    );
    let watch = CountGuard::watch(first_slider);
    f.scroll_message(SB_PAGEDOWN);
    assert!(f.dashboard().scroll > 0);
    let after = relative_rect(content, view);
    assert_eq!(after.1, -f.dashboard().scroll);
    assert_eq!(relative_rect(first_slider, content), initial_child);
    f.scroll_message(SB_TOP);
    assert_eq!(f.dashboard().scroll, 0);
    let content_watch = CountGuard::watch(content);
    let nav = f.dashboard().advanced.nav[1];
    let nav_before = relative_rect(nav, f.hwnd);
    for _ in 0..100 {
        unsafe {
            SendMessageW(view, WM_VSCROLL, SB_LINEDOWN as usize, 0);
            SendMessageW(view, WM_VSCROLL, SB_LINEUP as usize, 0);
        }
    }
    f.pump();
    assert_eq!(f.dashboard().scroll, 0);
    assert_eq!(relative_rect(first_slider, content), initial_child);
    assert_eq!(
        watch.counts.layout.get(),
        0,
        "scroll re-laid out a child control"
    );
    assert_eq!(
        relative_rect(nav, f.hwnd),
        nav_before,
        "scroll moved the fixed nav"
    );
    assert_eq!(
        content_watch.counts.positions.get(),
        200,
        "each effective scroll must move the content surface once"
    );
    eprintln!(
        "Native scroll regression: 200 reversals, {} content moves, {} child placement/show/size messages, {} child paints",
        content_watch.counts.positions.get(),
        watch.counts.layout.get(),
        watch.counts.paints.get()
    );
    drop(content_watch);
    drop(watch);

    // 32-bit thumb target proxy (there is no real nonclient mouse drag in
    // headless/native CI). The real scroll_to path updates the native thumb.
    let midpoint = max_scroll(&scroll_info(view)) / 2;
    f.dashboard_mut().scroll_to(midpoint);
    f.pump();
    assert_eq!(f.dashboard().scroll, midpoint);
    assert_eq!(scroll_info(view).nPos, midpoint);
    assert_eq!(relative_rect(content, view).1, -midpoint);
    // Native release notification supplies a safe 16-bit position for this
    // small range; the larger-than-16-bit fallback is tested in scroll math.
    let thumb_release = midpoint / 2;
    assert!(thumb_release < 65536);
    unsafe {
        SendMessageW(
            view,
            WM_VSCROLL,
            SB_THUMBPOSITION as usize | ((thumb_release as usize) << 16),
            0,
        )
    };
    f.pump();
    assert_eq!(
        f.dashboard().scroll,
        thumb_release,
        "native thumb release missed its final position"
    );
    assert_eq!(scroll_info(view).nPos, thumb_release);
    f.scroll_message(SB_BOTTOM);
    let bottom = max_scroll(&scroll_info(view));
    assert_eq!(f.dashboard().scroll, bottom);
    assert_eq!(scroll_info(view).nPos, bottom);
    let display = screen_rect(first_slider);
    let clip = screen_rect(view);
    assert!(
        display.bottom <= clip.top,
        "offscreen first slider escaped viewport geometry"
    );

    // Status text changes must not move the fixed header or resize the
    // viewport: a stable footer is part of the scrolling regression fix.
    let viewport_before = relative_rect(view, f.hwnd);
    f.event(Event::Notice(Ok("Mock operation completed.".into())));
    assert_visible(f.dashboard().status);
    assert_eq!(
        control_text(f.dashboard().status),
        "Mock operation completed."
    );
    assert_eq!(relative_rect(view, f.hwnd), viewport_before);
    assert_eq!(relative_rect(nav, f.hwnd), nav_before);
    let info = scroll_info(view);
    assert!(f.dashboard().scroll <= max_scroll(&info));
    assert_eq!(info.nPos, f.dashboard().scroll);
    f.dashboard_mut().set_status("");
    f.pump();
    assert_visible(f.dashboard().status);
    assert_eq!(control_text(f.dashboard().status), "Ready");
    assert_eq!(relative_rect(view, f.hwnd), viewport_before);
    assert_eq!(relative_rect(nav, f.hwnd), nav_before);
    let info = scroll_info(view);
    assert!(f.dashboard().scroll <= max_scroll(&info));
    assert_eq!(info.nPos, f.dashboard().scroll);

    // A clipped child can remain WS_VISIBLE. Deliberately move the slider
    // partly underneath the header and verify Win32's hit test does not expose
    // the obscured portion. No desktop content is captured or clicked.
    f.dashboard_mut().scroll_to(initial_child.1 + 10);
    f.pump();
    let track = screen_rect(first_slider);
    let viewport = screen_rect(view);
    let point = POINT {
        x: (track.left + track.right) / 2,
        y: viewport.top - 5,
    };
    assert!(point.y >= track.top && point.y < track.bottom);
    let hit = unsafe { WindowFromPoint(point) };
    assert!(
        hit != first_slider && hit != content && unsafe { IsChild(content, hit) } == 0,
        "off-viewport child received the native hit test"
    );

    // Focus reveal must translate the parent and leave child controls intact.
    f.scroll_message(SB_TOP);
    unsafe {
        SetActiveWindow(f.hwnd);
        SetFocus(last_slider);
    }
    f.pump();
    assert_eq!(
        unsafe { GetFocus() },
        last_slider,
        "native focus could not be assigned; a window-capable Windows session is required"
    );
    let revealed = relative_rect(last_slider, view);
    assert!(
        revealed.1 >= 0 && revealed.3 <= client_rect(view).bottom,
        "focused slider was not scrolled into view: {revealed:?}"
    );

    let next = unsafe { GetNextDlgTabItem(f.hwnd, last_slider, 0) };
    assert!(!next.is_null(), "tab chain has no next control");
    assert_visible(next);
    assert_ne!(unsafe { IsWindowEnabled(next) }, 0);

    // Child wheel must scroll the viewport, not modify the monitor slider.
    // Honour user's OS wheel setting; querying is read-only.
    f.scroll_message(SB_TOP);
    f.dashboard_mut().reveal_focus(first_slider);
    f.pump();
    let before = f.dashboard().scroll;
    let value = track_value(first_slider);
    let mut lines = 3u32;
    unsafe {
        SystemParametersInfoW(
            SPI_GETWHEELSCROLLLINES,
            0,
            (&mut lines as *mut u32).cast(),
            0,
        );
    }
    f.wheel(first_slider, -120);
    let after = f.dashboard().scroll;
    if lines == 0 {
        assert_eq!(after, before, "system wheel scrolling is disabled");
    } else {
        assert!(after > before, "child wheel did not reach viewport");
    }
    assert_eq!(
        track_value(first_slider),
        value,
        "scroll accidentally changed a hardware slider"
    );
    assert!(
        !f.drain_commands()
            .iter()
            .any(|command| matches!(command, Command::Set { .. }))
    );

    // Native slider notifications and delayed confirmations: an old A result
    // must not clear a later A after an A→B→A burst.
    f.dashboard_mut().reveal_focus(first_slider);
    f.drain_commands();
    for percent in [40, 60, 40] {
        f.track_to(first_slider, percent);
        assert_eq!(
            full_control_text(f.dashboard().cards[0].sliders[0].value),
            format!("{percent}%"),
            "optimistic slider readout lags the track"
        );
    }
    // Native end-of-drag notifications must not duplicate the final request.
    unsafe {
        SendMessageW(
            GetParent(first_slider),
            WM_HSCROLL,
            TB_THUMBPOSITION as usize | (40usize << 16),
            first_slider as isize,
        );
        SendMessageW(
            GetParent(first_slider),
            WM_HSCROLL,
            TB_ENDTRACK as usize,
            first_slider as isize,
        );
    }
    f.pump();
    let writes: Vec<_> = f
        .drain_commands()
        .into_iter()
        .filter_map(|c| match c {
            Command::Set {
                id,
                setting: Setting::Brightness,
                percent,
                request,
            } => Some((id, percent, request)),
            _ => None,
        })
        .collect();
    assert_eq!(
        writes.len(),
        3,
        "native sliders did not route all user requests"
    );
    assert!(writes.windows(2).all(|pair| pair[0].2 < pair[1].2));
    assert!(writes.iter().all(|w| w.0 == monitors[0].id));
    f.event(Event::SetResult {
        id: writes[0].0.clone(),
        setting: Setting::Brightness,
        percent: 40,
        request: writes[0].2,
        result: Ok(39),
    });
    assert_eq!(
        track_value(first_slider),
        40,
        "stale result reset the current slider"
    );
    assert_eq!(
        f.dashboard().cards[0].sliders[0].pending,
        Some((writes[2].2, 40))
    );
    f.event(Event::SetResult {
        id: writes[2].0.clone(),
        setting: Setting::Brightness,
        percent: 40,
        request: writes[2].2,
        result: Ok(41),
    });
    assert_eq!(
        track_value(first_slider),
        41,
        "latest hardware readback was not displayed"
    );

    verify_native_slider_keyboard(&f, first_slider, &monitors[0].id);
    // Repeat responsive layouts at a narrow client width and a 150%-DPI
    // proxy. Check native option row containment and no hidden-tab leakage.
    f.resize_client(480, 440);
    for page in [Page::Displays, Page::Monitors, Page::Devices] {
        f.tab(page);
        let d = f.dashboard();
        for nav in d.advanced.nav {
            let r = relative_rect(nav, f.hwnd);
            let window = client_rect(f.hwnd);
            assert!(r.0 >= 0 && r.2 <= window.right && r.3 <= window.bottom);
        }
    }
    let suggested = RECT {
        left: 20,
        top: 20,
        right: 810,
        bottom: 740,
    };
    unsafe {
        SendMessageW(
            f.hwnd,
            WM_DPICHANGED,
            144usize | (144usize << 16),
            (&suggested as *const RECT) as isize,
        );
    }
    f.pump();
    assert_eq!(f.dashboard().dpi, 144);
    f.tab(Page::Monitors);
    let child = relative_rect(first_slider, content);
    let inner = client_rect(content);
    assert!(child.0 >= 0 && child.2 <= inner.right && child.1 >= 0 && child.3 <= inner.bottom);
    f.scroll_message(SB_BOTTOM);
    assert_eq!(f.dashboard().scroll, max_scroll(&scroll_info(view)));
    assert_eq!(relative_rect(content, view).1, -f.dashboard().scroll);
    f.tab(Page::Displays);
    assert_visible(map);
    assert_hidden(first_slider);
    assert_eq!(f.dashboard().scroll, 0);

    // Real native closed and open combo wheel routing; when closed the wheel
    // belongs to the page, when open it must remain with the drop-down list.
    // Context: the display mode combo is below the fold at narrow DPI.
    f.dashboard_mut().reveal_focus(mode_combo);
    f.pump();
    f.choose(mode_combo, 1);
    let before = f.dashboard().scroll;
    f.wheel(mode_combo, -120);
    assert_eq!(
        combo_index(mode_combo),
        Some(1),
        "closed-combo wheel changed the selected display"
    );
    if lines == 0 {
        assert_eq!(f.dashboard().scroll, before);
    } else {
        assert!(f.dashboard().scroll >= before);
        // The selection is near the bottom; a fully clamped scroll is allowed.
    }
    f.dashboard_mut().reveal_focus(mode_combo);
    f.pump();
    unsafe { SendMessageW(mode_combo, CB_SHOWDROPDOWN, 1, 0) };
    f.pump();
    assert_ne!(
        unsafe { SendMessageW(mode_combo, CB_GETDROPPEDSTATE, 0, 0) },
        0,
        "native dropdown failed to open"
    );
    let before = f.dashboard().scroll;
    let mut combo_info = COMBOBOXINFO {
        cbSize: size_of::<COMBOBOXINFO>() as u32,
        ..Default::default()
    };
    assert_ne!(unsafe { GetComboBoxInfo(mode_combo, &mut combo_info) }, 0);
    assert!(!combo_info.hwndList.is_null());
    f.wheel(combo_info.hwndList, -120);
    f.wheel(mode_combo, -120);
    assert_eq!(
        f.dashboard().scroll,
        before,
        "an open dropdown wheel scrolled the page"
    );
    unsafe { SendMessageW(mode_combo, CB_SHOWDROPDOWN, 0, 0) };
    f.pump();
    f.tab(Page::Monitors);
    let preset_edit = f.dashboard().advanced.preset_name;
    set_text(preset_edit, "Unsubmitted test preset");
    let before_edit = control_text(preset_edit);
    assert_eq!(before_edit, "Unsubmitted test preset");
    let original_card_track = f.dashboard().cards[0].sliders[0].track;
    let hidden_watch = CountGuard::watch(f.dashboard().first);
    f.events([
        Event::DisplayMap(Ok(tiles(&monitors))),
        Event::Monitors(monitors.clone()),
    ]);
    assert_eq!(
        hidden_watch.counts.layout.get(),
        0,
        "refresh briefly showed or moved a hidden-page control"
    );
    drop(hidden_watch);
    assert_eq!(
        control_text(preset_edit),
        before_edit,
        "refresh destroyed unsaved preset text"
    );
    assert_eq!(f.dashboard().cards[0].sliders[0].track, original_card_track);
    assert_visible(preset_edit);
    assert_hidden(map);
    for card in &f.dashboard().cards {
        for slider in &card.sliders {
            let label = relative_rect(slider.label, content);
            let track = relative_rect(slider.track, content);
            let value = relative_rect(slider.value, content);
            assert!(
                label.2 <= track.0 && track.2 <= value.0,
                "label/track/value overlap"
            );
        }
    }
    f.tab(Page::Displays);

    // Refresh data with the same IDs and capabilities: retain the original
    // track HWND (no focus churn) rather than recreating controls.
    f.event(Event::Monitors(monitors));
    assert_eq!(f.dashboard().cards[0].sliders[0].track, first_slider);
    assert!(unsafe { IsWindow(first_slider) } != 0);
    // Design-only checks run through the same real fixture and mocked worker.
    verify_settings_name_entry(&f);
    verify_map_primary_preview(&f);
    verify_topology_preview(&f);
    verify_startup_preference(&f);
    verify_color_readback(&f);
    verify_linked_brightness(&f);
    verify_monitor_inventory_failure(&f);
    verify_unconfirmed_monitor_slider(&f);
    verify_device_page(&f);
    verify_peripheral_hotplug_and_resume(&f);
    verify_batteryhub_page(&f);
    verify_logitech_page(&f);
    verify_native_device_selection(&f);
    verify_device_rebuild_focus(&f);
    verify_status_footer_overflow(&f);
    verify_adaptive_design(&f);
    verify_live_resize(&f);
    verify_window_settle_refresh(&f);
    verify_widget_hidden_dashboard_lifecycle(&f);
    verify_mock_taskbar_widget(&f);
    verify_multi_widget_preview(&f);
    capture_design_previews(&f);

    // Escape/IDCANCEL is a hide operation, never the tray Quit command.
    unsafe { SendMessageW(f.hwnd, WM_COMMAND, IDCANCEL as usize, 0) };
    f.pump();
    assert_ne!(
        unsafe { IsWindow(f.hwnd) },
        0,
        "Escape destroyed the dashboard"
    );
    assert_eq!(
        unsafe { IsWindowVisible(f.hwnd) },
        0,
        "Escape did not hide the dashboard"
    );
    unsafe { SendMessageW(f.hwnd, SHOW_DASHBOARD, 0, 0) };
    f.pump();
    assert_visible(f.hwnd);
    assert!(
        !f.drain_commands().iter().any(|c| matches!(
            c,
            Command::Arrange { .. }
                | Command::Swap { .. }
                | Command::MakePrimary { .. }
                | Command::SetDdc { .. }
                | Command::PreviewTopology { .. }
        )),
        "smoke test attempted an unintended hardware action"
    );
    verify_deferred_window_actions(&f);
}

/// Model a nested modal message pump by holding Dashboard's real mutable
/// borrow while dispatching the native window procedure. Do not create a
/// real dialog, register hotkeys or touch the system tray.
fn verify_deferred_window_actions(f: &Fixture) {
    let hwnd = f.hwnd;
    unsafe {
        // Close while busy must be deferred as hide, NOT default Windows
        // destruction, and timer ticks during the nested pump must not quit.
        let held = f.dashboard_mut();
        SendMessageW(hwnd, WM_CLOSE, 0, 0);
        assert_ne!(IsWindow(hwnd), 0, "nested close destroyed the app");
        assert_eq!(WindowAction::deferred(hwnd), Some(WindowAction::Hide));
        SendMessageW(hwnd, WM_TIMER, DEFERRED_WINDOW_TIMER, 0);
        assert_ne!(IsWindowVisible(hwnd), 0);
        drop(held);
        SendMessageW(hwnd, WM_TIMER, DEFERRED_WINDOW_TIMER, 0);
        assert_ne!(IsWindow(hwnd), 0);
        assert_eq!(IsWindowVisible(hwnd), 0);

        // The tray/second-instance open must not be lost when the UI is
        // busy. A later request to open Devices supersedes simple Open.
        let held = f.dashboard_mut();
        SendMessageW(hwnd, SHOW_DASHBOARD, 0, 0);
        SendMessageW(hwnd, SHOW_DEVICES_FROM_WIDGET, 0, 0);
        SendMessageW(hwnd, WM_TIMER, DEFERRED_WINDOW_TIMER, 0);
        assert_eq!(
            WindowAction::deferred(hwnd),
            Some(WindowAction::ShowDevices)
        );
        assert_eq!(IsWindowVisible(hwnd), 0);
        drop(held);
        SendMessageW(hwnd, WM_TIMER, DEFERRED_WINDOW_TIMER, 0);
        assert_ne!(IsWindowVisible(hwnd), 0);
        assert!(f.dashboard().advanced.page == Page::Devices);
        f.pump();

        // Quit dominates a later visibility request, waits for the outer
        // borrow, then takes the real WM_DESTROY path with cleanup/WM_QUIT.
        let held = f.dashboard_mut();
        SendMessageW(hwnd, WM_COMMAND, TRAY_QUIT as usize, 0);
        SendMessageW(hwnd, SHOW_DASHBOARD, 0, 0);
        SendMessageW(hwnd, WM_TIMER, DEFERRED_WINDOW_TIMER, 0);
        assert_ne!(IsWindow(hwnd), 0, "nested quit skipped WM_DESTROY cleanup");
        assert_eq!(WindowAction::deferred(hwnd), Some(WindowAction::Quit));
        drop(held);
        SendMessageW(hwnd, WM_TIMER, DEFERRED_WINDOW_TIMER, 0);
        assert_eq!(IsWindow(hwnd), 0, "deferred quit did not destroy own HWND");
        assert!(WindowAction::deferred(hwnd).is_none());
        let mut msg = MSG::default();
        assert_ne!(
            PeekMessageW(&mut msg, null_mut(), WM_QUIT, WM_QUIT, PM_REMOVE),
            0,
            "destroyed window did not post quit after cleanup"
        );
        assert_eq!(msg.message, WM_QUIT);
    }
}

fn verify_status_footer_overflow(f: &Fixture) {
    let old_size = client_rect(f.hwnd);
    let old_dpi = f.dashboard().dpi;
    let old_scale = crate::theme::set_text_scale_for_test(100);
    let long_status = format!(
        "Unable to save the monitor settings. {}. Retry after reviewing these exact diagnostic details.",
        "long-device-identifier-without-a-word-break".repeat(15)
    );
    for (width, height, scale) in [(360, 320, 225), (480, 600, 225), (1200, 760, 100)] {
        crate::theme::set_text_scale_for_test(scale);
        dpi_proxy(f, 96, width, height);
        f.tab(Page::Displays);
        f.scroll_message(SB_BOTTOM);
        let (view, detail, status, scroll) = {
            let d = f.dashboard();
            (d.view, d.status_details, d.status, d.scroll)
        };
        let before = relative_rect(view, f.hwnd);
        f.event(Event::Notice(Ok(long_status.clone())));
        assert_visible(detail);
        assert_ne!(unsafe { IsWindowEnabled(detail) }, 0);
        let caption = full_control_text(status);
        assert!(caption.ends_with('…') && caption != long_status);
        assert_eq!(
            msaa_name(status),
            long_status,
            "status preview discarded full accessible diagnostic"
        );
        assert!(msaa_name(detail).contains("full dashboard status"));
        verify_wrapping_note(status, 96);
        verify_visible_controls(f.hwnd, 96);
        let a = relative_rect(status, f.hwnd);
        let b = relative_rect(detail, f.hwnd);
        assert!(a.2 <= b.0 && before.3 <= a.1 && before.3 <= b.1);
        assert_eq!(relative_rect(view, f.hwnd), before);
        assert_eq!(f.dashboard().scroll, scroll);
        // The native action is in the Tab chain. Clearing status returns
        // focus to the page navigation rather than a now-hidden control.
        let previous = unsafe { GetNextDlgTabItem(f.hwnd, detail, 1) };
        assert!(!previous.is_null() && previous != detail);
        assert_ne!(unsafe { IsWindowEnabled(previous) }, 0);
        unsafe {
            SetActiveWindow(f.hwnd);
            SetFocus(detail);
        }
        f.pump();
        assert_eq!(unsafe { GetFocus() }, detail);
        f.event(Event::Notice(Ok("Ready for review.".into())));
        assert_hidden(detail);
        assert_eq!(full_control_text(status), "Ready for review.");
        assert_eq!(msaa_name(status), "Ready for review.");
        assert_eq!(unsafe { GetFocus() }, f.dashboard().advanced.nav[0]);
        assert_eq!(relative_rect(view, f.hwnd), before);
        assert_eq!(f.dashboard().scroll, scroll);
    }
    f.dashboard_mut().set_status("");
    crate::theme::set_text_scale_for_test(old_scale);
    dpi_proxy(f, old_dpi, old_size.right, old_size.bottom);
}

fn verify_unconfirmed_monitor_slider(f: &Fixture) {
    f.tab(Page::Monitors);
    let ids: Vec<_> = f
        .dashboard()
        .cards
        .iter()
        .map(|c| c.monitor.id.clone())
        .collect();
    let originals: Vec<_> = f
        .dashboard()
        .cards
        .iter()
        .map(|c| c.monitor.clone())
        .collect();
    let track = f.dashboard().cards[0].sliders[0].track;
    let old_value = track_value(track);
    let first = if old_value == 40 { 41 } else { 40 };
    let second = if first == 70 { 71 } else { 70 };
    f.drain_commands();
    f.track_to(track, first);
    f.track_to(track, second);
    let writes: Vec<_> = f
        .drain_commands()
        .into_iter()
        .filter_map(|c| match c {
            Command::Set {
                id,
                setting: Setting::Brightness,
                request,
                percent,
            } if id == ids[0] => Some((request, percent)),
            _ => None,
        })
        .collect();
    assert_eq!(writes.len(), 2);
    let bad = |request, percent| {
        Event::SetResult {
        id: ids[0].clone(), setting: Setting::Brightness, request, percent,
        result: Err("The monitor accepted the request but did not confirm its value. Refresh the display to check.".into()),
    }
    };
    f.event(bad(writes[0].0, writes[0].1));
    assert_eq!(f.dashboard().cards[0].sliders[0].pending, Some(writes[1]));
    assert!(!f.dashboard().cards[0].sliders[0].unconfirmed);
    assert_eq!(track_value(track), second);
    f.event(bad(writes[1].0, writes[1].1));
    {
        let d = f.dashboard();
        let slider = &d.cards[0].sliders[0];
        assert!(slider.unconfirmed && slider.pending.is_none());
        assert_eq!(full_control_text(slider.value), "—");
        assert_eq!(unsafe { IsWindowEnabled(slider.track) }, 0);
        assert!(msaa_name(slider.track).contains("unconfirmed"));
        assert_ne!(unsafe { IsWindowEnabled(d.cards[1].sliders[0].track) }, 0);
    }
    // A color readback of another monitor is genuinely fresh only for
    // THAT monitor. It must not make our unknown slider editable again.
    let mut updated = originals[1].clone();
    updated.brightness = Some(83);
    f.event(Event::DdcChanged {
        id: ids[1].clone(),
        control: DdcControl::ColorPreset,
        result: Ok(crate::ddc_controls::Change {
            current: Some(5),
            message: "Color preset confirmed.".into(),
        }),
        readback: Some(Ok(updated)),
    });
    assert!(f.dashboard().cards[0].sliders[0].unconfirmed);
    assert_eq!(
        full_control_text(f.dashboard().cards[0].sliders[0].value),
        "—"
    );
    let refresh = f.dashboard().refresh;
    f.click(refresh);
    f.drain_commands();
    f.events([
        Event::DisplayMap(Ok(tiles(&originals))),
        Event::Monitors(originals),
    ]);
    let track = f.dashboard().cards[0].sliders[0].track;
    let confirmed = track_value(track);
    assert!(!f.dashboard().cards[0].sliders[0].unconfirmed);
    assert_ne!(unsafe { IsWindowEnabled(track) }, 0);
    assert!(!msaa_name(track).contains("unconfirmed"));
    let attempted = if confirmed == 50 { 51 } else { 50 };
    f.track_to(track, attempted);
    let request = f
        .drain_commands()
        .into_iter()
        .find_map(|c| match c {
            Command::Set {
                id,
                setting: Setting::Brightness,
                request,
                ..
            } if id == ids[0] => Some(request),
            _ => None,
        })
        .expect("monitor slider write");
    f.event(Event::SetResult {
        id: ids[0].clone(),
        setting: Setting::Brightness,
        request,
        percent: attempted,
        result: Err("Finish the display arrangement before changing monitor controls.".into()),
    });
    assert!(!f.dashboard().cards[0].sliders[0].unconfirmed);
    assert_eq!(
        track_value(track),
        confirmed,
        "pre-write rejection lost valid confirmed value"
    );
    f.tab(Page::Displays);
}

fn verify_monitor_inventory_failure(f: &Fixture) {
    f.tab(Page::Monitors);
    let originals: Vec<_> = f
        .dashboard()
        .cards
        .iter()
        .map(|card| card.monitor.clone())
        .collect();
    let first_track = f.dashboard().cards[0].sliders[0].track;
    assert_ne!(unsafe { IsWindowEnabled(first_track) }, 0);
    f.drain_commands();
    f.event(Event::Error("Mock monitor inventory failed".into()));
    {
        let d = f.dashboard();
        assert_eq!(
            d.cards.len(),
            originals.len(),
            "old monitoring context lost"
        );
        assert!(d.display_dirty && !d.map_fresh && d.suppress_auto_refresh);
        assert!(!d.refreshing);
        assert!(full_control_text(d.section).contains("Out of date"));
        assert!(full_control_text(d.status).contains("Refresh"));
        assert!(
            d.cards
                .iter()
                .flat_map(|card| &card.sliders)
                .all(|slider| unsafe { IsWindowEnabled(slider.track) } == 0)
        );
        for action in [
            d.advanced.dim_all,
            d.advanced.brighten_all,
            d.advanced.ddc_read,
            d.advanced.ddc_input_set,
            d.advanced.ddc_color_set,
            d.advanced.preset_apply,
            d.advanced.mode_preview,
            d.advanced.make_primary,
        ] {
            assert_eq!(
                unsafe { IsWindowEnabled(action) },
                0,
                "stale write action still enabled"
            );
        }
        assert_ne!(
            unsafe { IsWindowEnabled(d.refresh) },
            0,
            "no way to retry monitor scan"
        );
        verify_wrapping_note(d.section, d.dpi);
    }
    unsafe { SendMessageW(f.hwnd, WM_TIMER, DISPLAY_REFRESH_TIMER, 0) };
    f.pump();
    assert!(
        !f.drain_commands()
            .iter()
            .any(|c| matches!(c, Command::Refresh)),
        "failed scan created unlimited auto-retry"
    );
    let refresh = f.dashboard().refresh;
    f.click(refresh);
    assert!(
        f.drain_commands()
            .iter()
            .any(|c| matches!(c, Command::Refresh))
    );
    f.events([
        Event::DisplayMap(Ok(tiles(&originals))),
        Event::Monitors(originals),
    ]);
    {
        let d = f.dashboard();
        assert!(!d.refreshing && !d.display_dirty && !d.suppress_auto_refresh);
        assert_eq!(full_control_text(d.section), "Monitor settings");
        assert_ne!(unsafe { IsWindowEnabled(first_track) }, 0);
    }
    f.tab(Page::Displays);
}

// These mock commands cover legal maximum-length names through the actual
// Win32 EDIT/button path, not just the storage parser. No hotkeys are
// registered: the mock profile helper supplies all-disabled bindings.
fn verify_settings_name_entry(f: &Fixture) {
    let monitors: Vec<_> = f
        .dashboard()
        .cards
        .iter()
        .map(|card| card.monitor.clone())
        .collect();
    let layout = tiles(&monitors);
    let (profiles, disabled) = crate::profiles::mock_profiles_for_ui(&layout);
    f.events([
        Event::DisplayMap(Ok(layout.clone())),
        Event::Monitors(monitors),
        Event::LayoutProfiles(Ok((profiles.clone(), disabled.clone()))),
        Event::Presets(Ok(vec!["Desk".into(), "Travel".into()])),
    ]);
    f.tab(Page::Displays);
    f.drain_commands();
    let (edit, save) = {
        let d = f.dashboard();
        (d.advanced.profile_name, d.advanced.profile_save)
    };
    let name = "🦎".repeat(48);
    assert_eq!(name.encode_utf16().count(), 96);
    set_text(edit, "");
    let text = wide(&name);
    unsafe {
        SendMessageW(edit, EM_REPLACESEL, 1, text.as_ptr() as isize);
    }
    assert_eq!(read_edit_text(edit).unwrap(), name);
    f.click(save);
    assert!(f.drain_commands().iter().any(|command| {
        matches!(command, Command::SaveLayout { name: actual, expected } if actual == &name && expected == &layout)
    }));
    f.event(Event::LayoutProfiles(Ok((profiles, disabled))));
    set_text(edit, &"x".repeat(EDIT_TEXT_LIMIT + 1));
    assert!(read_edit_text(edit).is_err());
    f.drain_commands();
    f.click(save);
    assert!(
        !f.drain_commands()
            .iter()
            .any(|command| matches!(command, Command::SaveLayout { .. }))
    );
    set_text(edit, "");

    f.tab(Page::Monitors);
    f.drain_commands();
    let (edit, save) = {
        let d = f.dashboard();
        (d.advanced.preset_name, d.advanced.preset_save)
    };
    let name = "P".repeat(128);
    set_text(edit, "");
    let text = wide(&name);
    unsafe {
        SendMessageW(edit, EM_REPLACESEL, 1, text.as_ptr() as isize);
    }
    assert_eq!(read_edit_text(edit).unwrap(), name);
    f.click(save);
    assert!(
        f.drain_commands()
            .iter()
            .any(|command| { matches!(command, Command::SavePreset(actual) if actual == &name) })
    );
    f.events([
        Event::PresetFinished(Ok("Mock preset saved".into())),
        Event::Presets(Ok(vec!["Desk".into(), "Travel".into()])),
    ]);
    set_text(edit, &"x".repeat(129));
    f.drain_commands();
    f.click(save);
    assert!(
        !f.drain_commands()
            .iter()
            .any(|command| matches!(command, Command::SavePreset(_)))
    );
    set_text(edit, "");
    f.tab(Page::Displays);
    f.drain_commands();
}

// The real page submits one explicit linked worker command with identities,
// not cached percentages. Only actual readbacks update the slider controls.
fn verify_linked_brightness(f: &Fixture) {
    f.tab(Page::Monitors);
    f.drain_commands();
    let originals: Vec<_> = f
        .dashboard()
        .cards
        .iter()
        .map(|c| c.monitor.clone())
        .collect();
    let brightness = f.dashboard().cards[1]
        .sliders
        .iter()
        .find(|s| s.setting == Setting::Brightness)
        .unwrap()
        .track;
    let volume = f.dashboard().cards[1]
        .sliders
        .iter()
        .find(|s| s.setting == Setting::Volume)
        .unwrap()
        .track;
    let old_brightness = track_value(brightness);
    let old_volume = track_value(volume);
    f.dashboard_mut().quick_brightness(-10);
    let commands = f.drain_commands();
    let steps: Vec<_> = commands
        .iter()
        .filter_map(|c| {
            if let Command::ShiftBrightness { expected, delta } = c {
                Some((expected, *delta))
            } else {
                None
            }
        })
        .collect();
    assert_eq!(steps.len(), 1);
    assert_eq!(steps[0].1, -10);
    assert_eq!(steps[0].0.len(), originals.len());
    assert!(!commands.iter().any(|c| matches!(c, Command::Set { .. })));
    assert!(f.dashboard().advanced.preset_busy);
    assert_eq!(
        track_value(brightness),
        old_brightness,
        "must wait for fresh actual value"
    );
    // Simulate an externally changed brightness and hardware rounding.
    let mut before = originals.clone();
    for m in &mut before {
        m.volume = None;
        m.contrast = None;
    }
    before[1].brightness = Some(80);
    let target = before[1].id.clone();
    let plan = crate::presets::shift_brightness(&before, -10).unwrap();
    let batch = plan.execute(|id, _, percent| Ok(if id == target { 68 } else { percent }));
    f.event(Event::LinkedBrightness(Ok((before, batch))));
    assert!(!f.dashboard().advanced.preset_busy);
    assert_eq!(track_value(brightness), 68);
    assert_eq!(
        track_value(volume),
        old_volume,
        "brightness-only read must not alter speaker controls"
    );
    assert!(full_control_text(f.dashboard().advanced.linked_note).contains("1 rounded"));
    f.events([
        Event::DisplayMap(Ok(tiles(&originals))),
        Event::Monitors(originals),
    ]);
    f.tab(Page::Displays);
}

// Native map action, not just a command-layer unit test: explicit
// keyboard selection, primary/secondary eligibility and timed preview/revert.
fn verify_map_primary_preview(f: &Fixture) {
    f.tab(Page::Displays);
    let (map, button, original, monitors) = {
        let d = f.dashboard();
        (
            d.map.hwnd,
            d.map_primary,
            d.advanced.tiles.clone(),
            d.cards
                .iter()
                .map(|c| c.monitor.clone())
                .collect::<Vec<_>>(),
        )
    };
    assert!(original.len() >= 2);
    assert_visible(button);
    assert!(msaa_name(button).contains("Make selected display primary"));
    let select = |primary: bool| {
        for _ in 0..=original.len() {
            let chosen = f.dashboard().map.selected_device();
            if chosen.as_ref().is_some_and(|name| {
                original
                    .iter()
                    .any(|t| t.device_name == *name && t.primary == primary)
            }) {
                return chosen.unwrap();
            }
            unsafe {
                SetFocus(map);
                SendMessageW(map, WM_KEYDOWN, 0x20, 0); // Space
            }
            f.pump();
        }
        panic!("map keyboard selection did not reach requested monitor");
    };
    select(true);
    assert_eq!(unsafe { IsWindowEnabled(button) }, 0);
    let selected = select(false);
    assert_ne!(unsafe { IsWindowEnabled(button) }, 0);
    assert_eq!(unsafe { GetNextDlgTabItem(f.hwnd, map, 0) }, button);
    f.drain_commands();
    f.dashboard_mut().reveal_focus(button);
    f.click(button);
    let commands = f.drain_commands();
    assert_eq!(commands.iter().filter(|c| {
        matches!(c, Command::MakePrimary { expected, device_name } if device_name == &selected && expected == &original)
    }).count(), 1, "map action must target the explicit verified selection");
    assert!(!commands.iter().any(|c| matches!(c, Command::KeepLayout)));
    assert!(f.dashboard().layout_state == LayoutState::Applying);
    assert_eq!(unsafe { IsWindowEnabled(button) }, 0);

    let chosen = original.iter().find(|t| t.device_name == selected).unwrap();
    let (ox, oy) = (chosen.x, chosen.y);
    let mut trial = original.clone();
    for tile in &mut trial {
        tile.x -= ox;
        tile.y -= oy;
        tile.primary = tile.device_name == selected;
    }
    f.events([
        Event::LayoutPending {
            deadline: std::time::Instant::now() + std::time::Duration::from_secs(15),
        },
        Event::DisplayMap(Ok(trial)),
    ]);
    assert!(f.dashboard().layout_state == LayoutState::Previewing);
    assert_ne!(unsafe { IsWindowEnabled(f.dashboard().keep) }, 0);
    assert_eq!(unsafe { IsWindowEnabled(button) }, 0);
    let revert = f.dashboard().revert;
    f.click(revert);
    assert!(
        f.drain_commands()
            .iter()
            .any(|c| matches!(c, Command::RevertLayout))
    );
    f.events([
        Event::LayoutFinished(Ok(())),
        Event::DisplayMap(Ok(original.clone())),
    ]);
    // Complete the normal post-preview refresh with the original physical
    // mock inventory rather than mutating state or touching a real display.
    if !f.dashboard().refreshing {
        unsafe { SendMessageW(f.hwnd, WM_TIMER, DISPLAY_REFRESH_TIMER, 0) };
    }
    assert!(f.dashboard().refreshing);
    f.events([Event::DisplayMap(Ok(original)), Event::Monitors(monitors)]);
    assert!(f.dashboard().layout_state == LayoutState::Idle && f.dashboard().map_fresh);
    f.drain_commands();
}

// Independent fixture screens remain valid for all pre-existing native
// arrangement, responsive layout and profile regression tests.
fn independent_mock_topology(monitors: &[Monitor]) -> crate::topology_plan::TopologyInventory {
    use crate::topology_plan::{RouteId, TopologyDevice, TopologyInventory};
    let route = |id| RouteId {
        adapter_high: 0,
        adapter_low: 1,
        id,
    };
    let routes: Vec<_> = (0..monitors.len() as u32).map(route).collect();
    TopologyInventory {
        devices: monitors
            .iter()
            .enumerate()
            .map(|(i, monitor)| TopologyDevice {
                id: monitor.id.clone(),
                name: monitor.name.clone(),
                internal: i == 0,
                target: route(100 + i as u32),
                active_source: Some(route(i as u32)),
                possible_sources: routes.clone(),
            })
            .collect(),
    }
}

// Synthetic target IDs are distinct from source routes. The paused display
// can mirror source 2 but not source 1; selecting a duplicate source by
// index alone (or by DISPLAYn) would configure the wrong physical target.
fn mock_topology() -> crate::topology_plan::TopologyInventory {
    use crate::topology_plan::{RouteId, TopologyDevice, TopologyInventory};
    let route = |id| RouteId {
        adapter_high: 0,
        adapter_low: 1,
        id,
    };
    TopologyInventory {
        devices: vec![
            TopologyDevice {
                id: "mock-target-0".into(),
                name: "Built-in display".into(),
                internal: true,
                target: route(100),
                active_source: Some(route(1)),
                possible_sources: vec![route(1), route(2), route(3)],
            },
            TopologyDevice {
                id: "mock-target-1".into(),
                name: "Mock panel 1".into(),
                internal: false,
                target: route(101),
                active_source: Some(route(2)),
                possible_sources: vec![route(1), route(2), route(3)],
            },
            TopologyDevice {
                id: "mock-target-2".into(),
                name: "Paused mock panel".into(),
                internal: false,
                target: route(102),
                active_source: None,
                possible_sources: vec![route(2), route(3)],
            },
        ],
    }
}

// The native tray command must be off on a fresh fixture and must
// not send hardware work. The test-only startup store never touches HKCU.
fn verify_startup_preference(f: &Fixture) {
    use crate::startup::StartupState;
    assert_eq!(f.dashboard().startup_state(), Ok(StartupState::Off));
    f.drain_commands();
    unsafe { SendMessageW(f.hwnd, WM_COMMAND, TRAY_STARTUP_TOGGLE as usize, 0) };
    f.pump();
    assert_eq!(f.dashboard().startup_state(), Ok(StartupState::Current));
    assert!(f.dashboard().status_message.contains("startup: on"));
    unsafe { SendMessageW(f.hwnd, WM_COMMAND, TRAY_STARTUP_TOGGLE as usize, 0) };
    f.pump();
    assert_eq!(f.dashboard().startup_state(), Ok(StartupState::Off));
    assert!(f.dashboard().status_message.contains("startup: off"));
    assert!(f.drain_commands().is_empty());
    f.dashboard_mut().set_status("");
}

fn verify_topology_preview(f: &Fixture) {
    use crate::topology_plan::{TopologyAction, TopologyInventory};
    use std::time::{Duration, Instant};
    f.tab(Page::Displays);
    let (original_tiles, original_cards) = {
        let d = f.dashboard();
        (
            d.advanced.tiles.clone(),
            d.cards
                .iter()
                .map(|c| c.monitor.clone())
                .collect::<Vec<_>>(),
        )
    };
    let inventory = mock_topology();
    // Exercise the same freshness boundary as real refresh, including any
    // display-change invalidation left by the earlier primary-preview tests.
    let refresh = f.dashboard().refresh;
    f.click(refresh);
    assert!(f.dashboard().refreshing);
    f.drain_commands();
    let current_monitors = vec![monitor(0), monitor(1)];
    let current_tiles = tiles(&current_monitors);
    f.events([
        Event::Topology(Ok(inventory.clone())),
        Event::DisplayMap(Ok(current_tiles.clone())),
        Event::Monitors(current_monitors.clone()),
    ]);
    let (display, mode, source, preview, pc, external, extend_all) = {
        let d = f.dashboard();
        let a = &d.advanced;
        (
            a.topology_display,
            a.topology_mode,
            a.topology_source,
            a.topology_preview,
            a.topology_pc_only,
            a.topology_external_only,
            a.topology_extend_all,
        )
    };
    let enabled = |h| unsafe { IsWindowEnabled(h) } != 0;
    let click = |h| {
        f.dashboard_mut().reveal_focus(h);
        f.click(h);
    };
    let submit = |target: HWND, expected: &TopologyInventory, action: TopologyAction| {
        f.drain_commands();
        click(target);
        let commands = f.drain_commands();
        assert_eq!(
            commands
                .iter()
                .filter(|c| matches!(c,
                    Command::PreviewTopology { expected: actual, action: actual_action }
                        if actual == expected && actual_action == &action
                ))
                .count(),
            1,
            "topology preview lost selected physical identities: {action:?}"
        );
        assert!(!commands.iter().any(|c| matches!(c, Command::KeepLayout)));
        assert!(f.dashboard().layout_state == LayoutState::Applying);
        for button in [display, mode, source, preview, pc, external, extend_all] {
            assert!(!enabled(button), "topology control enabled during preview");
        }
        // Send a native command directly: the app must guard stale posted
        // messages as well as disabling the controls themselves.
        unsafe {
            SendMessageW(
                GetParent(extend_all),
                WM_COMMAND,
                GetDlgCtrlID(extend_all) as usize,
                extend_all as isize,
            );
        }
        f.pump();
        assert!(
            !f.drain_commands()
                .iter()
                .any(|c| matches!(c, Command::PreviewTopology { .. }))
        );
    };
    let pending = |result| {
        f.event(Event::TopologyPending {
            deadline: Instant::now() + Duration::from_secs(15),
            result,
        });
        assert!(f.dashboard().layout_state == LayoutState::Previewing);
        assert!(!f.dashboard().map_fresh);
        assert!(enabled(f.dashboard().revert));
    };
    let finish =
        |keep: bool, next: &TopologyInventory, logical_map: Result<Vec<DisplayTile>, String>| {
            let button = if keep {
                f.dashboard().keep
            } else {
                f.dashboard().revert
            };
            click(button);
            let commands = f.drain_commands();
            assert!(commands.iter().any(|c| if keep {
                matches!(c, Command::KeepLayout)
            } else {
                matches!(c, Command::RevertLayout)
            }));
            assert!(f.dashboard().layout_state == LayoutState::Finishing);
            f.events([
                Event::LayoutFinished(Ok(())),
                Event::DisplayMap(logical_map.clone()),
                Event::Topology(Ok(next.clone())),
            ]);
            if !f.dashboard().refreshing {
                unsafe { SendMessageW(f.hwnd, WM_TIMER, DISPLAY_REFRESH_TIMER, 0) };
            }
            assert!(f.dashboard().refreshing);
            f.events([
                Event::Topology(Ok(next.clone())),
                Event::DisplayMap(logical_map),
                Event::Monitors(
                    next.devices
                        .iter()
                        .enumerate()
                        .filter(|(_, d)| d.active_source.is_some())
                        .map(|(i, _)| monitor(i))
                        .collect(),
                ),
            ]);
            assert!(f.dashboard().layout_state == LayoutState::Idle);
            assert_eq!(f.dashboard().advanced.topology.as_ref(), Some(next));
            assert!(
                enabled(display),
                "topology selection did not recover after refresh"
            );
            f.drain_commands();
        };

    // Paused target offered alongside live targets, with deliberately no
    // automatic duplicate-source choice. Only compatible active route is shown.
    assert_eq!(unsafe { SendMessageW(display, CB_GETCOUNT, 0, 0) }, 3);
    f.choose(display, 2);
    assert!(full_control_text(f.dashboard().advanced.topology_note).contains("paused"));
    f.choose(mode, 1);
    assert_visible(source);
    assert_eq!(unsafe { SendMessageW(source, CB_GETCOUNT, 0, 0) }, 1);
    f.choose(source, 0);
    assert!(enabled(preview));
    submit(
        preview,
        &inventory,
        TopologyAction::Duplicate {
            target: "mock-target-2".into(),
            from: "mock-target-1".into(),
        },
    );
    let mut cloned = inventory.clone();
    cloned.devices[2].active_source = cloned.devices[1].active_source;
    pending(Ok(cloned.clone()));
    assert!(
        enabled(f.dashboard().keep),
        "verified clone preview cannot be kept without a logical map"
    );
    finish(true, &cloned, Err("Mock clone map unavailable".into()));
    // Arrangements/profiles/modes need independent physical routes, not the
    // stale map or a synthetic duplicate tile.
    for h in [
        f.dashboard().map_primary,
        f.dashboard().advanced.profile_save,
        f.dashboard().advanced.profile_restore,
        f.dashboard().advanced.mode_read,
    ] {
        assert!(
            !enabled(h),
            "non-independent topology allowed a layout operation"
        );
    }
    f.drain_commands();
    let stale_layout_buttons = {
        let d = f.dashboard();
        [
            d.advanced.profile_save,
            d.advanced.profile_restore,
            d.map_primary,
        ]
    };
    for button in stale_layout_buttons {
        unsafe {
            SendMessageW(
                GetParent(button),
                WM_COMMAND,
                GetDlgCtrlID(button) as usize,
                button as isize,
            );
        }
    }
    f.pump();
    assert!(
        !f.drain_commands().iter().any(|c| matches!(
            c,
            Command::SaveLayout { .. }
                | Command::RestoreLayout(_)
                | Command::RestoreLayoutSlot(_)
                | Command::MakePrimary { .. }
        )),
        "stale layout action escaped clone group guard"
    );
    // Clone member can return to independent Extend even when map unavailable.
    f.choose(display, 2);
    f.choose(mode, 0);
    submit(
        preview,
        &cloned,
        TopologyAction::Extend {
            target: "mock-target-2".into(),
        },
    );
    pending(Err("Mock topology readback failed".into()));
    assert!(
        !enabled(f.dashboard().keep),
        "unverified topology preview allowed Keep"
    );
    let keep = f.dashboard().keep;
    unsafe {
        SendMessageW(
            GetParent(keep),
            WM_COMMAND,
            GetDlgCtrlID(keep) as usize,
            keep as isize,
        );
    }
    f.pump();
    assert!(
        !f.drain_commands()
            .iter()
            .any(|c| matches!(c, Command::KeepLayout))
    );
    finish(false, &cloned, Err("Mock clone map unavailable".into()));
    assert!(
        f.dashboard()
            .status_message
            .contains("Mock topology readback failed"),
        "automatic topology/monitor refresh erased the verification failure"
    );

    // A confirmed Extend preview can be kept; now the previously paused
    // target has its own source, and all three logical tiles are independent.
    let projection = |prior: &TopologyInventory, action: &TopologyAction| {
        let plan = crate::topology_plan::plan(prior, action).expect("mock action must be legal");
        let mut next = prior.clone();
        for device in &mut next.devices {
            device.active_source = plan
                .active
                .iter()
                .find(|(id, _)| id == &device.id)
                .map(|(_, source)| *source);
        }
        next
    };
    let extend = TopologyAction::Extend {
        target: "mock-target-2".into(),
    };
    f.choose(display, 2);
    f.choose(mode, 0);
    submit(preview, &cloned, extend.clone());
    let extended = projection(&cloned, &extend);
    pending(Ok(extended.clone()));
    assert!(enabled(f.dashboard().keep));
    finish(
        true,
        &extended,
        Ok(tiles(&[monitor(0), monitor(1), monitor(2)])),
    );

    let pause = TopologyAction::Pause {
        target: "mock-target-2".into(),
    };
    {
        let d = f.dashboard();
        assert_eq!(
            d.topology_confirmation_target(&monitor(2).device_name, &extended, &pause)
                .map(|tile| tile.device_name.as_str()),
            Some(monitor(0).device_name.as_str()),
            "window on the paused route should prefer the surviving primary"
        );
        assert!(
            d.topology_confirmation_target(&monitor(0).device_name, &extended, &pause)
                .is_none(),
            "window already on a surviving route must not be moved unnecessarily"
        );
    }
    f.choose(display, 2);
    f.choose(mode, 2);
    submit(preview, &extended, pause.clone());
    let paused = projection(&extended, &pause);

    // Reproduce Windows minimizing the dashboard HWND while it removes
    // the selected display. No WM_SYSCOMMAND from a user, no real topology
    // change, and no explicit user action; only our own mock window.
    unsafe { ShowWindow(f.hwnd, SW_MINIMIZE) };
    f.pump();
    assert_ne!(unsafe { IsIconic(f.hwnd) }, 0);
    assert!(f.dashboard().layout_state == LayoutState::Applying);
    assert!(
        !f.drain_commands()
            .iter()
            .any(|c| matches!(c, Command::RevertLayout))
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    f.event(Event::TopologyPending {
        deadline,
        result: Ok(paused.clone()),
    });
    assert!(f.dashboard().layout_state == LayoutState::Previewing);
    assert_eq!(unsafe { IsIconic(f.hwnd) }, 0);
    assert_visible(f.hwnd);
    assert!(enabled(f.dashboard().keep));
    assert_eq!(
        f.dashboard().preview_started,
        Some(deadline),
        "recovery extended the safety deadline"
    );
    assert!(
        !f.drain_commands()
            .iter()
            .any(|c| matches!(c, Command::RevertLayout | Command::KeepLayout))
    );
    if let Some(dir) = std::env::var_os("KAJU_UI_SCREENSHOT_DIR") {
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).expect("pause preview screenshot directory");
        capture_client_bmp(f.hwnd, &dir.join("pause-recovered-confirmation.bmp"))
            .expect("capture recovered Pause confirmation");
    }
    finish(true, &paused, Ok(current_tiles.clone()));

    // An explicit user minimize must still cancel a preview immediately.
    // This exercises WM_SYSCOMMAND, distinct from driver WM_SIZE above.
    submit(extend_all, &paused, TopologyAction::ExtendAll);
    pending(Ok(projection(&paused, &TopologyAction::ExtendAll)));
    unsafe { SendMessageW(f.hwnd, WM_SYSCOMMAND, SC_MINIMIZE as usize, 0) };
    f.pump();
    assert!(f.dashboard().layout_state == LayoutState::Finishing);
    assert_eq!(
        f.drain_commands()
            .iter()
            .filter(|c| matches!(c, Command::RevertLayout))
            .count(),
        1,
        "explicit minimize must issue one rollback"
    );
    f.events([
        Event::LayoutFinished(Ok(())),
        Event::DisplayMap(Ok(current_tiles.clone())),
        Event::Topology(Ok(paused.clone())),
    ]);
    unsafe { SendMessageW(f.hwnd, SHOW_DASHBOARD, 0, 0) };
    f.pump();
    if !f.dashboard().refreshing {
        unsafe { SendMessageW(f.hwnd, WM_TIMER, DISPLAY_REFRESH_TIMER, 0) };
    }
    f.events([
        Event::Topology(Ok(paused.clone())),
        Event::DisplayMap(Ok(current_tiles.clone())),
        Event::Monitors(current_monitors.clone()),
    ]);
    assert!(
        f.dashboard()
            .status_message
            .contains("confirmation window was hidden or minimized")
    );
    f.drain_commands();

    for (button, action) in [
        (pc, TopologyAction::PcOnly),
        (external, TopologyAction::ExternalOnly),
        (extend_all, TopologyAction::ExtendAll),
    ] {
        let result = projection(&paused, &action);
        submit(button, &paused, action);
        pending(Ok(result));
        finish(false, &paused, Ok(current_tiles.clone()));
    }
    let mut single = inventory.clone();
    single.devices[1].active_source = None;
    f.events([
        Event::Topology(Ok(single)),
        Event::DisplayMap(Ok(tiles(&[monitor(0)]))),
        Event::Monitors(vec![monitor(0)]),
    ]);
    f.choose(display, 0);
    f.choose(mode, 2);
    assert!(!enabled(preview), "last active screen may not be paused");
    f.drain_commands();
    unsafe {
        SendMessageW(
            GetParent(preview),
            WM_COMMAND,
            GetDlgCtrlID(preview) as usize,
            preview as isize,
        );
    }
    f.pump();
    assert!(
        !f.drain_commands()
            .iter()
            .any(|c| matches!(c, Command::PreviewTopology { .. }))
    );

    // Restore original mock fixture; no hardware, preferences or hotkeys touched.
    f.events([
        Event::Topology(Ok(independent_mock_topology(&original_cards))),
        Event::DisplayMap(Ok(original_tiles)),
        Event::Monitors(original_cards),
    ]);
    f.drain_commands();
}

// A color preset may change both percentages and available hardware
// controls. Through the actual native event path, verify the targeted
// readback updates that card without rolling back unrelated slider writes.
fn verify_color_readback(f: &Fixture) {
    f.tab(Page::Monitors);
    let originals: Vec<_> = f
        .dashboard()
        .cards
        .iter()
        .map(|card| card.monitor.clone())
        .collect();
    let mut changed = originals[1].clone();
    let target = changed.id.clone();
    let other = originals[2].id.clone();
    let old_track = f.dashboard().cards[1].sliders[0].track;
    let other_track = f.dashboard().cards[2].sliders[0].track;
    {
        let mut d = f.dashboard_mut();
        let slider = &mut d.cards[2].sliders[0];
        slider.pending = Some((999, 61));
        unsafe { SendMessageW(other_track, TBM_SETPOS, 1, 61) };
        slider.show_value(61);
    }
    f.event(Event::SetResult {
        id: other,
        setting: Setting::Brightness,
        percent: 61,
        request: 999,
        result: Ok(61),
    });
    assert_eq!(track_value(other_track), 61);
    changed.brightness = Some(85);
    let send = |updated: Monitor| {
        f.dashboard_mut().advanced.ddc_busy = true;
        f.event(Event::DdcChanged {
            id: target.clone(),
            control: DdcControl::ColorPreset,
            result: Ok(crate::ddc_controls::Change {
                current: Some(5),
                message: "Color preset confirmed.".into(),
            }),
            readback: Some(Ok(updated)),
        });
    };
    send(changed.clone());
    {
        let d = f.dashboard();
        assert!(!d.advanced.ddc_busy);
        assert_eq!(
            d.cards[1].sliders[0].track, old_track,
            "unchanged capability churned HWND"
        );
        assert_eq!(track_value(old_track), 85);
        assert_eq!(
            track_value(other_track),
            61,
            "color mode readback reverted unrelated slider"
        );
    }
    changed.contrast = None;
    send(changed);
    {
        let d = f.dashboard();
        assert!(
            !d.cards[1]
                .sliders
                .iter()
                .any(|slider| slider.setting == Setting::Contrast),
            "color mode locked contrast but stale control remained available"
        );
        assert_eq!(d.cards[1].monitor.brightness, Some(85));
        assert_eq!(track_value(d.cards[2].sliders[0].track), 61);
        assert_eq!(d.cards.len(), originals.len());
    }
    f.events([
        Event::DisplayMap(Ok(tiles(&originals))),
        Event::Monitors(originals),
    ]);
    f.tab(Page::Displays);
}

// Design acceptance checks use actual HWND bounds and GDI font metrics.
// The native desktop target is 40 DIPs for buttons/edit rows and 48 for
// sliders; font checks use actual GDI metrics, not screenshot inference.
fn class_name(hwnd: HWND) -> String {
    let mut buffer = [0u16; 64];
    let count = unsafe { GetClassNameW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32) };
    String::from_utf16_lossy(&buffer[..count.max(0) as usize])
}

fn full_control_text(hwnd: HWND) -> String {
    unsafe {
        let mut text = vec![0u16; (GetWindowTextLengthW(hwnd).max(0) as usize) + 1];
        let len = GetWindowTextW(hwnd, text.as_mut_ptr(), text.len() as i32).max(0) as usize;
        String::from_utf16_lossy(&text[..len])
    }
}

fn logical_font_height(hwnd: HWND, dpi: u32) -> f64 {
    unsafe {
        let font = SendMessageW(hwnd, WM_GETFONT, 0, 0) as HFONT;
        assert!(
            !font.is_null(),
            "a text control has no assigned font: {}",
            full_control_text(hwnd)
        );
        let mut info = LOGFONTW::default();
        assert_ne!(
            GetObjectW(
                font.cast(),
                size_of::<LOGFONTW>() as i32,
                (&mut info as *mut LOGFONTW).cast()
            ),
            0
        );
        assert!(
            info.lfWeight >= FW_NORMAL as i32,
            "small text must not be thin"
        );
        f64::from(info.lfHeight.abs()) * 96.0 / f64::from(dpi.max(1))
    }
}

// Read the actual accessible name exposed by the native MSAA system, rather
// than equating a visible caption or an internal annotation string with it.
fn msaa_name(hwnd: HWND) -> String {
    msaa_assertion(hwnd, None)
}

fn msaa_assertion(hwnd: HWND, slider: Option<u8>) -> String {
    use std::mem::ManuallyDrop;
    use windows::Win32::System::Variant::{VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_I4};
    use windows::Win32::UI::Accessibility::{AccessibleObjectFromWindow, IAccessible};
    use windows::core::Interface;
    unsafe {
        let mut raw = null_mut();
        AccessibleObjectFromWindow(
            AccessibleHwnd(hwnd),
            OBJID_CLIENT as u32,
            &IAccessible::IID,
            &mut raw,
        )
        .expect("native accessible object missing");
        assert!(!raw.is_null());
        let object = IAccessible::from_raw(raw);
        let child = VARIANT {
            Anonymous: VARIANT_0 {
                Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                    vt: VT_I4,
                    Anonymous: VARIANT_0_0_0 {
                        lVal: CHILDID_SELF as i32,
                    },
                    ..Default::default()
                }),
            },
        };
        if let Some(expected) = slider {
            let role = object
                .get_accRole(&child)
                .expect("native accessible slider role missing");
            let role = &*role.Anonymous.Anonymous;
            assert_eq!(role.vt, VT_I4);
            // ROLE_SYSTEM_SLIDER = 0x33 (native MSAA contract).
            assert_eq!(role.Anonymous.lVal, 0x33);
            let state = object
                .get_accState(&child)
                .expect("native accessible slider state missing");
            let state = &*state.Anonymous.Anonymous;
            assert_eq!(state.vt, VT_I4);
            let state = state.Anonymous.lVal;
            if IsWindowEnabled(hwnd) == 0 {
                assert_ne!(
                    state & 0x1,
                    0,
                    "disabled slider missing STATE_SYSTEM_UNAVAILABLE"
                );
            } else if GetFocus() == hwnd {
                assert_ne!(
                    state & 0x4,
                    0,
                    "focused slider missing STATE_SYSTEM_FOCUSED"
                );
            }
            let value = object
                .get_accValue(&child)
                .expect("native accessible slider value missing")
                .to_string();
            let numeric = value.trim().trim_end_matches('%').trim().parse::<u8>();
            assert_eq!(numeric, Ok(expected), "wrong MSAA slider value: {value:?}");
        }
        object
            .get_accName(&child)
            .expect("native accessible name missing")
            .to_string()
    }
}

fn measured_button_width(hwnd: HWND, caption: &str) -> i32 {
    // Drawing ampersands as accelerator markers must not inflate the metric.
    let caption = caption
        .replace("&&", "\u{1}")
        .replace('&', "")
        .replace('\u{1}', "&");
    let chars: Vec<u16> = caption.encode_utf16().collect();
    unsafe {
        let dc = CreateCompatibleDC(null_mut());
        assert!(!dc.is_null());
        let font = SendMessageW(hwnd, WM_GETFONT, 0, 0) as HFONT;
        assert!(!font.is_null());
        let old = SelectObject(dc, font.cast());
        let mut size = windows_sys::Win32::Foundation::SIZE::default();
        let ok = GetTextExtentPoint32W(dc, chars.as_ptr(), chars.len() as i32, &mut size);
        SelectObject(dc, old);
        DeleteDC(dc);
        assert_ne!(ok, 0, "GDI text measurement failed");
        size.cx
    }
}

fn verify_wrapping_note(hwnd: HWND, dpi: u32) {
    if unsafe { IsWindowVisible(hwnd) } == 0 {
        return;
    }
    let caption = full_control_text(hwnd);
    if caption.trim().is_empty() {
        return;
    }
    let actual = client_rect(hwnd);
    let mut measured = RECT {
        right: actual.right,
        ..Default::default()
    };
    let chars: Vec<u16> = caption.encode_utf16().chain([0]).collect();
    unsafe {
        let dc = CreateCompatibleDC(null_mut());
        assert!(!dc.is_null());
        let font = SendMessageW(hwnd, WM_GETFONT, 0, 0) as HFONT;
        assert!(!font.is_null());
        let old = SelectObject(dc, font.cast());
        let result = DrawTextW(
            dc,
            chars.as_ptr(),
            -1,
            &mut measured,
            DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX,
        );
        SelectObject(dc, old);
        DeleteDC(dc);
        assert!(result > 0, "could not measure wrapped note: {caption:?}");
    }
    let allowance = ((2 * dpi + 95) / 96) as i32;
    assert!(
        measured.bottom <= actual.bottom + allowance && measured.right <= actual.right + allowance,
        "wrapped note does not fit: {caption:?} needs {}×{}, has {}×{} @ {dpi} DPI",
        measured.right,
        measured.bottom,
        actual.right,
        actual.bottom
    );
}

// Only direct native controls are considered. A native ComboBox has nested
// edit/list HWNDs which are deliberately not counted as overlapping siblings.
unsafe extern "system" fn collect_interactive(hwnd: HWND, data: LPARAM) -> i32 {
    unsafe {
        let items = &mut *(data as *mut Vec<HWND>);
        if IsWindowVisible(hwnd) != 0 && GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_TABSTOP != 0 {
            items.push(hwnd);
        }
    }
    1
}

fn interactive_direct_children(parent: HWND) -> Vec<HWND> {
    let mut items = Vec::new();
    unsafe {
        EnumChildWindows(
            parent,
            Some(collect_interactive),
            (&mut items as *mut Vec<HWND>) as LPARAM,
        );
        items.retain(|&hwnd| GetParent(hwnd) == parent);
    }
    items
}

fn assert_no_overlap(rects: &[(HWND, (i32, i32, i32, i32))]) {
    for (i, (hwnd, a)) in rects.iter().enumerate() {
        for (other, b) in &rects[i + 1..] {
            assert!(
                a.2 <= b.0 || b.2 <= a.0 || a.3 <= b.1 || b.3 <= a.1,
                "interactive controls overlap: {:?} {} {a:?}, {:?} {} {b:?}",
                hwnd,
                full_control_text(*hwnd),
                other,
                full_control_text(*other),
            );
        }
    }
}

fn verify_fields(d: &Dashboard, dpi: u32) {
    let a = &d.advanced;
    for field in [
        a.profile_name_label,
        a.profile_choice_label,
        a.hotkey_action_label,
        a.hotkey_chord_label,
        a.mode_display_label,
        a.mode_pick_label,
        a.preset_name_label,
        a.preset_pick_label,
        a.ddc_display_label,
        a.ddc_input_label,
        a.ddc_color_label,
        a.topology_display_label,
        a.topology_mode_label,
        a.topology_source_label,
    ] {
        verify_wrapping_note(field, dpi);
    }
    for card in &d.cards {
        if let Some(details) = card.details {
            verify_wrapping_note(details, dpi);
        }
        for slider in &card.sliders {
            verify_wrapping_note(slider.label, dpi);
            verify_wrapping_note(slider.value, dpi);
            if unsafe { IsWindowVisible(slider.track) } != 0 {
                assert_eq!(
                    full_control_text(slider.value),
                    format!("{}%", track_value(slider.track))
                );
            }
        }
    }
    if d.advanced.page == Page::Devices {
        // Essential opt-in stays above explanatory and diagnostic material,
        // including at a narrow viewport or large independent text scale.
        assert!(
            screen_rect(d.devices.taskbar_toggle).bottom
                <= screen_rect(d.devices.native_diagnostic).top,
            "battery opt-in must precede diagnostic detail"
        );
    }
    for field in [
        d.devices.summary,
        d.devices.last_checked,
        d.devices.note,
        d.devices.selection_status,
        d.devices.widget_status,
        d.devices.native_diagnostic,
        d.devices.battery_diagnostic,
        d.devices.window_diagnostic,
    ] {
        verify_wrapping_note(field, dpi);
    }
    for card in &d.devices.cards {
        verify_wrapping_note(card.detail, dpi);
        verify_wrapping_note(card.battery, dpi);
        if unsafe { IsWindowVisible(card.frame) } != 0 {
            let frame = relative_rect(card.frame, d.content);
            let mut rows = Vec::new();
            for handle in [
                Some(card.detail),
                Some(card.battery),
                card.bar,
                Some(card.taskbar_toggle),
            ]
            .into_iter()
            .flatten()
            {
                let r = relative_rect(handle, d.content);
                rows.push((handle, r));
                assert!(
                    r.0 >= frame.0 && r.1 >= frame.1 && r.2 <= frame.2 && r.3 <= frame.3,
                    "peripheral card label, progress or selection outside its frame: {r:?} vs {frame:?}"
                );
            }
            assert_no_overlap(&rows);
            assert_visible(card.taskbar_toggle);
            assert!(
                msaa_name(card.taskbar_toggle)
                    .to_lowercase()
                    .contains("taskbar")
            );
        }
    }
}

fn verify_visible_controls(parent: HWND, dpi: u32) -> usize {
    let inner = client_rect(parent);
    let mut rects = Vec::new();
    for hwnd in interactive_direct_children(parent) {
        let r = relative_rect(hwnd, parent);
        let class = class_name(hwnd);
        let nominal = match class.to_ascii_lowercase().as_str() {
            "button" | "edit" | "combobox" => 40,
            "msctls_trackbar32" => 48,
            _ => 20, // Map is sized to the actual clipped viewport.
        };
        // Native collapsed ComboBox bounds omit a few border pixels.
        let edge = if class.eq_ignore_ascii_case("ComboBox") {
            4
        } else {
            1
        };
        let minimum = (((nominal - edge) * dpi + 95) / 96) as i32;
        assert!(
            r.0 >= 0 && r.1 >= 0 && r.2 <= inner.right && r.3 <= inner.bottom,
            "native interactive control is outside its own layout surface: {} ({}) {r:?} inside {}x{} @ {dpi} DPI",
            full_control_text(hwnd),
            class_name(hwnd),
            inner.right,
            inner.bottom,
        );
        assert!(
            r.2 - r.0 >= minimum && r.3 - r.1 >= minimum,
            "interactive hit area smaller than {nominal} logical px (native border tolerance) @ {dpi} DPI: {} ({}) {r:?}",
            full_control_text(hwnd),
            class_name(hwnd)
        );
        if class.eq_ignore_ascii_case("Button") {
            let caption = full_control_text(hwnd);
            assert!(!caption.trim().is_empty(), "button has no text label");
            let measured = measured_button_width(hwnd, &caption);
            // The owner-drawn button draws into an 8 DIP inset on both
            // edges; merely fitting the underlying HWND is insufficient.
            let padding = ((16 * dpi + 95) / 96) as i32;
            assert!(
                measured + padding <= r.2 - r.0,
                "button caption is clipped: {caption:?}, measured {measured}, available {}",
                r.2 - r.0
            );
            assert!(
                logical_font_height(hwnd, dpi) >= 13.0,
                "caption font below legibility floor: {caption}"
            );
        }
        rects.push((hwnd, r));
    }
    assert_no_overlap(&rects);
    rects.len()
}

// Pointer-free DPI proxy exercises the production WM_DPICHANGED path while
// leaving the host's actual display settings completely untouched.
fn dpi_proxy(f: &Fixture, dpi: u32, client_w: i32, client_h: i32) {
    let suggested = RECT {
        left: 20,
        top: 20,
        right: 20 + client_w,
        bottom: 20 + client_h,
    };
    unsafe {
        SendMessageW(
            f.hwnd,
            WM_DPICHANGED,
            dpi as usize | ((dpi as usize) << 16),
            (&suggested as *const RECT) as isize,
        );
    }
    f.pump();
    assert_eq!(f.dashboard().dpi, dpi);
    f.resize_client(client_w, client_h);
}

fn verify_monitor_grid(d: &Dashboard, paired: bool) {
    assert!(d.cards.len() >= 2, "grid fixture needs two monitors");
    let first = relative_rect(d.cards[0].frame, d.content);
    let second = relative_rect(d.cards[1].frame, d.content);
    if paired {
        assert!(
            first.2 < second.0 && first.1 == second.1 && first.3 == second.3,
            "wide two-up monitor cards are not aligned: {first:?}, {second:?}"
        );
        assert!(
            (first.2 - first.0 - (second.2 - second.0)).abs() <= 1,
            "wide grid cells have unequal widths"
        );
    } else {
        assert!(
            first.0 == second.0 && first.2 == second.2 && first.3 < second.1,
            "compact or large-text monitor cards must stack: {first:?}, {second:?}"
        );
    }
    let frames: Vec<_> = d
        .cards
        .iter()
        .map(|c| (c.frame, relative_rect(c.frame, d.content)))
        .collect();
    assert_no_overlap(&frames);
    if paired && frames.len() % 2 == 1 {
        let last = frames.last().unwrap().1;
        assert_eq!(last.0, first.0);
        assert_eq!(last.2, second.2, "unpaired final card must use full width");
    }
}

fn mock_peripherals() -> crate::peripherals::PeripheralSnapshot {
    use crate::peripherals::{
        BatterySource, ConnectionStatus, DeviceCategory, PeripheralDevice, PeripheralSnapshot,
        Transport,
    };
    let device = |id: &str, name: &str, category, transport, connection, battery: Option<u8>| {
        PeripheralDevice {
            id: format!("mock-peripheral-{id}"),
            container_id: None,
            name: name.to_owned(),
            category,
            transport,
            connection,
            battery,
            voltage_mv: None,
            source: if battery.is_some() {
                BatterySource::WindowsDeviceProperty
            } else {
                BatterySource::Unknown
            },
            charging: None,
        }
    };
    PeripheralSnapshot::ready(vec![
        device(
            "mouse",
            "Mock mouse",
            DeviceCategory::Mouse,
            Transport::Bluetooth,
            ConnectionStatus::Connected,
            Some(12),
        ),
        device(
            "keyboard",
            "Mock keyboard",
            DeviceCategory::Keyboard,
            Transport::Wireless,
            ConnectionStatus::Connected,
            Some(74),
        ),
        device(
            "headset",
            "Mock wireless headset with a long descriptive product name",
            DeviceCategory::Headset,
            Transport::Bluetooth,
            ConnectionStatus::Connected,
            None,
        ),
        // An outdated PnP value must never be advertised as current.
        device(
            "controller",
            "Mock disconnected controller",
            DeviceCategory::Controller,
            Transport::Bluetooth,
            ConnectionStatus::Disconnected,
            Some(3),
        ),
        device(
            "paired",
            "Mock paired controller",
            DeviceCategory::Controller,
            Transport::Bluetooth,
            ConnectionStatus::Paired,
            None,
        ),
        device(
            "unknown",
            "Mock other peripheral",
            DeviceCategory::Other,
            Transport::Unknown,
            ConnectionStatus::Unknown,
            None,
        ),
    ])
}

fn pending_peripheral_read(f: &Fixture) -> u64 {
    let commands = f.drain_commands();
    let reads: Vec<_> = commands
        .iter()
        .filter_map(|c| match c {
            Command::ReadPeripherals { generation } => Some(*generation),
            _ => None,
        })
        .collect();
    assert_eq!(
        reads.len(),
        1,
        "expected exactly one peripheral request; observed {reads:?}"
    );
    assert_eq!(f.dashboard().devices.pending, Some(reads[0]));
    reads[0]
}

fn refresh_mock_peripheral_read(f: &Fixture) -> u64 {
    f.drain_commands();
    let refresh = f.dashboard().devices.refresh;
    f.click(refresh);
    pending_peripheral_read(f)
}

fn publish_mock_peripherals(f: &Fixture) {
    // An entering Devices page might reuse a pending scan or a fresh cache.
    // Respond to the real generation, never mutate the dashboard snapshot.
    let pending = f.dashboard().devices.pending;
    if let Some(generation) = pending {
        f.event(Event::Peripherals {
            generation,
            result: Ok(mock_peripherals()),
        });
    }
}

fn device_text(d: &Dashboard) -> String {
    d.devices
        .handles()
        .map(full_control_text)
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn mock_batteryhub_peripherals() -> crate::peripherals::PeripheralSnapshot {
    use crate::peripherals::{
        BatterySource, ConnectionStatus, DeviceCategory, PeripheralDevice, PeripheralSnapshot,
        Transport,
    };
    PeripheralSnapshot::ready(vec![
        PeripheralDevice {
            id: "batteryhub:mock-live-keyboard".into(),
            container_id: None,
            name: "Mock receiver keyboard".into(),
            category: DeviceCategory::Keyboard,
            transport: Transport::Wireless,
            connection: ConnectionStatus::Connected,
            battery: Some(85),
            voltage_mv: None,
            source: BatterySource::BatteryHubSnapshot,
            charging: None,
        },
        PeripheralDevice {
            id: "batteryhub:mock-asleep-mouse".into(),
            container_id: None,
            name: "Mock asleep mouse".into(),
            category: DeviceCategory::Mouse,
            transport: Transport::Wireless,
            connection: ConnectionStatus::Connected,
            // Deliberately hostile stale cached value: it must normalize away
            // before reaching the current readback or lowest battery icon.
            battery: Some(3),
            voltage_mv: None,
            source: BatterySource::BatteryHubLastKnown,
            charging: Some(true),
        },
        PeripheralDevice {
            id: "mock-windows-headset".into(),
            container_id: None,
            name: "Mock Windows headset".into(),
            category: DeviceCategory::Headset,
            transport: Transport::Bluetooth,
            connection: ConnectionStatus::Connected,
            battery: Some(92),
            voltage_mv: None,
            source: BatterySource::WindowsDeviceProperty,
            charging: None,
        },
    ])
}

fn verify_batteryhub_page(f: &Fixture) {
    use crate::peripherals::{BatterySource, ConnectionStatus, PeripheralSnapshot, ScanState};
    f.tab(Page::Displays);
    f.drain_commands();
    f.tab(Page::Devices);
    let generation = pending_peripheral_read(f);
    let snapshot = mock_batteryhub_peripherals();
    assert_eq!(
        snapshot.lowest_connected().and_then(|d| d.battery),
        Some(85),
        "last-known receiver percentage contaminated current minimum"
    );
    assert!(!snapshot.tooltip().contains("3%"));
    assert!(snapshot.tooltip().contains("85%"));
    let asleep = snapshot
        .devices
        .iter()
        .find(|d| d.source == BatterySource::BatteryHubLastKnown)
        .expect("last-known provider row retained");
    assert_eq!(asleep.battery, None);
    assert_eq!(asleep.charging, None);
    assert_ne!(asleep.connection, ConnectionStatus::Connected);
    f.event(Event::Peripherals {
        generation,
        result: Ok(snapshot.clone()),
    });
    {
        let d = f.dashboard();
        assert_eq!(d.devices.snapshot, snapshot);
        assert!(full_control_text(d.devices.summary).contains("85%"));
        assert_eq!(d.devices.cards.len(), snapshot.devices.len());
        for (card, device) in d.devices.cards.iter().zip(&snapshot.devices) {
            let detail = full_control_text(card.detail).to_lowercase();
            let battery = full_control_text(card.battery);
            assert!(
                detail.contains(&device.source.label().to_lowercase()),
                "source provenance missing from mock receiver card: {detail}"
            );
            match device.source {
                BatterySource::BatteryHubSnapshot => {
                    assert!(battery.contains("85%"));
                    assert!(msaa_name(card.battery).contains("85%"));
                    assert!(card.bar.is_some());
                }
                BatterySource::BatteryHubLastKnown => {
                    assert!(battery.to_lowercase().contains("last known"));
                    assert!(battery.to_lowercase().contains("out of date"));
                    assert!(!battery.contains('%'));
                    assert!(!battery.to_lowercase().contains("charging"));
                    assert!(card.bar.is_none());
                    assert!(!msaa_name(card.battery).contains('%'));
                }
                BatterySource::WindowsDeviceProperty => {
                    assert!(battery.contains("92%"));
                    assert!(card.bar.is_some());
                }
                _ => panic!("mock fixture has wrong provenance"),
            }
        }
        verify_fields(&d, d.dpi);
    }
    // A deadline-only renewal does not re-create cards. A freshness-only
    // timer then expires a stalled scan without submitting more device I/O.
    use std::time::{Duration, Instant};
    let battery = f.dashboard().devices.cards[0].battery;
    let generation = refresh_mock_peripheral_read(f);
    let renewed = snapshot
        .clone()
        .with_source_deadline(Instant::now() + Duration::from_secs(45));
    f.event(Event::Peripherals {
        generation,
        result: Ok(renewed.clone()),
    });
    assert_eq!(f.dashboard().devices.snapshot, renewed);
    assert_eq!(f.dashboard().devices.cards[0].battery, battery);
    let pending = refresh_mock_peripheral_read(f);
    f.dashboard_mut().devices.snapshot.source_deadline = Some(Instant::now());
    unsafe {
        SendMessageW(f.hwnd, WM_TIMER, PERIPHERAL_FRESHNESS_TIMER, 0);
    }
    f.pump();
    assert_eq!(f.dashboard().devices.pending, Some(pending));
    assert!(
        f.drain_commands()
            .iter()
            .all(|command| !matches!(command, Command::ReadPeripherals { .. }))
    );
    {
        let d = f.dashboard();
        assert!(d.devices.cards.iter().all(|card| card.bar.is_none()));
        for (card, device) in d.devices.cards.iter().zip(&d.devices.snapshot.devices) {
            if device.source.is_batteryhub() {
                let caption = full_control_text(card.battery);
                assert!(caption.contains("Out of date"));
                assert!(!caption.contains('%'));
            }
        }
        verify_fields(&d, d.dpi);
    }
    f.event(Event::Peripherals {
        generation: pending,
        result: Ok(snapshot.clone()),
    });
    let generation = refresh_mock_peripheral_read(f);
    f.event(Event::Peripherals {
        generation,
        result: Err("Mock local provider became unavailable".into()),
    });
    let stale =
        PeripheralSnapshot::failed(Some(&snapshot), "Mock local provider became unavailable");
    {
        let d = f.dashboard();
        assert_eq!(d.devices.snapshot, stale);
        assert!(matches!(d.devices.snapshot.state, ScanState::Stale(_)));
        assert!(d.devices.snapshot.lowest_connected().is_none());
        assert!(!d.devices.snapshot.tooltip().contains('%'));
        assert!(d.devices.cards.iter().all(|c| c.bar.is_none()));
        for (card, device) in d.devices.cards.iter().zip(&d.devices.snapshot.devices) {
            let battery = full_control_text(card.battery);
            if matches!(
                device.source,
                BatterySource::BatteryHubSnapshot | BatterySource::BatteryHubLastKnown
            ) {
                assert!(
                    !battery.contains('%'),
                    "expired provider report presented as numerical battery: {battery}"
                );
                assert!(battery.to_lowercase().contains("out of date"));
            }
        }
        verify_fields(&d, d.dpi);
    }
    f.tab(Page::Displays);
    f.drain_commands();
}

fn mock_logitech_peripherals(
    current: Option<u8>,
    native: Option<u8>,
) -> crate::peripherals::PeripheralSnapshot {
    use crate::peripherals::{
        BatterySource, ConnectionStatus, DeviceCategory, PeripheralDevice, PeripheralSnapshot,
        Transport,
    };
    let metadata = PeripheralDevice {
        id: "mock-hidpp-mouse-native".into(),
        container_id: Some("mock-logitech-physical-a".into()),
        name: "Mock Logitech G mouse".into(),
        category: DeviceCategory::Mouse,
        transport: Transport::Wireless,
        connection: ConnectionStatus::Connected,
        battery: native,
        voltage_mv: None,
        source: if native.is_some() {
            BatterySource::WindowsDeviceProperty
        } else {
            BatterySource::Unknown
        },
        charging: None,
    };
    let mut rows = vec![
        metadata.clone(),
        PeripheralDevice {
            id: "mock-hidpp-mouse-second-physical".into(),
            container_id: Some("mock-logitech-physical-b".into()),
            battery: None,
            source: BatterySource::Unknown,
            ..metadata.clone()
        },
    ];
    if let Some(level) = current {
        rows.push(PeripheralDevice {
            id: "mock-hidpp-mouse-direct".into(),
            battery: Some(level),
            source: BatterySource::LogitechHidpp,
            ..metadata
        });
    }
    PeripheralSnapshot::ready(rows)
}

fn verify_logitech_page(f: &Fixture) {
    use crate::peripherals::{BatterySource, PeripheralSnapshot, ScanState};
    f.tab(Page::Displays);
    f.drain_commands();
    f.tab(Page::Devices);
    let generation = pending_peripheral_read(f);
    // Conflicting *current* OS reading is deliberately lower; exact verified
    // direct report must win, while a different physical same-name device
    // stays its own row, never merged by presentation text.
    let ready = mock_logitech_peripherals(Some(76), Some(12));
    assert_eq!(ready.devices.len(), 2);
    assert_eq!(ready.lowest_connected().and_then(|d| d.battery), Some(76));
    let direct = ready
        .devices
        .iter()
        .find(|d| d.source == BatterySource::LogitechHidpp)
        .expect("direct HID++ source was lost during normalization");
    let physical_id = direct.identity();
    assert_eq!(direct.battery, Some(76));
    f.event(Event::Peripherals {
        generation,
        result: Ok(ready.clone()),
    });
    {
        let d = f.dashboard();
        assert_eq!(d.devices.snapshot, ready);
        assert_eq!(d.devices.cards.len(), 2);
        let (card, _) = d
            .devices
            .cards
            .iter()
            .zip(&d.devices.snapshot.devices)
            .find(|(_, device)| device.identity() == physical_id)
            .unwrap();
        assert!(full_control_text(card.detail).contains("Logitech HID++"));
        assert!(full_control_text(card.battery).contains("76%"));
        assert!(msaa_name(card.battery).contains("76%"));
        assert!(card.bar.is_some());
        verify_fields(&d, d.dpi);
    }
    // Real native controls must disclose the voltage origin of a G903
    // estimate and its marker, not quietly render it as an exact report.
    let generation = refresh_mock_peripheral_read(f);
    let mut g903 = direct.clone();
    g903.name = "Mock G903 LIGHTSPEED HERO".into();
    g903.source = BatterySource::LogitechVoltageEstimate;
    g903.battery = Some(50);
    let estimated = PeripheralSnapshot::ready(vec![g903]);
    f.event(Event::Peripherals {
        generation,
        result: Ok(estimated.clone()),
    });
    {
        let d = f.dashboard();
        let card = &d.devices.cards[0];
        assert!(full_control_text(card.detail).contains("Logitech voltage estimate"));
        assert!(full_control_text(card.battery).contains("~50% battery (estimated)"));
        assert!(msaa_name(card.battery).contains("estimated"));
        assert!(card.bar.is_some());
        verify_fields(&d, d.dpi);
    }
    let generation = refresh_mock_peripheral_read(f);
    f.event(Event::Peripherals {
        generation,
        result: Err("Mock G903 asleep".into()),
    });
    {
        let d = f.dashboard();
        let card = &d.devices.cards[0];
        assert!(full_control_text(card.battery).contains("Out of date"));
        assert!(!full_control_text(card.battery).contains('%'));
        assert!(card.bar.is_none());
    }
    let generation = refresh_mock_peripheral_read(f);
    let unknown = mock_logitech_peripherals(None, None);
    assert_eq!(unknown.devices.len(), 2);
    assert!(unknown.lowest_connected().is_none());
    assert!(unknown.devices.iter().any(|d| d.identity() == physical_id));
    f.event(Event::Peripherals {
        generation,
        result: Ok(unknown.clone()),
    });
    {
        let d = f.dashboard();
        assert_eq!(d.devices.snapshot, unknown);
        assert!(
            d.devices
                .cards
                .iter()
                .all(|c| c.bar.is_none() && !full_control_text(c.battery).contains('%'))
        );
        assert!(!d.devices.snapshot.tooltip().contains('%'));
    }
    // A fresh Windows readback remains a legitimate fallback, not old HID++.
    let generation = refresh_mock_peripheral_read(f);
    let fallback = mock_logitech_peripherals(None, Some(64));
    assert_eq!(fallback.devices.len(), 2);
    assert_eq!(
        fallback.lowest_connected().and_then(|d| d.battery),
        Some(64)
    );
    f.event(Event::Peripherals {
        generation,
        result: Ok(fallback.clone()),
    });
    {
        let d = f.dashboard();
        let (card, device) = d
            .devices
            .cards
            .iter()
            .zip(&d.devices.snapshot.devices)
            .find(|(_, device)| device.identity() == physical_id)
            .unwrap();
        assert_eq!(device.source, BatterySource::WindowsDeviceProperty);
        assert!(full_control_text(card.detail).contains("Windows device property"));
        assert!(full_control_text(card.battery).contains("64%"));
        assert!(card.bar.is_some());
    }
    let generation = refresh_mock_peripheral_read(f);
    f.event(Event::Peripherals {
        generation,
        result: Ok(ready.clone()),
    });
    let generation = refresh_mock_peripheral_read(f);
    f.event(Event::Peripherals {
        generation,
        result: Err("Mock receiver timed out".into()),
    });
    {
        let d = f.dashboard();
        assert!(matches!(d.devices.snapshot.state, ScanState::Stale(_)));
        assert_eq!(
            d.devices.snapshot,
            PeripheralSnapshot::failed(Some(&ready), "Mock receiver timed out")
        );
        assert!(d.devices.snapshot.lowest_connected().is_none());
        assert!(!d.devices.snapshot.tooltip().contains('%'));
        let card = d
            .devices
            .cards
            .iter()
            .zip(&d.devices.snapshot.devices)
            .find(|(_, device)| device.identity() == physical_id)
            .unwrap()
            .0;
        assert!(
            full_control_text(card.battery)
                .to_lowercase()
                .contains("out of date")
        );
        assert!(card.bar.is_none());
        verify_fields(&d, d.dpi);
    }
    f.tab(Page::Displays);
    f.drain_commands();
}

fn mock_taskbar_devices() -> crate::peripherals::PeripheralSnapshot {
    use crate::peripherals::{
        BatterySource, ConnectionStatus, DeviceCategory, PeripheralDevice, PeripheralSnapshot,
        Transport,
    };
    let device = |id: &str, name: &str, category, battery: Option<u8>| PeripheralDevice {
        id: format!("mock-taskbar-{id}"),
        container_id: None,
        name: name.into(),
        category,
        transport: Transport::Bluetooth,
        connection: ConnectionStatus::Connected,
        battery,
        voltage_mv: None,
        source: if battery.is_some() {
            BatterySource::WindowsDeviceProperty
        } else {
            BatterySource::Unknown
        },
        charging: None,
    };
    PeripheralSnapshot::ready(vec![
        device(
            "mouse",
            "Mock wireless device",
            DeviceCategory::Mouse,
            Some(64),
        ),
        device(
            "keyboard",
            "Mock keyboard",
            DeviceCategory::Keyboard,
            Some(85),
        ),
        device(
            "headset",
            "Mock wireless device",
            DeviceCategory::Headset,
            Some(42),
        ),
        device(
            "controller",
            "Mock controller",
            DeviceCategory::Controller,
            None,
        ),
    ])
}

fn chosen_keys(selection: &crate::taskbar_selection::Selection) -> Vec<String> {
    use crate::taskbar_selection::Selection;
    match selection {
        Selection::Auto => panic!("expected explicit custom picks, not Auto"),
        Selection::Custom(picks) => picks.iter().map(|d| d.key.clone()).collect(),
    }
}

fn click_device_pick(f: &Fixture, key: &str, expected_selected: bool) {
    let (button, name) = {
        let d = f.dashboard();
        let card = d
            .devices
            .cards
            .iter()
            .find(|c| c.identity == key)
            .expect("native pick row missing");
        let dev = d
            .devices
            .snapshot
            .devices
            .iter()
            .find(|x| x.identity() == key)
            .unwrap();
        (card.taskbar_toggle, dev.name.clone())
    };
    assert_eq!(
        full_control_text(button),
        if expected_selected {
            "Hide device"
        } else {
            "Show device"
        }
    );
    assert!(
        msaa_name(button).contains(&name),
        "row toggle lost actual device name"
    );
    assert!(msaa_name(button).to_lowercase().contains("taskbar"));
    f.dashboard_mut().reveal_focus(button);
    unsafe {
        SetActiveWindow(f.hwnd);
        SetFocus(button);
    }
    f.pump();
    let view = f.dashboard().view;
    let r = relative_rect(button, view);
    assert!(
        r.1 >= 0 && r.3 <= client_rect(view).bottom,
        "device pick keyboard reveal failed: {r:?}"
    );
    assert_eq!(unsafe { GetFocus() }, button);
    f.click(button);
}

fn verify_native_device_selection(f: &Fixture) {
    use crate::peripherals::{DeviceCategory, PeripheralSnapshot};
    use crate::taskbar_selection::Selection;
    let old_dpi = f.dashboard().dpi;
    let old = client_rect(f.hwnd);
    dpi_proxy(f, 96, 480, 440);
    f.tab(Page::Displays);
    f.drain_commands();
    f.tab(Page::Devices);
    let generation = pending_peripheral_read(f);
    let snapshot = mock_taskbar_devices();
    let key = |category| {
        snapshot
            .devices
            .iter()
            .find(|d| d.category == category)
            .unwrap()
            .identity()
    };
    let mouse = key(DeviceCategory::Mouse);
    let keyboard = key(DeviceCategory::Keyboard);
    let headset = key(DeviceCategory::Headset);
    let controller = key(DeviceCategory::Controller);
    f.event(Event::Peripherals {
        generation,
        result: Ok(snapshot.clone()),
    });
    {
        let d = f.dashboard();
        assert_eq!(d.devices.selection, Selection::Auto);
        assert!(
            d.selection_store.is_none()
                && d.battery_preference.is_none()
                && d.taskbar_widget.is_none(),
            "mock native selection fixture accessed production preferences/widget"
        );
        assert!(!d.mock_battery_enabled);
        assert!(full_control_text(d.devices.selection_status).contains("Auto pick"));
        assert_eq!(unsafe { IsWindowEnabled(d.devices.selection_auto) }, 0);
        assert_eq!(
            d.devices.selection.entries(&snapshot, true)[0].percent,
            Some(42)
        );
        verify_fields(&d, 96);
    }
    // Adding a new item in Auto retains the previously visible lowest
    // device. The two identical friendly names are different exact IDs.
    click_device_pick(f, &mouse, false);
    assert_eq!(
        chosen_keys(&f.dashboard().devices.selection),
        vec![headset.clone(), mouse.clone()]
    );
    click_device_pick(f, &headset, true);
    assert_eq!(
        chosen_keys(&f.dashboard().devices.selection),
        vec![mouse.clone()]
    );
    click_device_pick(f, &keyboard, false);
    click_device_pick(f, &controller, false);
    let chosen = f.dashboard().devices.selection.clone();
    assert_eq!(
        chosen_keys(&chosen),
        vec![mouse.clone(), keyboard.clone(), controller.clone()]
    );
    assert!(full_control_text(f.dashboard().devices.selection_status).contains("3 picks saved"));
    let toggle = f.dashboard().devices.taskbar_toggle;
    assert_eq!(full_control_text(toggle), "Show battery");
    assert!(msaa_name(toggle).to_lowercase().contains("taskbar"));
    f.click(toggle);
    assert!(f.dashboard().mock_battery_enabled);
    assert_eq!(full_control_text(toggle), "Hide battery");
    let retry = f.dashboard().devices.retry_strip;
    let settings = f.dashboard().devices.tray_settings;
    assert!(msaa_name(retry).to_lowercase().contains("retry"));
    assert!(msaa_name(settings).to_lowercase().contains("taskbar"));
    f.drain_commands();
    f.click(retry);
    assert!(f.dashboard().status_message.contains("safe taskbar strip"));
    assert!(
        f.drain_commands()
            .iter()
            .all(|c| !matches!(c, Command::ReadPeripherals { .. }))
    );
    f.click(settings);
    assert!(
        f.dashboard()
            .status_message
            .contains("Other system tray icons")
    );
    assert!(
        f.dashboard().taskbar_widget.is_none(),
        "mock toggle constructed a real widget"
    );
    assert_eq!(f.dashboard().devices.selection, chosen);
    f.click(toggle);
    assert!(!f.dashboard().mock_battery_enabled);
    assert_eq!(f.dashboard().devices.selection, chosen);
    let float = f.dashboard().devices.floating_toggle;
    assert_eq!(full_control_text(float), "Float: Off");
    f.click(float);
    assert!(f.dashboard().mock_floating_enabled);
    assert!(!f.dashboard().mock_battery_enabled);
    assert_eq!(f.dashboard().devices.selection, chosen);
    assert_eq!(full_control_text(float), "Float: On");
    f.click(float);
    assert!(!f.dashboard().mock_floating_enabled);

    // Reject a queued command with an unrelated or null HWND; the actual
    // row identity is routed by the current native control, not caption.
    unsafe {
        let unrelated = f.dashboard().devices.selection_auto;
        let canvas = f.dashboard().content;
        SendMessageW(
            canvas,
            WM_COMMAND,
            DEVICE_TASKBAR_TOGGLE as usize,
            unrelated as isize,
        );
        SendMessageW(canvas, WM_COMMAND, DEVICE_TASKBAR_TOGGLE as usize, 0);
    }
    f.pump();
    assert_eq!(f.dashboard().devices.selection, chosen);

    let generation = refresh_mock_peripheral_read(f);
    let mut rediscovered = snapshot.devices.clone();
    rediscovered.retain(|d| d.identity() != keyboard);
    let renamed = rediscovered
        .iter_mut()
        .find(|d| d.identity() == mouse)
        .unwrap();
    renamed.name = "Mock renamed mouse".into();
    renamed.battery = Some(71);
    rediscovered.reverse();
    let changed = PeripheralSnapshot::ready(rediscovered);
    f.event(Event::Peripherals {
        generation,
        result: Ok(changed.clone()),
    });
    {
        let d = f.dashboard();
        assert_eq!(chosen_keys(&d.devices.selection), chosen_keys(&chosen));
        assert!(full_control_text(d.devices.selection_status).contains("1 not in list"));
        let entries = d.devices.selection.entries(&changed, true);
        assert_eq!(entries[0].name, "Mock renamed mouse");
        assert_eq!(entries[0].percent, Some(71));
        assert_eq!(entries[1].name, "Mock keyboard");
        assert_eq!(entries[1].percent, None);
        assert_eq!(entries[2].percent, None);
        let button = d
            .devices
            .cards
            .iter()
            .find(|c| c.identity == mouse)
            .unwrap()
            .taskbar_toggle;
        assert_eq!(full_control_text(button), "Hide device");
        assert!(msaa_name(button).contains("Mock renamed mouse"));
        verify_fields(&d, 96);
    }
    let generation = refresh_mock_peripheral_read(f);
    f.event(Event::Peripherals {
        generation,
        result: Err("Mock rediscovery failed".into()),
    });
    {
        let d = f.dashboard();
        assert_eq!(chosen_keys(&d.devices.selection), chosen_keys(&chosen));
        assert!(
            d.devices
                .selection
                .entries(&d.devices.snapshot, false)
                .iter()
                .all(|e| e.percent.is_none())
        );
        assert!(d.devices.cards.iter().all(|c| c.bar.is_none()));
    }
    let generation = refresh_mock_peripheral_read(f);
    f.event(Event::Peripherals {
        generation,
        result: Ok(snapshot),
    });
    assert_eq!(
        chosen_keys(&f.dashboard().devices.selection),
        chosen_keys(&chosen)
    );
    assert!(full_control_text(f.dashboard().devices.selection_status).contains("0 not in list"));
    click_device_pick(f, &keyboard, true);
    assert_eq!(
        chosen_keys(&f.dashboard().devices.selection),
        vec![mouse, controller]
    );
    let clear = f.dashboard().devices.selection_clear;
    assert!(msaa_name(clear).to_lowercase().contains("clear"));
    f.click(clear);
    assert_eq!(
        f.dashboard().devices.selection,
        Selection::Custom(Vec::new())
    );
    assert!(
        full_control_text(f.dashboard().devices.selection_status).contains("No devices picked")
    );
    assert_eq!(unsafe { IsWindowEnabled(clear) }, 0);
    // An explicit empty pick list is not Auto. Even when the global
    // preference is enabled it must not poll in the background or create
    // an empty placeholder widget in the native mock.
    let toggle = f.dashboard().devices.taskbar_toggle;
    f.click(toggle);
    assert!(f.dashboard().mock_battery_enabled);
    let canceled = refresh_mock_peripheral_read(f);
    f.tab(Page::Displays);
    assert!(
        f.drain_commands()
            .iter()
            .any(|c| matches!(c, Command::CancelPeripherals))
    );
    f.event(Event::Peripherals {
        generation: canceled,
        result: Ok(mock_taskbar_devices()),
    });
    unsafe {
        SendMessageW(f.hwnd, WM_TIMER, PERIPHERALS_TIMER, 0);
    }
    f.pump();
    assert!(
        !f.drain_commands()
            .iter()
            .any(|c| matches!(c, Command::ReadPeripherals { .. }))
    );
    assert_eq!(
        f.dashboard().devices.selection,
        Selection::Custom(Vec::new())
    );
    assert!(f.dashboard().taskbar_widget.is_none());
    f.tab(Page::Devices);
    let generation = pending_peripheral_read(f);
    f.event(Event::Peripherals {
        generation,
        result: Ok(mock_taskbar_devices()),
    });
    let toggle = f.dashboard().devices.taskbar_toggle;
    f.click(toggle);
    assert!(!f.dashboard().mock_battery_enabled);
    let auto = f.dashboard().devices.selection_auto;
    assert!(msaa_name(auto).to_lowercase().contains("lowest battery"));
    f.click(auto);
    assert_eq!(f.dashboard().devices.selection, Selection::Auto);
    assert!(!f.dashboard().mock_battery_enabled);

    // Simulate an enabled v1 global preference plus an unreadable future
    // or corrupt picks file. No real settings path or taskbar anchor is
    // accessed; confirm fallback Auto cannot silently publish a device.
    {
        let mut d = f.dashboard_mut();
        d.mock_battery_enabled = true;
        assert!(d.widget_preference_ready());
        d.selection_load_failed = true;
        d.update_selection_controls();
        d.update_widget_status();
        assert!(!d.widget_preference_ready());
        assert!(full_control_text(d.devices.selection_status).contains("Saved picks unavailable"));
        assert!(full_control_text(d.devices.widget_status).contains("Widget hidden"));
        assert_eq!(unsafe { IsWindowEnabled(d.devices.selection_clear) }, 0);
        assert!(
            d.devices
                .cards
                .iter()
                .all(|c| unsafe { IsWindowEnabled(c.taskbar_toggle) } == 0)
        );
        assert_ne!(unsafe { IsWindowEnabled(d.devices.taskbar_toggle) }, 0);
    }
    // Turning the enabled global preference off is still permitted.
    let toggle = f.dashboard().devices.taskbar_toggle;
    f.click(toggle);
    assert!(!f.dashboard().mock_battery_enabled);
    assert_eq!(unsafe { IsWindowEnabled(toggle) }, 0);
    // The tray menu path must fail closed too, rather than re-enable Auto.
    unsafe {
        SendMessageW(f.hwnd, WM_COMMAND, TRAY_BATTERY_TOGGLE as usize, 0);
    }
    f.pump();
    assert!(!f.dashboard().mock_battery_enabled);
    {
        let mut d = f.dashboard_mut();
        d.selection_load_failed = false;
        d.preference_load_failed = true;
        d.update_selection_controls();
        d.update_widget_status();
        assert!(!d.widget_preference_ready());
        assert!(full_control_text(d.devices.widget_status).contains("preference unavailable"));
        assert_eq!(unsafe { IsWindowEnabled(d.devices.taskbar_toggle) }, 0);
        d.preference_load_failed = false;
        d.update_selection_controls();
        d.update_widget_status();
        // A failed native constructor cannot disappear into a transient
        // footer. Keep explicit status with no fabricated icon registration.
        let prior_selection = d.devices.selection.clone();
        d.mock_battery_enabled = true;
        d.devices.selection = Selection::Auto;
        d.widget_creation_error = true;
        d.update_widget_status();
        assert!(full_control_text(d.devices.widget_status).contains("icon setup failed"));
        assert!(
            full_control_text(d.devices.native_diagnostic).contains("no registration confirmed")
        );
        assert!(full_control_text(d.devices.battery_diagnostic).contains("enabled · auto pick"));
        d.devices.selection = Selection::Custom(Vec::new());
        d.update_widget_status();
        assert!(!d.widget_preference_ready());
        assert!(full_control_text(d.devices.widget_status).contains("Choose Auto pick"));
        d.mock_battery_enabled = false;
        d.widget_creation_error = false;
        d.devices.selection = prior_selection;
        d.update_selection_controls();
        d.update_widget_status();
    }
    f.tab(Page::Displays);
    assert!(
        f.drain_commands().iter().all(|c| matches!(
            c,
            Command::ReadPeripherals { .. }
                | Command::CancelPeripherals
                | Command::Refresh
                | Command::ReadTopology
                | Command::ReadModes { .. }
                | Command::ReadDdc { .. }
        )),
        "local taskbar display picks attempted a hardware operation"
    );
    dpi_proxy(f, old_dpi, old.right, old.bottom);
}

/// Asynchronous changes must retain the focused device by stable identity,
/// not implicitly move keyboard focus to a neighboring hardware control.
fn verify_device_rebuild_focus(f: &Fixture) {
    use crate::peripherals::{DeviceCategory, PeripheralSnapshot};
    let old_dpi = f.dashboard().dpi;
    let old_size = client_rect(f.hwnd);
    dpi_proxy(f, 96, 480, 440);
    f.tab(Page::Displays);
    f.drain_commands();
    f.tab(Page::Devices);
    let generation = pending_peripheral_read(f);
    let snapshot = mock_taskbar_devices();
    let mouse_id = snapshot
        .devices
        .iter()
        .find(|d| d.category == DeviceCategory::Mouse)
        .unwrap()
        .identity();
    f.event(Event::Peripherals {
        generation,
        result: Ok(snapshot.clone()),
    });
    let mouse_button = || {
        f.dashboard()
            .devices
            .cards
            .iter()
            .find(|card| card.identity == mouse_id)
            .unwrap()
            .taskbar_toggle
    };
    let focus_mouse = || {
        let focus = mouse_button();
        let nav = f.dashboard().advanced.nav[2];
        unsafe {
            SetActiveWindow(f.hwnd);
            // Model a new keyboard focus gesture even if the same button
            // remained focused while the user deliberately scrolled away.
            if GetFocus() == focus {
                SetFocus(nav);
            }
            SetFocus(focus);
        }
        f.pump();
        assert_eq!(unsafe { GetFocus() }, focus);
        let view = f.dashboard().view;
        let rect = relative_rect(focus, view);
        let h = client_rect(view).bottom;
        assert!(
            rect.1 >= 0 && rect.3 <= h,
            "focused device button not revealed"
        );
    };

    let generation = refresh_mock_peripheral_read(f);
    focus_mouse();
    let mut next = snapshot.devices.clone();
    let mouse = next.iter_mut().find(|d| d.identity() == mouse_id).unwrap();
    mouse.name = "Mock replacement caption, same stable mouse".into();
    mouse.battery = Some(72);
    f.event(Event::Peripherals {
        generation,
        result: Ok(PeripheralSnapshot::ready(next.clone())),
    });
    assert_eq!(
        unsafe { GetFocus() },
        mouse_button(),
        "ordinary device report discarded stable focus"
    );
    let view = f.dashboard().view;
    let rect = relative_rect(mouse_button(), view);
    assert!(rect.1 >= 0 && rect.3 <= client_rect(view).bottom);
    assert!(msaa_name(mouse_button()).contains("same stable mouse"));

    // If the user manually scrolls away from a focused action, a report
    // must not jump back to it, even though the button HWND is rebuilt.
    let generation = refresh_mock_peripheral_read(f);
    focus_mouse();
    f.scroll_message(SB_TOP);
    assert!(relative_rect(mouse_button(), view).1 >= client_rect(view).bottom);
    assert_eq!(f.dashboard().scroll, 0);
    next.iter_mut()
        .find(|d| d.identity() == mouse_id)
        .unwrap()
        .battery = Some(73);
    f.event(Event::Peripherals {
        generation,
        result: Ok(PeripheralSnapshot::ready(next.clone())),
    });
    assert_eq!(unsafe { GetFocus() }, mouse_button());
    assert_eq!(
        f.dashboard().scroll,
        0,
        "async device report undid manual scroll"
    );

    let generation = refresh_mock_peripheral_read(f);
    focus_mouse();
    next.retain(|d| d.identity() != mouse_id);
    f.event(Event::Peripherals {
        generation,
        result: Ok(PeripheralSnapshot::ready(next)),
    });
    assert_eq!(
        unsafe { GetFocus() },
        f.dashboard().advanced.nav[2],
        "removed device focus moved to an unrelated row instead of page navigation"
    );
    f.tab(Page::Displays);
    dpi_proxy(f, old_dpi, old_size.right, old_size.bottom);
    f.drain_commands();
}

fn verify_device_page(f: &Fixture) {
    use crate::peripherals::{ConnectionStatus, PeripheralSnapshot, ScanState};
    let old = client_rect(f.hwnd);
    let old_dpi = f.dashboard().dpi;
    dpi_proxy(f, 96, 480, 600);
    f.tab(Page::Displays);
    assert_hidden(f.dashboard().devices.refresh);
    f.drain_commands();
    // A synthetic timer tick cannot wake peripheral scan on a hidden tab.
    unsafe {
        SendMessageW(f.hwnd, WM_TIMER, PERIPHERALS_TIMER, 0);
    }
    f.pump();
    assert!(
        !f.drain_commands()
            .iter()
            .any(|c| matches!(c, Command::ReadPeripherals { .. }))
    );
    f.tab(Page::Devices);
    let first = pending_peripheral_read(f);
    assert_visible(f.dashboard().devices.refresh);
    assert_hidden(f.dashboard().map.hwnd);
    assert_eq!(unsafe { IsWindowEnabled(f.dashboard().devices.refresh) }, 0);
    // Duplicate timer/read requests are ignored while the first is in flight.
    for _ in 0..3 {
        unsafe {
            SendMessageW(f.hwnd, WM_TIMER, PERIPHERALS_TIMER, 0);
        }
    }
    f.pump();
    assert!(
        !f.drain_commands()
            .iter()
            .any(|c| matches!(c, Command::ReadPeripherals { .. }))
    );
    let ready = mock_peripherals();
    f.event(Event::Peripherals {
        generation: first,
        result: Ok(ready.clone()),
    });
    {
        let d = f.dashboard();
        assert_eq!(d.devices.snapshot, ready);
        assert_eq!(d.devices.cards.len(), ready.devices.len());
        assert_eq!(d.devices.pending, None);
        assert!(full_control_text(d.devices.summary).contains("12%"));
        assert!(
            !full_control_text(d.devices.last_checked)
                .to_lowercase()
                .contains("never")
        );
        assert!(
            msaa_name(d.devices.refresh)
                .to_lowercase()
                .contains("refresh")
        );
        for (card, device) in d.devices.cards.iter().zip(&ready.devices) {
            assert!(full_control_text(card.frame).contains(&device.name));
            let detail = full_control_text(card.detail).to_lowercase();
            let battery = full_control_text(card.battery).to_lowercase();
            assert!(detail.contains(&device.category.label().to_lowercase()));
            assert!(detail.contains(&device.transport.label().to_lowercase()));
            assert!(detail.contains(&device.connection.label().to_lowercase()));
            let acc = msaa_name(card.battery).to_lowercase();
            if let Some(percent) = device.battery {
                let exact = format!("{percent}%");
                assert!(
                    detail.contains(&device.source.label().to_lowercase()),
                    "known battery source absent: {detail}"
                );
                assert!(
                    battery.contains(&exact),
                    "reported battery absent: {battery}"
                );
                assert!(
                    acc.contains(&exact),
                    "reported battery not exposed to MSAA: {acc}"
                );
                assert!(
                    card.bar.is_some(),
                    "known fresh battery has no progress indicator"
                );
                if percent == 12 {
                    assert!(
                        battery.contains("low") || detail.contains("low"),
                        "low battery conveyed only by color or not at all"
                    );
                }
            } else {
                assert!(
                    !battery.contains('%'),
                    "unknown battery fabricated percent: {battery}"
                );
                assert!(
                    card.bar.is_none(),
                    "unknown battery fabricated progress bar"
                );
                assert!(
                    acc.contains("not reported")
                        || acc.contains("unknown")
                        || acc.contains("unavailable")
                );
            }
            if device.connection == ConnectionStatus::Disconnected {
                assert!(detail.contains("disconnected"), "connection state missing");
            }
            if let Some(bar) = card.bar {
                let name = msaa_name(bar).to_lowercase();
                assert!(
                    name.contains("battery") && name.contains(&device.battery.unwrap().to_string()),
                    "progress indicator lost accessible name: {name}"
                );
                assert_eq!(
                    unsafe { GetWindowLongW(bar, GWL_STYLE) } as u32 & WS_TABSTOP,
                    0,
                    "read-only battery bar incorrectly in keyboard tab loop"
                );
            }
        }
        verify_fields(&d, 96);
    }
    // The on-demand timer produces one fresh scanner request; identical
    // readback retains the same native card handles (no UI teardown).
    let native_battery = f.dashboard().devices.cards[0].battery;
    f.drain_commands();
    unsafe {
        SendMessageW(f.hwnd, WM_TIMER, PERIPHERALS_TIMER, 0);
    }
    f.pump();
    let timer = pending_peripheral_read(f);
    assert!(timer > first);
    unsafe {
        SendMessageW(f.hwnd, WM_TIMER, PERIPHERALS_TIMER, 0);
    }
    f.pump();
    assert!(
        !f.drain_commands()
            .iter()
            .any(|c| matches!(c, Command::ReadPeripherals { .. }))
    );
    f.event(Event::Peripherals {
        generation: timer,
        result: Ok(ready.clone()),
    });
    assert_eq!(f.dashboard().devices.cards[0].battery, native_battery);
    // Read-only cards scroll, without moving children relative to the canvas.
    f.scroll_message(SB_TOP);
    let card_handle = f.dashboard().devices.cards.last().unwrap().battery;
    let card_before = relative_rect(card_handle, f.dashboard().content);
    let guard = CountGuard::watch(card_handle);
    let content_watch = CountGuard::watch(f.dashboard().content);
    let view = f.dashboard().view;
    assert!(
        max_scroll(&scroll_info(view)) > 0,
        "Devices fixture must overflow to exercise scrolling"
    );
    for _ in 0..100 {
        unsafe {
            SendMessageW(view, WM_VSCROLL, SB_LINEDOWN as usize, 0);
            SendMessageW(view, WM_VSCROLL, SB_LINEUP as usize, 0);
        }
    }
    f.pump();
    assert_eq!(content_watch.counts.positions.get(), 200);
    assert_eq!(f.dashboard().scroll, 0);
    drop(content_watch);
    assert_eq!(
        relative_rect(card_handle, f.dashboard().content),
        card_before
    );
    assert_eq!(
        guard.counts.layout.get(),
        0,
        "device label reflowed during scroll"
    );
    drop(guard);
    assert!(
        !f.drain_commands()
            .iter()
            .any(|c| matches!(c, Command::ReadPeripherals { .. }))
    );

    // Leave while an explicit read is pending, then ignore a late response.
    let canceled = refresh_mock_peripheral_read(f);
    assert!(canceled > first);
    f.tab(Page::Displays);
    assert_hidden(native_battery);
    let commands = f.drain_commands();
    assert!(
        commands
            .iter()
            .any(|c| matches!(c, Command::CancelPeripherals))
    );
    f.event(Event::Peripherals {
        generation: canceled,
        result: Ok(PeripheralSnapshot::ready(vec![])),
    });
    assert_eq!(
        f.dashboard().devices.snapshot,
        PeripheralSnapshot::default(),
        "canceled result overwrote invalidated cache"
    );
    unsafe {
        SendMessageW(f.hwnd, WM_TIMER, PERIPHERALS_TIMER, 0);
    }
    f.pump();
    assert!(
        !f.drain_commands()
            .iter()
            .any(|c| matches!(c, Command::ReadPeripherals { .. }))
    );

    f.tab(Page::Devices);
    let next = pending_peripheral_read(f);
    assert!(next > canceled);
    f.event(Event::Peripherals {
        generation: canceled,
        result: Ok(PeripheralSnapshot::ready(vec![])),
    });
    assert_eq!(f.dashboard().devices.pending, Some(next));
    assert_eq!(
        f.dashboard().devices.snapshot,
        PeripheralSnapshot::default()
    );
    assert!(
        f.dashboard().devices.cards.is_empty(),
        "reopening must not display paused stale readbacks"
    );
    f.event(Event::Peripherals {
        generation: next,
        result: Ok(ready.clone()),
    });
    let stale_read = refresh_mock_peripheral_read(f);
    let stale = PeripheralSnapshot::failed(Some(&ready), "Mock device query failed");
    f.event(Event::Peripherals {
        generation: stale_read,
        result: Err("Mock device query failed".into()),
    });
    {
        let d = f.dashboard();
        assert_eq!(d.devices.snapshot, stale);
        assert!(matches!(d.devices.snapshot.state, ScanState::Stale(_)));
        let text = device_text(&d);
        assert!(
            text.contains("stale") || text.contains("outdated"),
            "cached data not marked stale"
        );
        assert!(text.contains("mock device query failed"));
        assert!(
            d.devices.cards.iter().all(|c| c.bar.is_none()),
            "stale data rendered as current progress"
        );
        verify_fields(&d, 96);
    }

    let empty = refresh_mock_peripheral_read(f);
    f.event(Event::Peripherals {
        generation: empty,
        result: Ok(PeripheralSnapshot::ready(vec![])),
    });
    {
        let d = f.dashboard();
        assert!(d.devices.cards.is_empty());
        assert!(device_text(&d).contains("no supported peripherals"));
    }
    let error = refresh_mock_peripheral_read(f);
    f.event(Event::Peripherals {
        generation: error,
        result: Err("Mock permission unavailable".into()),
    });
    {
        let d = f.dashboard();
        assert!(matches!(d.devices.snapshot.state, ScanState::Error(_)));
        assert!(d.devices.cards.is_empty());
        assert!(device_text(&d).contains("mock permission unavailable"));
    }
    let unsupported = refresh_mock_peripheral_read(f);
    f.event(Event::Peripherals {
        generation: unsupported,
        result: Ok(PeripheralSnapshot::unsupported()),
    });
    {
        let d = f.dashboard();
        assert!(matches!(d.devices.snapshot.state, ScanState::Unsupported));
        assert!(device_text(&d).contains("unavailable"));
        assert!(d.devices.cards.is_empty());
    }

    // Closing the visible Devices page cancels the scan when the optional
    // tray is off. The mock fixture never interacts with the Windows shell.
    let hide = refresh_mock_peripheral_read(f);
    unsafe {
        SendMessageW(f.hwnd, WM_COMMAND, IDCANCEL as usize, 0);
    }
    f.pump();
    assert_eq!(unsafe { IsWindowVisible(f.hwnd) }, 0);
    assert!(
        f.drain_commands()
            .iter()
            .any(|c| matches!(c, Command::CancelPeripherals))
    );
    f.event(Event::Peripherals {
        generation: hide,
        result: Ok(ready.clone()),
    });
    assert!(matches!(
        f.dashboard().devices.snapshot.state,
        ScanState::NotScanned
    ));
    unsafe {
        SendMessageW(f.hwnd, WM_TIMER, PERIPHERALS_TIMER, 0);
    }
    f.pump();
    assert!(
        !f.drain_commands()
            .iter()
            .any(|c| matches!(c, Command::ReadPeripherals { .. }))
    );
    unsafe {
        SendMessageW(f.hwnd, SHOW_DASHBOARD, 0, 0);
    }
    f.pump();
    assert_visible(f.hwnd);
    // Restore a fresh fixture state for the responsive/screenshot matrix.
    let pending = f.dashboard().devices.pending;
    if let Some(generation) = pending {
        f.event(Event::Peripherals {
            generation,
            result: Ok(ready),
        });
    } else {
        let generation = refresh_mock_peripheral_read(f);
        f.event(Event::Peripherals {
            generation,
            result: Ok(ready),
        });
    }
    f.tab(Page::Displays);
    f.drain_commands();
    dpi_proxy(f, old_dpi, old.right, old.bottom);
}

/// Drive the genuine HWND lifecycle notifications without touching real
/// hardware or changing system power settings.
fn verify_peripheral_hotplug_and_resume(f: &Fixture) {
    f.tab(Page::Displays);
    assert!(!f.dashboard().peripheral_interest());
    f.drain_commands();
    unsafe {
        SendMessageW(f.hwnd, WM_DEVICECHANGE, DEVICE_NODES_CHANGED, 0);
        SendMessageW(f.hwnd, WM_TIMER, PERIPHERAL_FRESHNESS_TIMER, 0);
    }
    assert!(
        f.drain_commands()
            .iter()
            .all(|c| !matches!(c, Command::ReadPeripherals { .. }))
    );

    f.tab(Page::Devices);
    let first = pending_peripheral_read(f);
    let ready = mock_peripherals();
    f.event(Event::Peripherals {
        generation: first,
        result: Ok(ready.clone()),
    });
    assert!(
        f.dashboard()
            .devices
            .cards
            .iter()
            .any(|card| card.bar.is_some())
    );

    // The native modal pump can deliver power events while Dashboard is
    // borrowed. Its dedicated retry remains pending until the outer
    // handler returns, even when no ordinary poll timers are running.
    let nested_generation = refresh_mock_peripheral_read(f);
    {
        let held = f.dashboard_mut();
        unsafe {
            SendMessageW(f.hwnd, WM_POWERBROADCAST, PERIPHERAL_SUSPEND, 0);
            SendMessageW(f.hwnd, WM_TIMER, DEFERRED_PERIPHERAL_TIMER, 0);
            assert_eq!(
                GetPropW(f.hwnd, w!("KaijuDeferredPeripheralEvent")) as usize,
                2
            );
            // Verify actual timer installation, not merely that a manually
            // injected retry message can consume the property.
            assert_ne!(KillTimer(f.hwnd, DEFERRED_PERIPHERAL_TIMER), 0);
        }
        assert_eq!(held.devices.pending, Some(nested_generation));
    }
    unsafe { SendMessageW(f.hwnd, WM_TIMER, DEFERRED_PERIPHERAL_TIMER, 0) };
    assert!(!f.dashboard().peripheral_interest());
    assert!(f.dashboard().devices.pending.is_none());
    f.drain_commands();
    {
        let held = f.dashboard_mut();
        unsafe {
            SendMessageW(f.hwnd, WM_POWERBROADCAST, PERIPHERAL_RESUME, 0);
            SendMessageW(f.hwnd, WM_TIMER, DEFERRED_PERIPHERAL_TIMER, 0);
            assert_eq!(
                GetPropW(f.hwnd, w!("KaijuDeferredPeripheralEvent")) as usize,
                3
            );
            // Verify actual timer installation, not merely that a manually
            // injected retry message can consume the property.
            assert_ne!(KillTimer(f.hwnd, DEFERRED_PERIPHERAL_TIMER), 0);
        }
        assert!(!held.peripheral_interest());
    }
    unsafe { SendMessageW(f.hwnd, WM_TIMER, DEFERRED_PERIPHERAL_TIMER, 0) };
    let nested_resume = pending_peripheral_read(f);
    assert!(nested_resume > nested_generation);
    f.event(Event::Peripherals {
        generation: nested_resume,
        result: Ok(ready.clone()),
    });
    assert!(f.dashboard().peripheral_interest());

    // A topology burst immediately expires the old readbacks and cancels
    // the read in flight, but issues no new I/O until one coalescing tick.
    let invalid = refresh_mock_peripheral_read(f);
    for _ in 0..3 {
        unsafe {
            SendMessageW(f.hwnd, WM_DEVICECHANGE, DEVICE_NODES_CHANGED, 0);
        }
    }
    let commands = f.drain_commands();
    assert_eq!(
        commands
            .iter()
            .filter(|c| matches!(c, Command::CancelPeripherals))
            .count(),
        1
    );
    assert!(
        commands
            .iter()
            .all(|c| !matches!(c, Command::ReadPeripherals { .. }))
    );
    assert!(f.dashboard().devices.pending.is_none());
    assert!(
        f.dashboard()
            .devices
            .cards
            .iter()
            .all(|card| card.bar.is_none())
    );
    f.event(Event::Peripherals {
        generation: invalid,
        result: Ok(ready.clone()),
    });
    assert!(
        f.dashboard()
            .devices
            .cards
            .iter()
            .all(|card| card.bar.is_none())
    );
    assert!(f.dashboard().devices.pending.is_none());

    unsafe {
        SendMessageW(f.hwnd, WM_TIMER, PERIPHERAL_FRESHNESS_TIMER, 0);
    }
    let fresh = pending_peripheral_read(f);
    assert!(fresh > invalid);
    unsafe {
        SendMessageW(f.hwnd, WM_TIMER, PERIPHERAL_FRESHNESS_TIMER, 0);
    }
    assert!(
        f.drain_commands()
            .iter()
            .all(|c| !matches!(c, Command::ReadPeripherals { .. }))
    );
    f.event(Event::Peripherals {
        generation: fresh,
        result: Ok(ready.clone()),
    });
    assert!(
        f.dashboard()
            .devices
            .cards
            .iter()
            .any(|card| card.bar.is_some())
    );

    // Suspend cancels the previous generation, disallows all timer/manual
    // scans, and clears live gauges. Resume starts one new scan; the later
    // interactive resume notification is not a second request.
    let before_sleep = refresh_mock_peripheral_read(f);
    unsafe {
        SendMessageW(f.hwnd, WM_POWERBROADCAST, PERIPHERAL_SUSPEND, 0);
        SendMessageW(f.hwnd, WM_TIMER, PERIPHERALS_TIMER, 0);
        SendMessageW(f.hwnd, WM_TIMER, PERIPHERAL_FRESHNESS_TIMER, 0);
        SendMessageW(f.hwnd, WM_DEVICECHANGE, DEVICE_NODES_CHANGED, 0);
    }
    let commands = f.drain_commands();
    assert_eq!(
        commands
            .iter()
            .filter(|c| matches!(c, Command::CancelPeripherals))
            .count(),
        1
    );
    assert!(
        commands
            .iter()
            .all(|c| !matches!(c, Command::ReadPeripherals { .. }))
    );
    assert!(!f.dashboard().peripheral_interest());
    assert!(
        f.dashboard()
            .devices
            .cards
            .iter()
            .all(|card| card.bar.is_none())
    );
    f.event(Event::Peripherals {
        generation: before_sleep,
        result: Ok(ready.clone()),
    });
    assert!(f.dashboard().devices.pending.is_none());
    unsafe {
        SendMessageW(f.hwnd, WM_POWERBROADCAST, PERIPHERAL_RESUME, 0);
        SendMessageW(f.hwnd, WM_POWERBROADCAST, 7, 0); // PBT_APMRESUMESUSPEND
        SendMessageW(f.hwnd, WM_TIMER, PERIPHERAL_FRESHNESS_TIMER, 0);
    }
    let resumed = pending_peripheral_read(f);
    assert!(resumed > before_sleep);
    f.event(Event::Peripherals {
        generation: before_sleep,
        result: Ok(ready.clone()),
    });
    assert_eq!(f.dashboard().devices.pending, Some(resumed));
    f.event(Event::Peripherals {
        generation: resumed,
        result: Ok(ready),
    });
    assert_eq!(f.dashboard().devices.pending, None);
    assert!(
        f.dashboard()
            .devices
            .cards
            .iter()
            .any(|card| card.bar.is_some())
    );
    f.tab(Page::Displays);

    // DBT_DEVNODES_CHANGED also invalidates the display topology. Drive
    // the real refresh request and mock its reply, just as a real worker
    // would. Otherwise the remaining layout/resize checks would correctly
    // see a disabled map after our deliberately simulated hotplug. A burst
    // arriving during a refresh may schedule one follow-up.
    let (map, monitors) = {
        let d = f.dashboard();
        (
            d.advanced.tiles.clone(),
            d.cards
                .iter()
                .map(|card| card.monitor.clone())
                .collect::<Vec<_>>(),
        )
    };
    assert!(!map.is_empty() && !monitors.is_empty());
    for _ in 0..3 {
        if f.dashboard().display_dirty && !f.dashboard().refreshing {
            unsafe { SendMessageW(f.hwnd, WM_TIMER, DISPLAY_REFRESH_TIMER, 0) };
        }
        if f.dashboard().refreshing {
            f.events([
                Event::DisplayMap(Ok(map.clone())),
                Event::Monitors(monitors.clone()),
            ]);
        }
        if !f.dashboard().display_dirty && !f.dashboard().refreshing {
            break;
        }
    }
    assert!(
        f.dashboard().map_fresh && !f.dashboard().display_dirty && !f.dashboard().refreshing,
        "mock topology refresh after peripheral hotplug never settled"
    );
    f.drain_commands();
}

fn verify_navigation_geometry(d: &Dashboard, hwnd: HWND) {
    let actual = client_rect(hwnd);
    let dip = |v: i32| (v as i64 * d.dpi as i64 / 96) as i32;
    let expected = actual.right >= dip(1100) && actual.bottom >= dip(560) && d.text_scale <= 150;
    assert_eq!(
        d.sidebar, expected,
        "sidebar breakpoint differs from actual client {}×{} @{} DPI, {}% text",
        actual.right, actual.bottom, d.dpi, d.text_scale
    );
    let view = relative_rect(d.view, hwnd);
    for nav in d.advanced.nav {
        assert_visible(nav);
        let rect = relative_rect(nav, hwnd);
        if d.sidebar {
            assert!(
                rect.2 <= view.0,
                "sidebar segment overlaps content: {rect:?} vs {view:?}"
            );
        } else {
            assert!(
                rect.3 < view.1,
                "header segment overlaps content: {rect:?} vs {view:?}"
            );
        }
    }
    assert!(
        view.3 <= relative_rect(d.status, hwnd).1,
        "navigation/content overlaps fixed status"
    );
}

fn verify_adaptive_design(f: &Fixture) {
    let old_dpi = f.dashboard().dpi;
    let old_client = client_rect(f.hwnd);
    let mut cases = 0;
    let mut controls = 0;
    for (dpi, logical_w, logical_h) in [
        (96, 480, 440),
        (96, 600, 600),
        (96, 900, 720),
        (96, 1200, 760),
        (120, 480, 440),
        (144, 480, 440),
        (144, 900, 720),
        (192, 480, 440),
    ] {
        let w = (logical_w * dpi / 96) as i32;
        let h = (logical_h * dpi / 96) as i32;
        dpi_proxy(f, dpi, w, h);
        for page in [Page::Displays, Page::Monitors, Page::Devices] {
            f.tab(page);
            if page == Page::Devices {
                {
                    let d = f.dashboard();
                    verify_wrapping_note(d.devices.summary, d.dpi);
                    verify_wrapping_note(d.devices.note, d.dpi);
                }
                publish_mock_peripherals(f);
            }
            let d = f.dashboard();
            controls += verify_visible_controls(f.hwnd, dpi);
            controls += verify_visible_controls(d.content, dpi);
            verify_fields(&d, dpi);
            if page == Page::Monitors {
                if logical_w == 1200 {
                    verify_monitor_grid(&d, true);
                } else if logical_w == 480 {
                    verify_monitor_grid(&d, false);
                }
            }
            for note in [
                d.advanced.profile_note,
                d.advanced.hotkey_hint,
                d.advanced.mode_note,
                d.advanced.linked_note,
                d.advanced.preset_note,
                d.advanced.ddc_note,
                d.advanced.topology_note,
            ] {
                verify_wrapping_note(note, dpi);
            }
            let header = logical_font_height(d.title, dpi);
            let body = logical_font_height(d.refresh, dpi);
            assert!(
                header > body,
                "title hierarchy collapsed: title {header}, body {body}"
            );
            assert!(body >= 13.0, "body font below 13 logical pixels");
            let current = match page {
                Page::Displays => 0,
                Page::Monitors => 1,
                Page::Devices => 2,
            };
            for (i, nav) in d.advanced.nav.into_iter().enumerate() {
                assert_visible(nav);
                let caption = full_control_text(nav);
                assert!(!caption.trim().is_empty());
                let acc_name = msaa_name(nav);
                assert!(
                    !acc_name.trim().is_empty(),
                    "navigation control lost its accessible name"
                );
                let selected = unsafe { !GetPropW(nav, w!("KaijuCurrentTab")).is_null() };
                assert_eq!(
                    selected,
                    i == current,
                    "selected navigation state inconsistent"
                );
                if i == current {
                    let semantics = acc_name.to_lowercase();
                    assert!(
                        semantics.contains("current") || semantics.contains("selected"),
                        "selected tab state not exposed as text to assistive technology: {acc_name}"
                    );
                }
            }
            verify_navigation_geometry(&d, f.hwnd);
            if logical_w == 1200 && d.sidebar {
                eprintln!(
                    "Native wide sidebar verified: {} client pixels @{} DPI",
                    client_rect(f.hwnd).right,
                    dpi
                );
            }
            cases += 1;
        }
    }
    // Exercise the actual Windows text-scale adapter through its test-only
    // cache. Large content scales fully; fixed chrome deliberately caps at
    // 150% so the scrollable workspace remains available. The largest
    // preference is exercised at compact and regular widths.
    let previous_scale = crate::theme::set_text_scale_for_test(100);
    for (scale, width, height) in [(150, 480, 440), (225, 480, 600), (225, 900, 720)] {
        crate::theme::set_text_scale_for_test(scale);
        dpi_proxy(f, 96, width, height);
        for page in [Page::Displays, Page::Monitors, Page::Devices] {
            f.tab(page);
            if page == Page::Devices {
                {
                    let d = f.dashboard();
                    verify_wrapping_note(d.devices.summary, d.dpi);
                    verify_wrapping_note(d.devices.note, d.dpi);
                }
                publish_mock_peripherals(f);
            }
            let d = f.dashboard();
            assert!(
                d.text_scale >= scale,
                "actual content did not adopt requested text scale"
            );
            controls += verify_visible_controls(f.hwnd, 96);
            controls += verify_visible_controls(d.content, 96);
            verify_fields(&d, 96);
            verify_navigation_geometry(&d, f.hwnd);
            if page == Page::Monitors && scale == 225 {
                verify_monitor_grid(&d, false);
            }
            let body = match page {
                Page::Displays => d.advanced.mode_read,
                Page::Monitors => d.advanced.dim_all,
                Page::Devices => d.devices.refresh,
            };
            let logical = logical_font_height(body, 96);
            assert!(
                logical >= 16.0 * f64::from(scale) / 100.0 - 1.0,
                "content text did not scale: {logical} at {scale}%"
            );
            for note in [
                d.advanced.profile_note,
                d.advanced.hotkey_hint,
                d.advanced.mode_note,
                d.advanced.linked_note,
                d.advanced.preset_note,
                d.advanced.ddc_note,
                d.advanced.topology_note,
            ] {
                verify_wrapping_note(note, 96);
            }
            cases += 1;
            // At large accessibility text sizes, the direct-manipulation
            // map must fit inside the viewport. Otherwise starting a drag
            // can capture input before its other edge is reachable.
            let map_check = (page == Page::Displays).then_some((d.map.hwnd, d.view));
            drop(d);
            if let Some((map, view)) = map_check {
                let viewport_height = client_rect(view).bottom;
                if viewport_height > 0 {
                    let map_rect = screen_rect(map);
                    let map_height = map_rect.bottom - map_rect.top;
                    assert!(
                        map_height > 0 && map_height <= viewport_height,
                        "display map height {map_height} exceeds viewport {viewport_height} at {scale}% text scale"
                    );
                    f.dashboard_mut().reveal_focus(map);
                    f.pump();
                    let (_, top, _, bottom) = relative_rect(map, view);
                    assert!(
                        top >= 0 && bottom <= viewport_height,
                        "full display map could not be revealed at {scale}% text scale: {top}..{bottom}"
                    );
                    assert!(
                        !f.dashboard().scrolling_blocked(),
                        "idle map blocks scrolling"
                    );
                    let before = f.dashboard().scroll;
                    let maximum = max_scroll(&scroll_info(view));
                    if before < maximum {
                        f.scroll_message(SB_LINEDOWN);
                        assert!(
                            f.dashboard().scroll > before,
                            "large-text map blocks native line scroll"
                        );
                    } else if before > 0 {
                        f.scroll_message(SB_LINEUP);
                        assert!(
                            f.dashboard().scroll < before,
                            "large-text map blocks native line scroll"
                        );
                    }
                    assert!(
                        f.drain_commands().iter().all(|command| matches!(
                            command,
                            Command::Refresh
                                | Command::ReadTopology
                                | Command::ReadModes { .. }
                                | Command::ReadDdc { .. }
                                | Command::ReadPeripherals { .. }
                                | Command::CancelPeripherals
                        )),
                        "revealing or scrolling the map submitted a hardware write"
                    );
                }
            }
        }
    }
    crate::theme::set_text_scale_for_test(previous_scale);
    dpi_proxy(f, 96, 600, 440);

    // Accessible labels for controls with no native caption, plus retained
    // keyboard selection and a real focusable map. No screen-reader app needed.
    f.tab(Page::Monitors);
    {
        let d = f.dashboard();
        let name = msaa_name(d.cards[0].sliders[0].track).to_lowercase();
        assert!(
            name.contains("brightness") && name.contains("built-in"),
            "brightness accessibility label lacks monitor context: {name}"
        );
    }
    f.tab(Page::Displays);
    {
        let d = f.dashboard();
        let name = msaa_name(d.map.hwnd).to_lowercase();
        assert!(
            name.contains("display") && name.contains("map"),
            "layout map missing accessibility description: {name}"
        );
    }
    eprintln!(
        "Native design geometry: {cases} page/width/DPI combinations, {controls} interactive-control size/containment/overlap checks, actual fonts and MSAA names verified"
    );
    dpi_proxy(f, old_dpi, old_client.right, old_client.bottom);
}

// Keep successful CI output compact, but report the exact matrix row on
// any panic (including panics raised by nested GDI/MSAA helper assertions).
struct CaseTrace(String);
impl Drop for CaseTrace {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("Native failing case: {}", self.0);
        }
    }
}

fn page_trace(page: Page) -> &'static str {
    match page {
        Page::Displays => "Displays",
        Page::Monitors => "Monitors",
        Page::Devices => "Devices",
    }
}

// Simulate the native resize loop by resizing only our own HWND. No global
// pointer injection, system DPI settings, registry writes or desktop capture.
fn verify_live_resize(f: &Fixture) {
    let original_client = client_rect(f.hwnd);
    let original_dpi = f.dashboard().dpi;
    let original_scale = crate::theme::set_text_scale_for_test(100);
    let mut cases = 0;
    let mut controls = 0;
    for (dpi, scale) in [(96, 100), (96, 225), (144, 100), (192, 100), (144, 225)] {
        crate::theme::set_text_scale_for_test(scale);
        let px = |dip| (dip * dpi / 96) as i32;
        dpi_proxy(f, dpi, px(900), px(720));
        assert!(f.dashboard().text_scale >= scale);
        for page in [Page::Displays, Page::Monitors, Page::Devices] {
            f.resize_client(px(900), px(720));
            f.tab(page);
            match page {
                Page::Devices => publish_mock_peripherals(f),
                _ => {}
            }
            let focus = {
                let d = f.dashboard();
                match page {
                    Page::Displays => d.map.hwnd,
                    Page::Monitors => d.cards[0].sliders[0].track,
                    Page::Devices => d.devices.refresh,
                }
            };
            assert_visible(focus);
            assert_ne!(
                unsafe { IsWindowEnabled(focus) },
                0,
                "live resize {}: disabled fixture control at {dpi} DPI, text {scale}%",
                page_trace(page)
            );
            unsafe {
                SetActiveWindow(f.hwnd);
                SetFocus(focus);
            }
            f.pump();
            assert_eq!(unsafe { GetFocus() }, focus);
            f.drain_commands();
            unsafe {
                SendMessageW(f.hwnd, WM_ENTERSIZEMOVE, 0, 0);
            }
            for (width, height) in [
                (360, 320),
                (1200, 760),
                (480, 360),
                (900, 600),
                (360, 500),
                (768, 360),
                (1200, 760),
                (360, 320),
            ] {
                let _case = CaseTrace(format!(
                    "live resize {}: requested {width}×{height} DIP, {dpi} DPI, text {scale}%",
                    page_trace(page),
                ));
                // Reveal before changing the viewport, the same state as a
                // keyboard user already interacting with the focused field.
                // The resize itself must keep it visible, with NO explicit
                // reveal after SetWindowPos to mask clipping.
                f.dashboard_mut().reveal_focus(focus);
                f.pump();
                let before = relative_rect(focus, f.dashboard().view);
                let before_h = client_rect(f.dashboard().view).bottom;
                assert!(before.3 > 0 && before.1 < before_h);
                f.resize_client(px(width), px(height));
                {
                    let actual = client_rect(f.hwnd);
                    let _actual = CaseTrace(format!(
                        "live resize actual client {}×{} px",
                        actual.right, actual.bottom
                    ));
                    let d = f.dashboard();
                    assert!(d.advanced.page == page, "drag resize changed selected page");
                    controls += verify_visible_controls(f.hwnd, dpi);
                    controls += verify_visible_controls(d.content, dpi);
                    verify_fields(&d, dpi);
                    for text in [
                        d.title,
                        d.subtitle,
                        d.status,
                        d.advanced.profile_note,
                        d.advanced.hotkey_hint,
                        d.advanced.mode_note,
                        d.advanced.linked_note,
                        d.advanced.preset_note,
                        d.advanced.ddc_note,
                        d.advanced.topology_note,
                    ] {
                        verify_wrapping_note(text, dpi);
                    }
                    let bounds = relative_rect(d.view, f.hwnd);
                    let client = client_rect(d.view);
                    assert!(
                        client.right > 0 && client.bottom >= px(40),
                        "resize starved content viewport: {bounds:?}, DPI {dpi}, text {scale}"
                    );
                    verify_navigation_geometry(&d, f.hwnd);
                    assert!(d.scroll >= 0 && d.scroll <= max_scroll(&scroll_info(d.view)));
                    assert_eq!(relative_rect(d.content, d.view).1, -d.scroll);
                    if page == Page::Monitors && width == 360 {
                        verify_monitor_grid(&d, false);
                    }
                    assert_visible(focus);
                    assert_eq!(unsafe { GetFocus() }, focus, "resize lost keyboard focus");
                }
                // No manual revelation after reflow: inspect the actual
                // keyboard focus target's position after the native resize.
                let view = f.dashboard().view;
                let r = relative_rect(focus, view);
                let h = client_rect(view).bottom;
                assert!(
                    r.3 > 0 && r.1 < h,
                    "focused control not reachable after resize: {r:?}, viewport {h}"
                );
                if r.3 - r.1 <= h {
                    assert!(
                        r.1 >= 0 && r.3 <= h,
                        "focus revelation clipped reachable widget: {r:?}"
                    );
                }
                f.scroll_message(SB_BOTTOM);
                assert_eq!(f.dashboard().scroll, max_scroll(&scroll_info(view)));
                let offscreen = relative_rect(focus, view);
                let manual_bottom = f.dashboard().scroll;
                // The reserved scroll gutter means an identical native
                // viewport must not remeasure all text/control rows twice.
                let before_client = client_rect(view);
                CONTENT_PLAN_CALLS.with(|calls| calls.set(0));
                f.dashboard_mut().reflow();
                let plans = CONTENT_PLAN_CALLS.with(|calls| calls.get());
                f.pump();
                let after_client = client_rect(view);
                assert_eq!(
                    (before_client.right, before_client.bottom),
                    (after_client.right, after_client.bottom)
                );
                assert_eq!(plans, 1, "unchanged client geometry measured twice");
                if offscreen.3 <= 0 {
                    assert_eq!(
                        f.dashboard().scroll,
                        manual_bottom,
                        "background reflow reset deliberate manual scroll to old focus"
                    );
                }
                f.scroll_message(SB_TOP);
                assert_eq!(f.dashboard().scroll, 0);
                assert_eq!(unsafe { GetFocus() }, focus);
                cases += 1;
            }
            unsafe {
                SendMessageW(f.hwnd, WM_EXITSIZEMOVE, 0, 0);
            }
            f.pump();
            assert!(
                f.drain_commands().iter().all(|command| matches!(
                    command,
                    Command::Refresh
                        | Command::ReadTopology
                        | Command::ReadModes { .. }
                        | Command::ReadDdc { .. }
                        | Command::ReadPeripherals { .. }
                        | Command::CancelPeripherals
                )),
                "resize or scroll submitted an unintended hardware write"
            );
        }
    }
    f.tab(Page::Displays);
    crate::theme::set_text_scale_for_test(original_scale);
    dpi_proxy(
        f,
        original_dpi,
        original_client.right,
        original_client.bottom,
    );
    eprintln!(
        "Native live resize regression: {cases} alternating page/DPI/size transitions, {controls} geometric checks; focus and scroll preserved"
    );
}

// Run the real window procedure and native SetWindowPos, with a deterministic
// monotonic settle deadline rather than sleeping or moving the user's pointer.
fn verify_window_settle_refresh(f: &Fixture) {
    use std::time::{Duration, Instant};
    fn force_due(f: &Fixture) {
        {
            let mut d = f.dashboard_mut();
            assert!(
                d.window_refresh_due.is_some(),
                "window settle wasn't scheduled"
            );
            d.window_refresh_due = Some(Instant::now() - Duration::from_millis(1));
        }
        unsafe {
            SendMessageW(f.hwnd, WM_TIMER, WINDOW_SETTLE_TIMER, 0);
        }
        f.pump();
    }
    fn complete_refresh(f: &Fixture, monitors: &[Monitor]) {
        f.events([
            Event::Topology(Ok(independent_mock_topology(monitors))),
            Event::DisplayMap(Ok(tiles(monitors))),
            Event::Monitors(monitors.to_vec()),
        ]);
        assert!(!f.dashboard().refreshing);
    }
    fn refresh_count(f: &Fixture) -> usize {
        let commands = f.drain_commands();
        assert!(
            commands.iter().all(|c| matches!(
                c,
                Command::Refresh | Command::ReadPeripherals { .. } | Command::CancelPeripherals
            )),
            "unexpected hardware operation from window settle"
        );
        commands
            .iter()
            .filter(|c| matches!(c, Command::Refresh))
            .count()
    }

    f.tab(Page::Monitors);
    let monitors: Vec<_> = f
        .dashboard()
        .cards
        .iter()
        .map(|c| c.monitor.clone())
        .collect();
    let refresh = f.dashboard().refresh;
    f.click(refresh);
    f.drain_commands();
    complete_refresh(f, &monitors);
    f.resize_client(760, 560);
    {
        let mut d = f.dashboard_mut();
        d.cancel_window_refresh();
        d.window_geometry = d.read_window_geometry();
    }
    let track = f.dashboard().cards[0].sliders[0].track;
    unsafe {
        SetActiveWindow(f.hwnd);
        SetFocus(track);
        SendMessageW(f.hwnd, WM_ENTERSIZEMOVE, 0, 0);
    }
    f.pump();
    f.drain_commands();
    for size in [(780, 570), (820, 600), (810, 590)] {
        f.resize_client(size.0, size.1);
        unsafe {
            SendMessageW(f.hwnd, WM_TIMER, WINDOW_SETTLE_TIMER, 0);
        }
        assert!(f.dashboard().window_refresh_due.is_none());
        assert_eq!(refresh_count(f), 0, "live dragging submitted a refresh");
        assert_eq!(unsafe { GetFocus() }, track, "live dragging lost focus");
    }
    unsafe {
        SendMessageW(f.hwnd, WM_EXITSIZEMOVE, 0, 0);
    }
    {
        let mut d = f.dashboard_mut();
        assert!(d.window_refresh_due.is_some());
        d.window_refresh_due = Some(Instant::now() + Duration::from_secs(2));
    }
    unsafe {
        SendMessageW(f.hwnd, WM_TIMER, WINDOW_SETTLE_TIMER, 0);
    }
    assert_eq!(
        refresh_count(f),
        0,
        "stale queued timer fired before settlement"
    );
    force_due(f);
    assert_eq!(refresh_count(f), 1);
    assert!(f.dashboard().refreshing);
    unsafe {
        SendMessageW(f.hwnd, WM_TIMER, WINDOW_SETTLE_TIMER, 0);
    }
    assert_eq!(
        refresh_count(f),
        0,
        "settled drag submitted duplicate refresh"
    );
    complete_refresh(f, &monitors);
    assert_eq!(
        unsafe { GetFocus() },
        track,
        "settled read lost prior keyboard focus"
    );

    // A no-op titlebar enter/exit isn't a completed move.
    unsafe {
        SendMessageW(f.hwnd, WM_ENTERSIZEMOVE, 0, 0);
        SendMessageW(f.hwnd, WM_EXITSIZEMOVE, 0, 0);
        SendMessageW(f.hwnd, WM_TIMER, WINDOW_SETTLE_TIMER, 0);
    }
    assert_eq!(refresh_count(f), 0);
    assert!(f.dashboard().window_refresh_due.is_none());

    // Keyboard snap / maximize / programmatic resizing doesn't necessarily
    // emit EXITSIZEMOVE. Multiple native geometry notifications still coalesce.
    f.resize_client(840, 610);
    f.resize_client(860, 620);
    force_due(f);
    assert_eq!(refresh_count(f), 1);
    complete_refresh(f, &monitors);
    // Moving (not resizing) alone is detected by WM_MOVE.
    let rect = screen_rect(f.hwnd);
    unsafe {
        assert_ne!(
            SetWindowPos(
                f.hwnd,
                null_mut(),
                rect.left + 8,
                rect.top + 8,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE
            ),
            0
        );
    }
    f.pump();
    force_due(f);
    assert_eq!(refresh_count(f), 1);
    complete_refresh(f, &monitors);

    // An older in-flight read is not a refresh after the new move.
    f.click(refresh);
    assert_eq!(refresh_count(f), 1);
    f.resize_client(870, 630);
    force_due(f);
    assert_eq!(refresh_count(f), 0);
    assert!(f.dashboard().window_refresh_waiting);
    assert!(full_control_text(f.dashboard().devices.window_diagnostic).contains("deferred"));
    complete_refresh(f, &monitors);
    assert!(f.dashboard().window_refresh_due.is_some());
    assert!(!f.dashboard().window_refresh_waiting);
    // Let the actual native debounce timer deliver (not a fabricated tick).
    let deadline = Instant::now() + Duration::from_secs(4);
    while !f.dashboard().refreshing && Instant::now() < deadline {
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, f.hwnd, WM_TIMER, WM_TIMER, PM_REMOVE) != 0 {
                if msg.wParam == WINDOW_SETTLE_TIMER {
                    DispatchMessageW(&msg);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(
        f.dashboard().refreshing,
        "real window-settle timer never submitted a deferred refresh"
    );
    assert_eq!(refresh_count(f), 1);
    complete_refresh(f, &monitors);
    assert!(full_control_text(f.dashboard().devices.window_diagnostic).contains("completed"));

    // Loading an unchanged set of capabilities used to block refresh even
    // when no edits were staged. Re-read the same physical device, not stale
    // cached choices, and never issue a mutating command.
    f.tab(Page::Displays);
    let mode_display = f.dashboard().advanced.mode_display;
    f.choose(mode_display, 0);
    let device = f
        .dashboard()
        .selected_mode_target()
        .unwrap()
        .device_name
        .clone();
    let current = crate::layout::DisplayMode {
        width: 1920,
        height: 1080,
        refresh_hz: 60,
        rotation: 0,
    };
    f.event(Event::Modes {
        device_name: device.clone(),
        result: Ok(crate::layout::DisplayModes {
            current,
            available: vec![current],
        }),
    });
    f.resize_client(880, 640);
    force_due(f);
    assert_eq!(refresh_count(f), 1);
    complete_refresh(f, &monitors);
    let commands = f.drain_commands();
    assert_eq!(
        commands
            .iter()
            .filter(|c| matches!(c, Command::ReadModes {device_name, ..} if device_name == &device))
            .count(),
        1
    );
    assert_eq!(commands.len(), 1);
    f.event(Event::Modes {
        device_name: device,
        result: Ok(crate::layout::DisplayModes {
            current,
            available: vec![current],
        }),
    });
    assert!(!f.dashboard().window_refresh_running);
    assert!(f.dashboard().advanced.modes.is_some());
    // Clear the mode result explicitly for the remaining ordinary refresh checks.
    f.click(refresh);
    f.drain_commands();
    complete_refresh(f, &monitors);
    f.tab(Page::Monitors);
    let ddc_display = f.dashboard().advanced.ddc_display;
    let external_index = monitors
        .iter()
        .position(|m| m.connection != "Built-in")
        .unwrap();
    f.choose(ddc_display, external_index);
    let id = monitors[external_index].id.clone();
    let controls = crate::ddc_controls::Controls::default();
    f.event(Event::Ddc {
        id: id.clone(),
        result: Ok(controls.clone()),
    });
    assert!(f.dashboard().advanced.ddc.is_some());
    f.resize_client(885, 645);
    force_due(f);
    assert_eq!(refresh_count(f), 1);
    complete_refresh(f, &monitors);
    let commands = f.drain_commands();
    assert_eq!(
        commands
            .iter()
            .filter(|c| matches!(c, Command::ReadDdc {id: actual} if actual == &id))
            .count(),
        1
    );
    assert_eq!(commands.len(), 1);
    f.event(Event::Ddc {
        id,
        result: Ok(controls),
    });
    assert!(!f.dashboard().window_refresh_running);
    assert!(f.dashboard().advanced.ddc.is_some());
    f.click(refresh);
    f.drain_commands();
    complete_refresh(f, &monitors);

    // Pending slider request: defer without losing or repeating that write.
    let (id, setting, request, percent) = {
        let mut d = f.dashboard_mut();
        let card = &mut d.cards[0];
        let slider = &mut card.sliders[0];
        slider.pending = Some((12345, slider.confirmed));
        (
            card.monitor.id.clone(),
            slider.setting,
            12345,
            slider.confirmed,
        )
    };
    f.resize_client(850, 600);
    force_due(f);
    assert_eq!(refresh_count(f), 0);
    assert_eq!(
        f.dashboard().cards[0].sliders[0].pending,
        Some((request, percent))
    );
    f.event(Event::SetResult {
        id,
        setting,
        percent,
        request,
        result: Ok(percent),
    });
    force_due(f);
    assert_eq!(refresh_count(f), 1);
    complete_refresh(f, &monitors);

    // A temporarily busy preview must not get touched; existing preview
    // confirmation/rollback remains authoritative.
    {
        let mut d = f.dashboard_mut();
        d.layout_state = LayoutState::Applying;
    }
    f.resize_client(820, 580);
    force_due(f);
    assert_eq!(refresh_count(f), 0);
    assert!(f.dashboard().layout_state == LayoutState::Applying);
    {
        let mut d = f.dashboard_mut();
        d.layout_state = LayoutState::Idle;
        d.update_arrangement();
    }
    force_due(f);
    assert_eq!(refresh_count(f), 1);
    complete_refresh(f, &monitors);

    // A staged topology choice must survive moving the window. A real
    // selection is cleared only by an explicit refresh or by the user.
    f.tab(Page::Displays);
    let mode = f.dashboard().advanced.topology_mode;
    f.choose(mode, 1);
    f.resize_client(830, 590);
    force_due(f);
    assert_eq!(refresh_count(f), 0);
    assert_eq!(combo_index(mode), Some(1));
    unsafe {
        SendMessageW(mode, CB_SETCURSEL, usize::MAX, 0);
    }
    force_due(f);
    assert_eq!(refresh_count(f), 1);
    complete_refresh(f, &monitors);

    // Minimize/restore does not read while iconic; restoring settles once.
    f.resize_client(815, 570);
    unsafe {
        ShowWindow(f.hwnd, SW_MINIMIZE);
        SendMessageW(f.hwnd, WM_TIMER, WINDOW_SETTLE_TIMER, 0);
    }
    f.pump();
    assert_eq!(refresh_count(f), 0);
    assert!(f.dashboard().window_refresh_due.is_none());
    unsafe {
        ShowWindow(f.hwnd, SW_RESTORE);
    }
    f.pump();
    force_due(f);
    assert_eq!(refresh_count(f), 1);
    complete_refresh(f, &monitors);

    // Hidden/minimized pending timer must not read monitors or peripherals.
    f.resize_client(800, 560);
    assert!(f.dashboard().window_refresh_due.is_some());
    unsafe {
        SendMessageW(f.hwnd, WM_CLOSE, 0, 0);
        SendMessageW(f.hwnd, WM_TIMER, WINDOW_SETTLE_TIMER, 0);
    }
    assert_eq!(refresh_count(f), 0);
    assert!(f.dashboard().window_refresh_due.is_none());
    unsafe {
        ShowWindow(f.hwnd, SW_SHOWNORMAL);
    }
    f.pump();
    f.tab(Page::Devices);
    publish_mock_peripherals(f);
    f.drain_commands();
    f.resize_client(780, 540);
    force_due(f);
    let commands = f.drain_commands();
    assert_eq!(
        commands
            .iter()
            .filter(|c| matches!(c, Command::ReadPeripherals { .. }))
            .count(),
        1
    );
    assert!(!commands.iter().any(|c| matches!(c, Command::Refresh)));
    // Consume the mocked scan so later device/widget tests begin normally.
    publish_mock_peripherals(f);
    f.drain_commands();
    f.tab(Page::Displays);
    f.dashboard_mut().cancel_window_refresh();
    eprintln!(
        "Native window settle regression: drag, move, resize, stale timer, focus, pending write, preview, hidden window, Devices read"
    );
}

// Use an actual native callback host with the widget lane's injected
// mock Shell. No Shell_NotifyIcon or accessibility probing of the real
// taskbar occurs. Exercise the full UI's persisted-selection startup path.
fn verify_widget_hidden_dashboard_lifecycle(f: &Fixture) {
    use crate::taskbar_selection::Selection;
    f.tab(Page::Displays);
    f.drain_commands();
    unsafe {
        SendMessageW(f.hwnd, WM_CLOSE, 0, 0);
    }
    assert_eq!(unsafe { IsWindowVisible(f.hwnd) }, 0);
    let previous_selection = f.dashboard().devices.selection.clone();
    {
        let mut d = f.dashboard_mut();
        assert!(d.taskbar_widget.is_none());
        d.taskbar_widget = Some(
            TaskbarWidget::new_mock_for_test(f.hwnd, SHOW_DEVICES_FROM_WIDGET)
                .expect("native mock callback host"),
        );
        d.mock_battery_enabled = true; // represents already loaded persisted opt-in
        d.devices.selection = Selection::Auto;
        d.update_selection_controls();
        d.update_taskbar_widget();
        d.sync_widget_timer();
        d.sync_peripheral_polling();
        assert!(d.widget_enabled());
        assert!(d.widget_timer_running);
        assert!(
            !d.peripheral_freshness_timer_running,
            "enabled widget already owns the freshness tick"
        );
        assert!(
            d.taskbar_widget
                .as_ref()
                .unwrap()
                .mock_native_registered_for_test(),
            "hidden startup did not register native placeholder icon"
        );
        assert!(
            d.devices.pending.is_some(),
            "hidden widget startup did not request batteries"
        );
    }
    let generation = f.dashboard().devices.pending.unwrap();
    let commands = f.drain_commands();
    assert_eq!(commands.iter().filter(|c| matches!(c, Command::ReadPeripherals {generation: actual} if *actual == generation)).count(), 1);
    f.event(Event::Peripherals {
        generation,
        result: Ok(mock_taskbar_devices()),
    });
    unsafe {
        SendMessageW(f.hwnd, WM_TIMER, WIDGET_TIMER, 0);
    }
    {
        let d = f.dashboard();
        assert!(d.peripheral_reading_fresh());
        assert!(
            d.taskbar_widget
                .as_ref()
                .unwrap()
                .mock_native_registered_for_test()
        );
        assert!(
            full_control_text(d.devices.battery_diagnostic).contains("current battery reading")
        );
    }
    // On a hidden widget, a topology burst is now consumed by its one
    // timer; a queued retired freshness timer must not start another scan.
    f.drain_commands();
    unsafe {
        SendMessageW(f.hwnd, WM_DEVICECHANGE, DEVICE_NODES_CHANGED, 0);
        SendMessageW(f.hwnd, WM_TIMER, PERIPHERAL_FRESHNESS_TIMER, 0);
    }
    assert!(f.dashboard().devices.pending.is_none());
    assert!(f.dashboard().devices.refresh_gate.request_waiting());
    unsafe {
        SendMessageW(f.hwnd, WM_TIMER, WIDGET_TIMER, 0);
    }
    let after_hotplug = f
        .dashboard()
        .devices
        .pending
        .expect("widget tick must consume hotplug");
    assert!(after_hotplug > generation);
    let commands = f.drain_commands();
    assert_eq!(commands.iter().filter(|c| matches!(c,Command::ReadPeripherals {generation} if *generation == after_hotplug)).count(),1);
    f.event(Event::Peripherals {
        generation: after_hotplug,
        result: Ok(mock_taskbar_devices()),
    });
    unsafe {
        SendMessageW(f.hwnd, WM_TIMER, WIDGET_TIMER, 0);
    }
    assert!(
        f.drain_commands()
            .iter()
            .all(|c| !matches!(c, Command::ReadPeripherals { .. }))
    );
    // Restore, minimize, restore, and close: icon registration and polling
    // continue without depending on the dashboard window's visibility.
    unsafe {
        SendMessageW(f.hwnd, SHOW_DASHBOARD, 0, 0);
    }
    f.pump();
    unsafe {
        ShowWindow(f.hwnd, SW_MINIMIZE);
    }
    f.pump();
    assert!(
        f.dashboard()
            .taskbar_widget
            .as_ref()
            .unwrap()
            .mock_native_registered_for_test()
    );
    assert!(f.dashboard().peripheral_interest());
    unsafe {
        ShowWindow(f.hwnd, SW_RESTORE);
    }
    f.pump();
    unsafe {
        SendMessageW(f.hwnd, WM_CLOSE, 0, 0);
    }
    assert!(
        f.dashboard()
            .taskbar_widget
            .as_ref()
            .unwrap()
            .mock_native_registered_for_test()
    );
    unsafe {
        SendMessageW(f.hwnd, SHOW_DASHBOARD, 0, 0);
    }
    f.pump();
    f.tab(Page::Devices);
    assert!(
        f.dashboard()
            .taskbar_widget
            .as_ref()
            .unwrap()
            .mock_native_registered_for_test()
    );
    let button = f.dashboard().devices.taskbar_toggle;
    f.click(button);
    {
        let d = f.dashboard();
        assert!(!d.widget_enabled());
        assert!(!d.widget_timer_running);
        assert!(
            d.peripheral_freshness_timer_running,
            "Devices-only page needs one freshness timer"
        );
        assert!(
            !d.taskbar_widget
                .as_ref()
                .unwrap()
                .mock_native_registered_for_test()
        );
        assert!(full_control_text(d.devices.battery_diagnostic).contains("off"));
    }
    f.tab(Page::Displays);
    {
        let mut d = f.dashboard_mut();
        drop(d.taskbar_widget.take());
        d.devices.selection = previous_selection;
        d.update_selection_controls();
        d.update_widget_status();
        d.cancel_window_refresh();
    }
    f.drain_commands();
    eprintln!(
        "Native widget lifecycle regression: accepted hidden startup, real mock read, minimize/restore, close/reopen, explicit disable"
    );
}

// Exercise the actual native widget class with a synthetic owner, no
// anchor probing or shell manipulation. The pure anchor tests independently
// validate safe vacant placement; these tests paint only our own window.
fn verify_mock_taskbar_widget(f: &Fixture) {
    use crate::peripherals::PeripheralSnapshot;
    use crate::taskbar_widget::{HEIGHT_DIP, TaskbarWidget, WIDTH_DIP};
    use crate::theme::{Palette, set_for_test};
    const MOCK_OPEN: u32 = WM_APP + 0x1ab;
    let old = crate::theme::current();
    let old_scale = crate::theme::set_text_scale_for_test(100);
    let screenshot_dir = std::env::var_os("KAJU_UI_SCREENSHOT_DIR").map(std::path::PathBuf::from);
    if let Some(dir) = &screenshot_dir {
        std::fs::create_dir_all(dir).expect("mock widget screenshot directory");
    }
    assert!(
        f.dashboard().taskbar_widget.is_none(),
        "mock dashboard inadvertently created widget"
    );
    assert!(
        f.dashboard().battery_preference.is_none(),
        "mock dashboard read real widget preference"
    );
    let ready = mock_logitech_peripherals(Some(76), None);
    let unknown = mock_logitech_peripherals(None, None);
    let stale = PeripheralSnapshot::failed(Some(&ready), "Mock receiver timed out");
    let states = [
        ("current", ready),
        ("low", mock_logitech_peripherals(Some(12), None)),
        ("empty", mock_logitech_peripherals(Some(0), None)),
        ("full", mock_logitech_peripherals(Some(100), None)),
        ("unknown", unknown),
        ("stale", stale),
    ];
    let palettes = [
        ("light", Palette::light()),
        ("dark", Palette::dark()),
        (
            "high-contrast",
            Palette::contrast_from_colors(
                crate::theme::rgb(0, 0, 0),
                crate::theme::rgb(255, 255, 0),
                crate::theme::rgb(255, 255, 255),
                crate::theme::rgb(0, 0, 0),
            ),
        ),
    ];
    let focus = f.dashboard().advanced.nav[0];
    unsafe {
        SetActiveWindow(f.hwnd);
        SetFocus(focus);
    }
    f.pump();
    assert_eq!(unsafe { GetFocus() }, focus);
    let mut checks = 0;
    for (theme_name, palette) in palettes {
        set_for_test(palette);
        for dpi in [96, 144, 192] {
            for (state, snapshot) in &states {
                let _case = CaseTrace(format!("widget {theme_name}: {state} at {dpi} DPI"));
                let widget = TaskbarWidget::preview_for_test(f.hwnd, MOCK_OPEN, snapshot, dpi)
                    .expect("could not create native widget mock");
                let hwnd = widget.hwnd_for_test();
                let button = widget.button_for_test();
                assert!(!hwnd.is_null() && !button.is_null());
                assert_eq!(unsafe { GetParent(button) }, hwnd);
                let r = client_rect(hwnd);
                assert_eq!(
                    (r.right, r.bottom),
                    (WIDTH_DIP * dpi as i32 / 96, HEIGHT_DIP * dpi as i32 / 96)
                );
                assert_eq!(relative_rect(button, hwnd), (0, 0, r.right, r.bottom));
                use crate::taskbar_anchor::{AnchorFailure, Rect, layout_anchor};
                let px = |d: i32| d * dpi as i32 / 96;
                let rect = |l, t, r, b| Rect {
                    left: px(l),
                    top: px(t),
                    right: px(r),
                    bottom: px(b),
                };
                let monitor = rect(0, 0, 1920, 1080);
                let bar = rect(0, 1032, 1920, 1080);
                let caret = rect(1590, 1038, 1630, 1074);
                let occupied = [
                    rect(800, 1034, 1590 - 4 - WIDTH_DIP - 16, 1078),
                    caret,
                    rect(1640, 1034, 1900, 1078),
                ];
                let placed =
                    layout_anchor(bar, monitor, caret, &occupied, r.right, r.bottom, px(4))
                        .expect("synthetic verified vacant gap should fit widget");
                assert_eq!(placed, rect(1590 - 4 - WIDTH_DIP, 1040, 1586, 1072));
                assert!(
                    bar.contains(placed) && occupied.iter().all(|item| !item.intersects(placed))
                );
                let blocked = [
                    occupied[0],
                    occupied[1],
                    occupied[2],
                    rect(1590 - 4 - WIDTH_DIP - 2, 1034, 1588, 1078),
                ];
                assert_eq!(
                    layout_anchor(bar, monitor, caret, &blocked, r.right, r.bottom, px(4)),
                    Err(AnchorFailure::NoAvailableGap)
                );

                // Show only our test popup at the owner's origin, never on
                // the real taskbar. SWP_NOACTIVATE preserves dashboard focus.
                let owner = screen_rect(f.hwnd);
                unsafe {
                    SetWindowPos(
                        hwnd,
                        null_mut(),
                        owner.left + 16,
                        owner.top + 16,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                    );
                }
                f.pump();
                assert_visible(hwnd);
                assert_visible(button);
                assert!(class_name(button).eq_ignore_ascii_case("Button"));
                assert_eq!(
                    unsafe { GetFocus() },
                    focus,
                    "showing the widget stole dashboard focus"
                );

                let name = msaa_name(button).to_lowercase();
                assert!(
                    name.contains("open devices"),
                    "widget accessible name lacks action: {name}"
                );
                assert!(
                    name.contains(&snapshot.summary().to_lowercase()),
                    "widget accessible name mismatched snapshot: {name}"
                );
                if let Some(level) = snapshot.lowest_connected().and_then(|dev| dev.battery) {
                    assert!(name.contains(&format!("{level}%")));
                } else {
                    assert!(
                        !name.contains('%'),
                        "widget advertises expired or unknown numeric value: {name}"
                    );
                }
                if let Some(dir) = &screenshot_dir {
                    if *state == "current" || dpi == 96 {
                        let path = dir.join(format!(
                            "dashboard-widget-{state}-{dpi}dpi-{theme_name}.bmp"
                        ));
                        capture_client_bmp(hwnd, &path)
                            .expect("native own-HWND widget preview unavailable");
                        eprintln!("Native mock widget preview: {}", path.display());
                    }
                }
                // Real Button BM_CLICK must route to the mock owner's private
                // message, not activate any OS taskbar or other process.
                unsafe {
                    SendMessageW(button, BM_CLICK, 0, 0);
                    let mut msg = MSG::default();
                    assert_ne!(
                        PeekMessageW(&mut msg, f.hwnd, MOCK_OPEN, MOCK_OPEN, PM_REMOVE),
                        0,
                        "native widget button did not post its Devices action"
                    );
                    assert_eq!(msg.message, MOCK_OPEN);
                    assert_eq!(
                        PeekMessageW(&mut msg, f.hwnd, MOCK_OPEN, MOCK_OPEN, PM_REMOVE),
                        0,
                        "widget click posted duplicate Devices actions"
                    );
                    // Native pointer messages to this test button only. A
                    // canceled press does not open Devices; an intentional
                    // press-release posts exactly one action without focus.
                    let point = (r.right as usize / 2) | ((r.bottom as usize / 2) << 16);
                    SendMessageW(button, WM_LBUTTONDOWN, 1, point as isize);
                    SendMessageW(button, WM_MOUSELEAVE, 0, 0);
                    SendMessageW(button, WM_LBUTTONUP, 0, point as isize);
                    assert_eq!(
                        PeekMessageW(&mut msg, f.hwnd, MOCK_OPEN, MOCK_OPEN, PM_REMOVE),
                        0,
                        "canceled widget press opened the dashboard"
                    );
                    SendMessageW(button, WM_LBUTTONDOWN, 1, point as isize);
                    SendMessageW(button, WM_LBUTTONUP, 0, point as isize);
                    assert_ne!(
                        PeekMessageW(&mut msg, f.hwnd, MOCK_OPEN, MOCK_OPEN, PM_REMOVE),
                        0,
                        "intentional widget pointer release did not open Devices"
                    );
                    assert_eq!(
                        PeekMessageW(&mut msg, f.hwnd, MOCK_OPEN, MOCK_OPEN, PM_REMOVE),
                        0,
                        "widget pointer release posted multiple actions"
                    );
                    assert_eq!(GetFocus(), focus, "widget pointer interaction stole focus");
                }
                drop(widget);
                assert_eq!(
                    unsafe { IsWindow(hwnd) },
                    0,
                    "widget leaked its mock window"
                );
                assert!(f.dashboard().taskbar_widget.is_none());
                checks += 1;
            }
        }
    }
    set_for_test(old);
    crate::theme::set_text_scale_for_test(old_scale);
    f.dashboard().repaint_theme();
    f.pump();
    assert!(
        !f.drain_commands().iter().any(|c| matches!(
            c,
            Command::Set { .. }
                | Command::Arrange { .. }
                | Command::SetDdc { .. }
                | Command::PreviewTopology { .. }
                | Command::ReadPeripherals { .. }
        )),
        "mock widget painting/activation submitted an actual device request"
    );
    eprintln!(
        "Native mock widget checks: {checks} theme/state/DPI combinations; no shell or hardware access"
    );
}

// Render the selected multi-slot strip itself, not another mock glyph
// implementation. Only own HWND + fake data; no actual taskbar anchor.
fn verify_multi_widget_preview(f: &Fixture) {
    use crate::peripherals::{BatterySource, DeviceCategory, PeripheralSnapshot};
    use crate::taskbar_selection::Selection;
    use crate::taskbar_widget::{HEIGHT_DIP, MORE_DIP, TaskbarWidget, WIDTH_DIP};
    use crate::theme::{Palette, set_for_test};
    const MOCK_MULTI_OPEN: u32 = WM_APP + 0x1ac;
    let old_theme = crate::theme::current();
    let old_scale = crate::theme::set_text_scale_for_test(100);
    let mut devices = mock_taskbar_devices().devices;
    for device in &mut devices {
        device.name = format!("Mock {}", device.category.label().to_lowercase());
        if device.category == DeviceCategory::Mouse {
            device.source = BatterySource::LogitechVoltageEstimate;
            device.battery = Some(100);
        }
    }
    let snapshot = PeripheralSnapshot::ready(devices);
    let mut selection = Selection::Custom(Vec::new());
    let mut selections = Vec::new();
    for category in [
        DeviceCategory::Mouse,
        DeviceCategory::Keyboard,
        DeviceCategory::Headset,
        DeviceCategory::Controller,
    ] {
        let device = snapshot
            .devices
            .iter()
            .find(|d| d.category == category)
            .unwrap();
        selection = selection
            .toggled(&snapshot, device)
            .expect("mock selection");
        selections.push(selection.clone());
    }
    assert_eq!(selections[3].entries(&snapshot, true).len(), 4);
    let mut cases = 0;
    let screenshot_dir = std::env::var_os("KAJU_UI_SCREENSHOT_DIR").map(std::path::PathBuf::from);
    if let Some(dir) = &screenshot_dir {
        std::fs::create_dir_all(dir).expect("multi preview directory");
        crate::taskbar_widget::capture_tray_icons_for_test(
            &dir.join("dashboard-native-tray-categories.bmp"),
        )
        .expect("native category icon capture");
    }
    for (theme_name, palette) in [("light", Palette::light()), ("dark", Palette::dark())] {
        set_for_test(palette);
        for dpi in [96, 144, 192] {
            let empty = TaskbarWidget::preview_for_test_selection(
                f.hwnd,
                MOCK_MULTI_OPEN,
                &snapshot,
                &Selection::Custom(Vec::new()),
                dpi,
            )
            .expect("empty custom fixture");
            assert_eq!(unsafe { IsWindowVisible(empty.hwnd_for_test()) }, 0);
            assert_eq!(
                client_rect(empty.hwnd_for_test()).right,
                0,
                "explicit empty picks must not render placeholder"
            );
            drop(empty);
            let cases_iter = [(1, 1), (2, 2), (3, 3), (4, 4), (3, 2)];
            for (total, visible) in cases_iter {
                let _case = CaseTrace(format!(
                    "custom widget {theme_name}: {visible} of {total} @ {dpi} DPI"
                ));
                let picks = &selections[total - 1];
                let widget = TaskbarWidget::preview_for_test_selection_with_limit(
                    f.hwnd,
                    MOCK_MULTI_OPEN,
                    &snapshot,
                    picks,
                    dpi,
                    visible,
                )
                .expect("native chosen devices widget");
                let hwnd = widget.hwnd_for_test();
                let button = widget.button_for_test();
                let r = client_rect(hwnd);
                let width = (visible as i32 * WIDTH_DIP
                    + if visible < total { MORE_DIP } else { 0 })
                    * dpi as i32
                    / 96;
                assert_eq!((r.right, r.bottom), (width, HEIGHT_DIP * dpi as i32 / 96));
                assert_eq!(relative_rect(button, hwnd), (0, 0, r.right, r.bottom));
                assert_eq!(unsafe { GetParent(button) }, hwnd);
                let owner = screen_rect(f.hwnd);
                let focus = unsafe { GetFocus() };
                unsafe {
                    SetWindowPos(
                        hwnd,
                        null_mut(),
                        owner.left + 16,
                        owner.top + 16,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                    );
                }
                f.pump();
                assert_visible(hwnd);
                assert_visible(button);
                assert_eq!(unsafe { GetFocus() }, focus);
                let name = msaa_name(button).to_lowercase();
                assert!(name.contains("open devices"));
                for entry in picks.entries(&snapshot, true) {
                    let label = format!(
                        "{}: {}",
                        entry.name.to_lowercase(),
                        entry.percent.map_or("?".into(), |v| if entry.estimated {
                            format!("estimated ~{v}%")
                        } else {
                            format!("{v}%")
                        })
                    );
                    assert!(
                        name.contains(&label),
                        "custom strip lost selected device/name/value: {label:?} from {name:?}"
                    );
                }
                if visible < total {
                    assert!(
                        name.contains(&format!("showing {visible} of {total}")),
                        "partial strip failed to describe visibility: {name:?}"
                    );
                }
                // Screenshot all categories together and one-, two-, three-
                // slot views. Real ownerdraw paint, never an external UI.
                if dpi == 96 || (dpi == 144 && total == 3 && visible == 3) {
                    if let Some(dir) = &screenshot_dir {
                        let path = dir.join(format!(
                            "dashboard-widget-custom-{visible}-of-{total}-{dpi}dpi-{theme_name}.bmp"
                        ));
                        capture_client_bmp(hwnd, &path).expect("native multi widget capture");
                        eprintln!("Native mock selected widget preview: {}", path.display());
                    }
                }
                if total == 3 && visible == 3 && dpi == 96 {
                    unsafe {
                        SendMessageW(button, BM_CLICK, 0, 0);
                        let mut msg = MSG::default();
                        assert_ne!(
                            PeekMessageW(
                                &mut msg,
                                f.hwnd,
                                MOCK_MULTI_OPEN,
                                MOCK_MULTI_OPEN,
                                PM_REMOVE
                            ),
                            0,
                            "multi-slot native button did not open Devices"
                        );
                        assert_eq!(
                            PeekMessageW(
                                &mut msg,
                                f.hwnd,
                                MOCK_MULTI_OPEN,
                                MOCK_MULTI_OPEN,
                                PM_REMOVE
                            ),
                            0,
                            "multi-slot native button emitted duplicate actions"
                        );
                        assert_eq!(GetFocus(), focus);
                    }
                }
                drop(widget);
                assert_eq!(unsafe { IsWindow(hwnd) }, 0);
                cases += 1;
            }
        }
    }
    set_for_test(old_theme);
    crate::theme::set_text_scale_for_test(old_scale);
    f.dashboard().repaint_theme();
    f.pump();
    assert!(!f.drain_commands().iter().any(|c| matches!(
        c,
        Command::ReadPeripherals { .. }
            | Command::Set { .. }
            | Command::SetDdc { .. }
            | Command::Arrange { .. }
    )));
    eprintln!(
        "Native selected multi widget regression: {cases} theme/DPI/count cases, empty suppressed, source values accessible"
    );
}

// Own-HWND design proof only. All text and data in the screenshot fixture
// originate in deterministic test values above. Never GetDC(NULL), BitBlt
// from the desktop, or capture another process.
// PrintWindow lives in windows-sys' unrelated XPS feature namespace;
// use its documented user32 ABI for this test only, with no new dependency.
#[link(name = "user32")]
unsafe extern "system" {
    #[link_name = "PrintWindow"]
    fn print_own_window(hwnd: HWND, hdc: HDC, flags: u32) -> i32;
}

fn capture_client_bmp(hwnd: HWND, path: &std::path::Path) -> Result<(), String> {
    let r = client_rect(hwnd);
    let (width, height) = (r.right, r.bottom);
    if width < 20 || height < 20 || width > 4096 || height > 4096 {
        return Err(format!("unsupported preview dimension {width}x{height}"));
    }
    unsafe {
        let dc = CreateCompatibleDC(null_mut());
        if dc.is_null() {
            return Err("could not create offscreen memory DC".into());
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = null_mut();
        let bitmap = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        if bitmap.is_null() || bits.is_null() {
            if !bitmap.is_null() {
                DeleteObject(bitmap.cast());
            }
            DeleteDC(dc);
            return Err("could not allocate offscreen DIB".into());
        }
        let old = SelectObject(dc, bitmap.cast());
        if old.is_null() || old as isize == -1 {
            DeleteObject(bitmap.cast());
            DeleteDC(dc);
            return Err("could not select offscreen DIB".into());
        }
        // Distinctive sentinel helps detect unpainted, blank previews.
        let pixel_count = width as usize * height as usize;
        // Do not retain a Rust reference while GDI draws into the DIB.
        std::slice::from_raw_parts_mut(bits.cast::<u32>(), pixel_count).fill(0x00fd02fd);
        const PW_CLIENTONLY: u32 = 1;
        let print_result = print_own_window(hwnd, dc, PW_CLIENTONLY);
        GdiFlush();
        let meaningful = |pixels: &[u32]| {
            let sentinel = pixels
                .iter()
                .filter(|&&pixel| pixel & 0x00ff_ffff == 0x00fd02fd)
                .count();
            let first = pixels[0] & 0x00ff_ffff;
            let varied = pixels
                .iter()
                .filter(|&&pixel| pixel & 0x00ff_ffff != first)
                .count();
            // Body must have some drawn content, not just a uniform surface
            // or sentinel. Rows are bottom-up in this DIB.
            let body = &pixels[pixels.len() / 5..pixels.len() * 4 / 5];
            let body_first = body[0] & 0x00ff_ffff;
            let body_varied = body
                .iter()
                .filter(|&&pixel| pixel & 0x00ff_ffff != body_first)
                .count();
            sentinel * 20 < pixels.len()
                && varied > pixels.len() / 500
                && body_varied > body.len() / 500
        };
        if print_result == 0
            || !meaningful(std::slice::from_raw_parts(bits.cast::<u32>(), pixel_count))
        {
            std::slice::from_raw_parts_mut(bits.cast::<u32>(), pixel_count).fill(0x00fd02fd);
            SendMessageW(
                hwnd,
                WM_PRINT,
                dc as usize,
                (PRF_CLIENT | PRF_ERASEBKGND | PRF_CHILDREN | PRF_CHECKVISIBLE) as isize,
            );
            GdiFlush();
        }
        let raw = std::slice::from_raw_parts(bits.cast::<u32>(), pixel_count);
        let output = if meaningful(raw) {
            let row_bytes = (width as usize * 3 + 3) & !3;
            let image_bytes = row_bytes * height as usize;
            let mut data = Vec::with_capacity(54 + image_bytes);
            data.extend(b"BM");
            data.extend(((54 + image_bytes) as u32).to_le_bytes());
            data.extend(0u32.to_le_bytes());
            data.extend(54u32.to_le_bytes());
            data.extend(40u32.to_le_bytes());
            data.extend(width.to_le_bytes());
            data.extend(height.to_le_bytes());
            data.extend(1u16.to_le_bytes());
            data.extend(24u16.to_le_bytes());
            data.extend(0u32.to_le_bytes()); // BI_RGB
            data.extend((image_bytes as u32).to_le_bytes());
            data.extend([0u8; 16]);
            for row in raw.chunks_exact(width as usize) {
                for &pixel in row {
                    data.extend([pixel as u8, (pixel >> 8) as u8, (pixel >> 16) as u8]);
                }
                data.resize(data.len() + row_bytes - width as usize * 3, 0);
            }
            std::fs::write(path, data).map_err(|error| format!("write preview: {error}"))
        } else {
            Err("PrintWindow/WM_PRINT returned blank or incomplete content".into())
        };
        SelectObject(dc, old);
        DeleteObject(bitmap.cast());
        DeleteDC(dc);
        output
    }
}

fn save_mock_preview(
    f: &Fixture,
    directory: &std::path::Path,
    filename: &str,
    captured: &mut usize,
    unsupported: &mut usize,
) {
    let path = directory.join(filename);
    match capture_client_bmp(f.hwnd, &path) {
        Ok(()) => {
            *captured += 1;
            eprintln!("Native mock design preview: {}", path.display());
        }
        Err(error) => {
            *unsupported += 1;
            eprintln!("CAPTURE_UNAVAILABLE {filename}: {error}");
        }
    }
}

fn scroll_panel_into_preview(f: &Fixture, frame: HWND) {
    let top = relative_rect(frame, f.dashboard().content).1;
    f.dashboard_mut().scroll_to(top.saturating_sub(8));
    f.pump();
    let viewport = f.dashboard().view;
    let rect = relative_rect(frame, viewport);
    assert!(
        rect.1 >= 0 && rect.1 < client_rect(viewport).bottom,
        "panel is not visible after scrolling to it: {rect:?}"
    );
}

fn capture_design_previews(f: &Fixture) {
    use crate::theme::{Palette, set_for_test};
    let screenshot_dir = std::env::var_os("KAJU_UI_SCREENSHOT_DIR").map(std::path::PathBuf::from);
    if let Some(directory) = &screenshot_dir {
        std::fs::create_dir_all(directory)
            .expect("could not create requested native preview directory");
    }
    let old = crate::theme::current();
    let old_dpi = f.dashboard().dpi;
    let old_client = client_rect(f.hwnd);
    // Use three recognizable mocked screens rather than a stress-test row
    // of eight equally sized displays. Preserve exact physical IDs.
    let preview_monitors = vec![monitor(0), monitor(1), monitor(2)];
    let mut preview_tiles = tiles(&preview_monitors);
    // Laptop in the middle, landscape right and portrait left.
    preview_tiles[0].width = 1920;
    preview_tiles[0].height = 1080;
    preview_tiles[1].x = 1920;
    preview_tiles[1].width = 2560;
    preview_tiles[1].height = 1440;
    preview_tiles[2].x = -1080;
    preview_tiles[2].width = 1080;
    preview_tiles[2].height = 1920;
    let (mock_profiles, disabled_shortcuts) = crate::profiles::mock_profiles_for_ui(&preview_tiles);
    f.tab(Page::Displays);
    if !f.dashboard().refreshing {
        let refresh = f.dashboard().refresh;
        f.click(refresh);
    }
    f.events([
        Event::Topology(Ok({
            let mut topology = mock_topology();
            topology.devices[2].name = "Mock panel 2".into();
            topology.devices[2].active_source =
                topology.devices[2].possible_sources.last().copied();
            topology
        })),
        Event::DisplayMap(Ok(preview_tiles)),
        Event::Monitors(preview_monitors),
        Event::LayoutProfiles(Ok((mock_profiles, disabled_shortcuts))),
        Event::Presets(Ok(vec!["Desk".into(), "Travel".into()])),
    ]);
    set_text(f.dashboard().advanced.preset_name, "");
    let palettes = [
        ("light", Palette::light()),
        ("dark", Palette::dark()),
        (
            "high-contrast",
            Palette::contrast_from_colors(
                crate::theme::rgb(0, 0, 0),
                crate::theme::rgb(255, 255, 0),
                crate::theme::rgb(255, 255, 255),
                crate::theme::rgb(0, 0, 0),
            ),
        ),
    ];
    let mut captured = 0;
    let mut unsupported = 0;
    for (mode, palette) in palettes {
        set_for_test(palette);
        f.dashboard().repaint_theme();
        f.pump();
        assert_eq!(
            crate::theme::current().appearance,
            palette.appearance,
            "native theme override reset unexpectedly"
        );
        for (page, layout, width, height) in [
            (Page::Displays, "regular", 900, 760),
            (Page::Monitors, "compact", 480, 600),
            (Page::Displays, "compact", 480, 600),
            (Page::Monitors, "wide", 1200, 760),
            (Page::Devices, "compact", 480, 600),
            (Page::Devices, "wide", 1200, 760),
            (Page::Displays, "wide", 1200, 760),
            (Page::Displays, "short", 360, 320),
            (Page::Monitors, "short", 360, 320),
            (Page::Devices, "short", 360, 320),
        ] {
            dpi_proxy(f, 96, width, height);
            f.tab(page);
            if page == Page::Devices {
                publish_mock_peripherals(f);
            }
            f.scroll_message(SB_TOP);
            f.pump();
            let d = f.dashboard();
            verify_visible_controls(f.hwnd, 96);
            verify_visible_controls(d.content, 96);
            verify_fields(&d, 96);
            verify_navigation_geometry(&d, f.hwnd);
            if layout == "wide" {
                eprintln!(
                    "Mock wide capture {}: actual client {}×{}, sidebar={}",
                    page_trace(page),
                    client_rect(f.hwnd).right,
                    client_rect(f.hwnd).bottom,
                    d.sidebar
                );
            }
            let track = match page {
                Page::Monitors => Some(d.cards[0].sliders[0].track),
                Page::Displays | Page::Devices => None,
            };
            drop(d);
            if mode == "high-contrast" {
                if let Some(track) = track {
                    let enabled = unsafe { IsWindowEnabled(track) } != 0;
                    if enabled {
                        f.dashboard_mut().reveal_focus(track);
                        unsafe {
                            SetActiveWindow(f.hwnd);
                            SetFocus(track);
                        }
                        f.pump();
                        assert_eq!(unsafe { GetFocus() }, track);
                        msaa_assertion(track, Some(track_value(track)));
                        if layout == "compact" {
                            if let Some(dir) = &screenshot_dir {
                                let name = "monitors";
                                save_mock_preview(
                                    f,
                                    dir,
                                    &format!("dashboard-{name}-focused-high-contrast.bmp"),
                                    &mut captured,
                                    &mut unsupported,
                                );
                            }
                        }
                        unsafe {
                            EnableWindow(track, 0);
                        }
                        f.pump();
                        assert_eq!(unsafe { IsWindowEnabled(track) }, 0);
                        msaa_assertion(track, Some(track_value(track)));
                        if layout == "compact" {
                            if let Some(dir) = &screenshot_dir {
                                let name = "monitors";
                                save_mock_preview(
                                    f,
                                    dir,
                                    &format!("dashboard-{name}-disabled-high-contrast.bmp"),
                                    &mut captured,
                                    &mut unsupported,
                                );
                            }
                        }
                        unsafe {
                            EnableWindow(track, 1);
                        }
                        f.pump();
                        f.scroll_message(SB_TOP);
                    }
                }
            }
            if let Some(dir) = &screenshot_dir {
                let page_name = match page {
                    Page::Displays => "displays",
                    Page::Monitors => "monitors",
                    Page::Devices => "devices",
                };
                let path = dir.join(format!("dashboard-{page_name}-{layout}-{mode}.bmp"));
                match capture_client_bmp(f.hwnd, &path) {
                    Ok(()) => {
                        captured += 1;
                        eprintln!("Native mock design preview: {}", path.display());
                    }
                    Err(error) => {
                        unsupported += 1;
                        eprintln!("CAPTURE_UNAVAILABLE {mode} {page_name}: {error}");
                    }
                }
                if page == Page::Displays && (layout == "wide" || layout == "compact") {
                    let (display, mode_picker, frame, source) = {
                        let d = f.dashboard();
                        let a = &d.advanced;
                        (
                            a.topology_display,
                            a.topology_mode,
                            a.topology_frame,
                            a.topology_source,
                        )
                    };
                    f.choose(display, 2);
                    f.choose(mode_picker, 1);
                    assert_visible(source);
                    f.choose(source, 0);
                    scroll_panel_into_preview(f, frame);
                    save_mock_preview(
                        f,
                        dir,
                        &format!("dashboard-topology-duplicate-{layout}-{mode}.bmp"),
                        &mut captured,
                        &mut unsupported,
                    );
                    f.scroll_message(SB_TOP);
                }
                if page == Page::Devices && layout == "wide" {
                    let generation = refresh_mock_peripheral_read(f);
                    let selection_snapshot = mock_taskbar_devices();
                    f.event(Event::Peripherals {
                        generation,
                        result: Ok(selection_snapshot.clone()),
                    });
                    let mouse_key = selection_snapshot
                        .devices
                        .iter()
                        .find(|d| d.category == crate::peripherals::DeviceCategory::Mouse)
                        .unwrap()
                        .identity();
                    click_device_pick(f, &mouse_key, false);
                    f.scroll_message(SB_TOP);
                    save_mock_preview(
                        f,
                        dir,
                        &format!("dashboard-devices-custom-picks-{mode}.bmp"),
                        &mut captured,
                        &mut unsupported,
                    );
                    let auto = f.dashboard().devices.selection_auto;
                    f.click(auto);
                    let generation = refresh_mock_peripheral_read(f);
                    f.event(Event::Peripherals {
                        generation,
                        result: Ok(mock_batteryhub_peripherals()),
                    });
                    f.scroll_message(SB_TOP);
                    save_mock_preview(
                        f,
                        dir,
                        &format!("dashboard-devices-provider-{mode}.bmp"),
                        &mut captured,
                        &mut unsupported,
                    );
                    // G HUB example is intentionally mocked, not a claim
                    // about the user's installed device or vendor service.
                    let generation = refresh_mock_peripheral_read(f);
                    let mut mouse = mock_taskbar_devices()
                        .devices
                        .into_iter()
                        .find(|d| d.category == crate::peripherals::DeviceCategory::Mouse)
                        .unwrap();
                    mouse.id =
                        "logitech-lightspeed:deadbeef-abcd-0000-0000-123456789abc:1:4087:000123ab"
                            .into();
                    mouse.name = "G903 HERO (mock)".into();
                    mouse.source = crate::peripherals::BatterySource::LogitechVoltageEstimate;
                    mouse.transport = crate::peripherals::Transport::Wireless;
                    mouse.battery = Some(45);
                    mouse.voltage_mv = Some(3790);
                    let mut query = mouse.clone();
                    query.id = format!("g903-model:{}", mouse.id);
                    query.name = "G903 HERO · G HUB (mock query)".into();
                    query.battery = Some(61);
                    query.voltage_mv = None;
                    query.source = crate::peripherals::BatterySource::LogitechGHubQuery;
                    let key = query.identity();
                    let compared =
                        crate::peripherals::PeripheralSnapshot::ready(vec![mouse, query]);
                    f.event(Event::Peripherals {
                        generation,
                        result: Ok(compared),
                    });
                    assert!(device_text(&f.dashboard()).contains("3790 mv (raw)"));
                    let gh = f
                        .dashboard()
                        .devices
                        .cards
                        .iter()
                        .find(|card| card.identity == key)
                        .unwrap()
                        .taskbar_toggle;
                    assert_eq!(full_control_text(gh), "Use G HUB");
                    f.click(gh);
                    assert_eq!(
                        f.dashboard()
                            .devices
                            .selection
                            .entries(&f.dashboard().devices.snapshot, true)[0]
                            .percent,
                        Some(61)
                    );
                    f.scroll_message(SB_BOTTOM);
                    save_mock_preview(
                        f,
                        dir,
                        &format!("dashboard-devices-ghub-compare-{mode}.bmp"),
                        &mut captured,
                        &mut unsupported,
                    );
                    let auto = f.dashboard().devices.selection_auto;
                    f.click(auto);
                    let generation = refresh_mock_peripheral_read(f);
                    f.event(Event::Peripherals {
                        generation,
                        result: Ok(mock_peripherals()),
                    });
                }
                if page == Page::Devices && layout == "compact" {
                    f.scroll_message(SB_BOTTOM);
                    save_mock_preview(
                        f,
                        dir,
                        &format!("dashboard-devices-disconnected-{mode}.bmp"),
                        &mut captured,
                        &mut unsupported,
                    );
                    if mode != "high-contrast" {
                        let generation = refresh_mock_peripheral_read(f);
                        let stale = crate::peripherals::PeripheralSnapshot::failed(
                            Some(&mock_peripherals()),
                            "Mock battery query timeout",
                        );
                        f.event(Event::Peripherals {
                            generation,
                            result: Ok(stale),
                        });
                        f.scroll_message(SB_TOP);
                        save_mock_preview(
                            f,
                            dir,
                            &format!("dashboard-devices-outdated-{mode}.bmp"),
                            &mut captured,
                            &mut unsupported,
                        );
                        let generation = refresh_mock_peripheral_read(f);
                        f.event(Event::Peripherals {
                            generation,
                            result: Ok(mock_peripherals()),
                        });
                    }
                }
            }
        }
        // Deliberately expose the controls below the first viewport. These
        // mock replies are identical to worker replies; no hardware calls.
        if mode != "high-contrast" {
            if let Some(dir) = &screenshot_dir {
                dpi_proxy(f, 96, 900, 830);
                f.tab(Page::Displays);
                let (mode_combo, profile_frame, mode_frame) = {
                    let d = f.dashboard();
                    (
                        d.advanced.mode_display,
                        d.advanced.layout_frame,
                        d.advanced.mode_frame,
                    )
                };
                f.choose(mode_combo, 1);
                let current = crate::layout::DisplayMode {
                    width: 2560,
                    height: 1440,
                    refresh_hz: 60,
                    rotation: 0,
                };
                f.event(Event::Modes {
                    device_name: monitor(1).device_name,
                    result: Ok(crate::layout::DisplayModes {
                        current,
                        available: vec![
                            current,
                            crate::layout::DisplayMode {
                                refresh_hz: 120,
                                ..current
                            },
                            crate::layout::DisplayMode {
                                width: 1920,
                                height: 1080,
                                ..current
                            },
                        ],
                    }),
                });
                assert!(
                    f.dashboard().advanced.modes.is_some(),
                    "preview mode mock was not accepted"
                );
                for (panel, name) in [
                    (profile_frame, "saved-layouts"),
                    (mode_frame, "display-modes"),
                ] {
                    scroll_panel_into_preview(f, panel);
                    save_mock_preview(
                        f,
                        dir,
                        &format!("dashboard-{name}-{mode}.bmp"),
                        &mut captured,
                        &mut unsupported,
                    );
                }
                f.tab(Page::Monitors);
                let (ddc_combo, preset_frame, ddc_frame) = {
                    let d = f.dashboard();
                    (
                        d.advanced.ddc_display,
                        d.advanced.preset_frame,
                        d.advanced.ddc_frame,
                    )
                };
                f.choose(ddc_combo, 1);
                use crate::ddc_controls::{Choice, Controls, Selection};
                f.event(Event::Ddc {
                    id: monitor(1).id,
                    result: Ok(Controls {
                        input: Selection {
                            current: Some(0x0f),
                            choices: vec![
                                Choice {
                                    value: 0x0f,
                                    label: "DisplayPort".into(),
                                },
                                Choice {
                                    value: 0x11,
                                    label: "HDMI".into(),
                                },
                            ],
                        },
                        color: Selection {
                            current: Some(0x05),
                            choices: vec![
                                Choice {
                                    value: 0x05,
                                    label: "6500 K".into(),
                                },
                                Choice {
                                    value: 0x08,
                                    label: "9300 K".into(),
                                },
                            ],
                        },
                    }),
                });
                assert!(
                    f.dashboard().advanced.ddc.is_some(),
                    "preview DDC mock was not accepted"
                );
                for (panel, name) in [
                    (preset_frame, "monitor-presets"),
                    (ddc_frame, "input-and-color"),
                ] {
                    scroll_panel_into_preview(f, panel);
                    save_mock_preview(
                        f,
                        dir,
                        &format!("dashboard-{name}-{mode}.bmp"),
                        &mut captured,
                        &mut unsupported,
                    );
                }
            }
        }
    }
    set_for_test(old);
    f.dashboard().repaint_theme();
    dpi_proxy(f, old_dpi, old_client.right, old_client.bottom);
    f.tab(Page::Displays);
    if screenshot_dir.is_some() {
        eprintln!("Native own-window design captures: {captured} saved, {unsupported} unavailable");
    }
}
