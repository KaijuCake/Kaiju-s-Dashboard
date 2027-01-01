//! Real production math, independent of Win32/hardware.
#[path = "../src/scroll_geometry.rs"]
mod scroll_geometry;
use scroll_geometry::*;

#[test]
fn inclusive_win32_range_matches_exact_last_visible_pixel() {
    for content in [0, 1, 2, 99, 100, 101, 499, 500, 501, i32::MAX] {
        for viewport in [0, 1, 2, 99, 100, 500, i32::MAX] {
            let m = ScrollMetrics::new(content, viewport);
            assert!(m.page >= 1);
            assert_eq!(m.range_max, content.saturating_sub(1).max(0));
            assert_eq!(m.max_offset, (content - viewport.max(1)).max(0));
            assert_eq!(m.max_offset, (m.range_max - (m.page as i32 - 1)).max(0));
            assert_eq!(m.clamp(i32::MAX), m.max_offset);
            assert_eq!(m.clamp(-1), 0);
            if content > viewport && viewport > 0 {
                assert_eq!(m.max_offset + viewport, content);
            }
        }
    }
}

#[test]
fn resize_and_page_change_clamp_without_losing_valid_scroll() {
    let previous = ScrollMetrics::new(1200, 300);
    let scroll = previous.clamp(835);
    assert_eq!(scroll, 835);
    assert_eq!(ScrollMetrics::new(1200, 350).clamp(scroll), 835);
    assert_eq!(ScrollMetrics::new(1200, 500).clamp(scroll), 700);
    assert_eq!(ScrollMetrics::new(170, 500).clamp(scroll), 0);
    let collapsed = ScrollMetrics::new(-300, -100);
    assert_eq!(collapsed.clamp(scroll), 0);
    assert_eq!(collapsed.range_max, 0);
}

#[test]
fn wheel_fractional_samples_move_smoothly_and_accumulate_exactly() {
    let metrics = ScrollMetrics::new(3000, 400);
    let mut wheel = WheelAccumulator::default();
    let mut offset = 100;
    let mut positions = Vec::new();
    for _ in 0..12 {
        offset = wheel.apply(-10, 3, 16, metrics, offset);
        positions.push(offset);
    }
    assert_eq!(
        positions,
        vec![104, 108, 112, 116, 120, 124, 128, 132, 136, 140, 144, 148]
    );
    assert_eq!(
        offset,
        WheelAccumulator::default().apply(-120, 3, 16, metrics, 100)
    );
    wheel.reset();
    for _ in 0..120 {
        offset = wheel.apply(1, 3, 16, metrics, offset);
    }
    assert_eq!(offset, 100);
}

#[test]
fn wheel_reversals_and_edges_do_not_create_deferred_jumps() {
    let metrics = ScrollMetrics::new(3000, 400);
    let mut wheel = WheelAccumulator::default();
    let mut offset = 100;
    // Alternate 1-unit ticks; no whole pixel should appear from the residue.
    for _ in 0..120 {
        offset = wheel.apply(-1, 3, 16, metrics, offset);
        offset = wheel.apply(1, 3, 16, metrics, offset);
    }
    assert_eq!(offset, 100);
    wheel.apply(119, 3, 16, metrics, 0);
    assert_eq!(wheel.apply(-3, 3, 16, metrics, 0), 1);
    wheel.reset();
    wheel.apply(-119, 3, 16, metrics, metrics.max_offset);
    assert_eq!(
        wheel.apply(3, 3, 16, metrics, metrics.max_offset),
        metrics.max_offset - 1
    );
}

#[test]
fn windows_user_wheel_preferences_and_page_mode() {
    let metrics = ScrollMetrics::new(2000, 360);
    let mut wheel = WheelAccumulator::default();
    assert_eq!(wheel.apply(-120, 0, 16, metrics, 300), 300);
    assert_eq!(wheel.apply(-120, 1, 16, metrics, 300), 316);
    assert_eq!(wheel.apply(-120, 5, 16, metrics, 300), 380);
    assert_eq!(wheel.apply(-120, WHEEL_PAGE_SCROLL, 16, metrics, 300), 660);
    assert_eq!(wheel.apply(120, 1000000, 16, metrics, 660), 300);
    // Large user setting/message cannot overflow or get the direction wrong.
    assert_eq!(
        wheel.apply(i32::MIN, WHEEL_PAGE_SCROLL, i32::MAX, metrics, 300),
        metrics.max_offset
    );
    assert_eq!(
        wheel.apply(
            i32::MAX,
            WHEEL_PAGE_SCROLL,
            i32::MAX,
            metrics,
            metrics.max_offset
        ),
        0
    );
}

#[test]
fn wheel_remainder_reset_after_dpi_or_settings_change() {
    let metrics = ScrollMetrics::new(3000, 400);
    let mut wheel = WheelAccumulator::default();
    assert_eq!(wheel.apply(-2, 3, 16, metrics, 100), 100); // .8 px
    assert_eq!(wheel.apply(-1, 1, 96, metrics, 100), 100); // must not use earlier .8
    assert_eq!(wheel.apply(0, 1, 96, metrics, 100), 100);
    wheel.reset();
    assert_eq!(wheel.apply(-1, 1, 96, metrics, 100), 100);
    assert_eq!(
        wheel.apply(-120, 3, 16, ScrollMetrics::new(300, 300), 40),
        0
    );
}

