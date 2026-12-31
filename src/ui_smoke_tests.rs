//! Native Windows-only regression smoke through the real Dashboard window
//! procedure and the real common controls. The worker is an in-memory channel:
//! no display configuration, DDC/CI, audio endpoints, registry, profile files,
//! tray icons, global hotkeys or real input injection are used.
//
// Keep one fixture/test on one thread: Win32 class registration, focus and
// message-queue state are thread-affine. This is not a screenshot or a claim
// that the runner's physical hardware has been tested.
use super::*;
use std::cell::{Cell, Ref, RefMut};
use std::sync::mpsc::{Receiver, Sender};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{SetActiveWindow, SetFocus};

struct Fixture {
    hwnd: HWND,
    state: Box<RefCell<Dashboard>>,
    commands: Receiver<Command>,
    events: Sender<Event>,
    old_dpi_context: DPI_AWARENESS_CONTEXT,
}

impl Fixture {
    fn new() -> Self {
        unsafe {
            let old_dpi_context =
                SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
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
                    hbrBackground: CreateSolidBrush(CARD),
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
                Dashboard::new_with_worker(hwnd, None, worker)
                    .expect("could not construct the real Dashboard controls"),
            ));
            SetWindowLongPtrW(
                hwnd,
                GWLP_USERDATA,
                (&*state as *const RefCell<Dashboard>) as isize,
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
            Page::Audio => 2,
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
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            DestroyWindow(self.hwnd);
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

fn audio_endpoints() -> Vec<AudioEndpoint> {
    vec![
        AudioEndpoint {
            id: "mock-a".into(),
            name: "Audio output A".into(),
            volume: 35,
            muted: false,
            is_default: true,
        },
        AudioEndpoint {
            id: "mock-b".into(),
            name: "Audio output B".into(),
            volume: 65,
            muted: false,
            is_default: false,
        },
    ]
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
        Event::DisplayMap(Ok(tiles(&monitors))),
        Event::Monitors(monitors.clone()),
        Event::Presets(Ok(vec!["Desk".into(), "Travel".into()])),
        Event::Audio(Ok(audio_endpoints())),
    ]);

    // Initial page has only the display controls, and both native map and
    // first/second selection combos respond to their real parents.
    let (map, mode_combo, audio_track, first_slider, last_slider, view, content) = {
        let d = f.dashboard();
        assert_eq!(d.cards.len(), 8);
        assert!(d.advanced.page == Page::Displays);
        assert_visible(d.map.hwnd);
        assert_visible(d.advanced.mode_display);
        assert_hidden(d.advanced.audio_track);
        assert_hidden(d.cards[0].sliders[0].track);
        (
            d.map.hwnd,
            d.advanced.mode_display,
            d.advanced.audio_track,
            d.cards[0].sliders[0].track,
            d.cards[6].sliders[0].track,
            d.view,
            d.content,
        )
    };
    assert_eq!(unsafe { GetParent(content) }, view);
    assert_eq!(unsafe { GetParent(map) }, content);
    assert_eq!(unsafe { GetParent(first_slider) }, content);
    assert_eq!(unsafe { GetParent(audio_track) }, content);
    assert_eq!(unsafe { SendMessageW(mode_combo, CB_GETCOUNT, 0, 0) }, 8);

    // Scrolling moves the parent content surface exactly once, not each
    // child. Test 200 rapid direction reversals, and inspect a native child
    // message counter rather than asserting a flaky wall-clock benchmark.
    f.tab(Page::Monitors);
    assert_hidden(map);
    assert_visible(first_slider);
    assert_hidden(audio_track);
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
    }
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

    // The actual playback UI keeps monitor sliders distinct, blocks device
    // selector while a write is pending, and requires explicit re-selection
    // when a speaker is disconnected.
    f.tab(Page::Audio);
    assert_hidden(first_slider);
    assert_visible(audio_track);
    assert_eq!(f.dashboard().scroll, 0);
    let audio_combo = f.dashboard().advanced.audio_device;
    // Tab entry requests a fresh mock list; consume the command and publish it.
    f.drain_commands();
    f.event(Event::Audio(Ok(audio_endpoints())));
    assert_eq!(track_value(audio_track), 35);
    f.choose(audio_combo, 1);
    assert_eq!(track_value(audio_track), 65);
    f.track_to(audio_track, 70);
    let audio = f
        .drain_commands()
        .into_iter()
        .find_map(|c| match c {
            Command::SetAudioVolume {
                id,
                percent,
                request,
            } => Some((id, percent, request)),
            _ => None,
        })
        .expect("native audio slider made no command");
    assert_eq!((&audio.0[..], audio.1), ("mock-b", 70));
    assert_eq!(
        unsafe { IsWindowEnabled(audio_combo) },
        0,
        "device selector enabled during an outstanding volume write"
    );
    f.event(Event::AudioVolume {
        id: audio.0,
        percent: audio.1,
        request: audio.2,
        result: Ok(69),
    });
    assert_eq!(track_value(audio_track), 69);
    f.event(Event::Audio(Ok(vec![audio_endpoints().remove(0)])));
    assert!(
        combo_index(audio_combo).is_none(),
        "disconnected endpoint silently selected another device"
    );
    assert_eq!(unsafe { IsWindowEnabled(audio_track) }, 0);
    f.choose(audio_combo, 0);
    assert_eq!(track_value(audio_track), 35);
    assert_ne!(unsafe { IsWindowEnabled(audio_track) }, 0);

    // Repeat responsive layouts at a narrow client width and a 150%-DPI
    // proxy. Check native option row containment and no hidden-tab leakage.
    f.resize_client(480, 440);
    for page in [Page::Displays, Page::Monitors, Page::Audio] {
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
    assert_hidden(audio_track);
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
    assert_hidden(audio_track);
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
                | Command::SetAudioMute { .. }
        )),
        "smoke test attempted an unintended hardware action"
    );
}