#[test]
fn focus_reveal_uses_content_pixels_and_minimum_movement() {
    let m = ScrollMetrics::new(1000, 200);
    assert_eq!(m.reveal(250, 280, 310, 8), 250);
    assert_eq!(m.reveal(250, 240, 265, 8), 232);
    assert_eq!(m.reveal(250, 440, 470, 8), 278);
    assert_eq!(m.reveal(250, 0, 28, 8), 0);
    assert_eq!(m.reveal(250, 972, 1000, 8), 800);
    assert_eq!(m.reveal(250, 270, 269, 8), 250);
    assert_eq!(m.reveal(250, 200, 700, 8), 250); // oversized already visible
    assert_eq!(m.reveal(250, 245, 440, 8), 243); // nearly full height, smaller margin
    assert_eq!(m.reveal(250, 600, 950, 8), 600); // oversized below
    assert_eq!(m.reveal(700, 200, 500, 8), 300); // oversized above
    assert_eq!(m.reveal(300, 200, 500, 8), 300); // no oscillation
}

#[test]
fn dpi_scale_and_per_block_height_rounding_match_native_layout() {
    assert_eq!(dip_to_px(1, 120), 1);
    assert_eq!(dip_to_px(2, 120), 3);
    assert_eq!(dip_to_px(-2, 120), -3);
    assert_eq!(dip_to_px(480, 192), 960);
    assert_eq!(dip_to_px(i32::MAX, u32::MAX), i32::MAX);
    assert_eq!(dip_to_px(i32::MIN, u32::MAX), i32::MIN);
    assert_eq!(dip_to_px(96, 0), 96);
    assert_eq!(scaled_sum([2, 2, 2], 120), 9);
    assert_eq!(dip_to_px(6, 120), 8);
    // A series of independently rounded monitor card rows.
    let rows = [8, 202, 26, 134, 102, 166, 198];
    assert_eq!(
        scaled_sum(rows, 120),
        rows.iter().map(|&d| dip_to_px(d, 120)).sum()
    );
    assert_eq!(rescale_offset(105, 96, 144), 158);
    assert_eq!(rescale_offset(158, 144, 96), 105);
    assert_eq!(rescale_offset(-2, 96, 192), 0);
    assert_eq!(rescale_offset(i32::MAX, 1, u32::MAX), i32::MAX);
}

#[test]
fn scroll_delta_saturates_at_start_end_even_for_bad_thumb_values() {
    let m = ScrollMetrics::new(i32::MAX, 150);
    assert_eq!(m.scroll_by(120, i32::MIN), 0);
    assert_eq!(m.scroll_by(m.max_offset - 5, i32::MAX), m.max_offset);
    assert_eq!(m.scroll_by(-2, 20), 20);
    assert_eq!(m.scroll_by(i32::MAX, -20), m.max_offset - 20);
}

#[test]
fn stress_rapid_wheel_resize_and_focus_preserve_scroll_invariants() {
    let mut random = 0x9e37_79b9_u32;
    let mut draw = || {
        random ^= random << 13;
        random ^= random >> 17;
        random ^= random << 5;
        random
    };
    let mut wheel = WheelAccumulator::default();
    let mut offset = 0;
    let mut old_dpi = 96;
    for i in 0..20_000 {
        let dpi = [96, 120, 144, 168, 192, 240][(draw() % 6) as usize];
        let content = dip_to_px((draw() % 500_000) as i32, dpi);
        let viewport = dip_to_px((draw() % 800) as i32, dpi);
        let metrics = ScrollMetrics::new(content, viewport);
        offset = metrics.clamp(rescale_offset(offset, old_dpi, dpi));
        old_dpi = dpi;
        let delta = (draw() % 500) as i32 - 250;
        let lines = [0, 1, 3, 8, WHEEL_PAGE_SCROLL][(draw() % 5) as usize];
        let before = offset;
        offset = wheel.apply(delta, lines, dip_to_px(16, dpi), metrics, offset);
        assert!((0..=metrics.max_offset).contains(&offset));
        if lines == 0 || viewport == 0 {
            assert_eq!(offset, before);
        }
        let top = (draw() % content.max(1) as u32) as i32;
        let bottom = (top + 1 + (draw() % 500) as i32).min(content);
        let revealed = metrics.reveal(offset, top, bottom, dip_to_px(8, dpi));
        assert!((0..=metrics.max_offset).contains(&revealed));
        // A repeated posted WM_SETFOCUS must not continue moving a page.
        assert_eq!(
            metrics.reveal(revealed, top, bottom, dip_to_px(8, dpi)),
            revealed
        );
        offset = revealed;
        if i % 7 == 0 {
            wheel.reset();
        }
    }
}

#[test]
fn reflow_retains_visible_keyboard_focus_not_manual_scroll() {
    let m = ScrollMetrics::new(1200, 180);
    // Previously revealed focus is retained through breakpoint changes.
    assert!(m.focus_is_revealed(0, 60));
    assert!(m.focus_is_revealed(90, 180));
    // If a user scrolled elsewhere, or clipped an ordinary control while
    // reading a neighboring card, reflow must not pull them back to focus.
    assert!(!m.focus_is_revealed(-1, 59));
    assert!(!m.focus_is_revealed(150, 181));
    assert!(!m.focus_is_revealed(-60, 0));
    assert!(!m.focus_is_revealed(180, 220));
    // Oversized native widgets cannot fit fully. Any intersection is enough
    // to retain them, but an offscreen oversized widget must remain hidden.
    assert!(m.focus_is_revealed(-60, 140));
    assert!(m.focus_is_revealed(20, 380));
    assert!(!m.focus_is_revealed(-400, 0));
    assert!(!m.focus_is_revealed(180, 500));
    assert!(!m.focus_is_revealed(40, 40));
    assert!(!ScrollMetrics::new(1200, 0).focus_is_revealed(-1, 1));
    assert!(m.focus_is_revealed(i32::MIN, i32::MAX));
}
