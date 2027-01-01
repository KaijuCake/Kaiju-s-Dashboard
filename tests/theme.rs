//! Independently computed WCAG sRGB contrast, from production COLORREF
//! values. No screenshots or estimates, and no system preference changes.
#[path = "../src/theme.rs"]
mod theme;

use theme::*;

fn floor(label: &str, fg: u32, bg: u32, minimum: f64) -> f64 {
    let ratio = contrast_ratio(fg, bg);
    assert!(
        ratio >= minimum,
        "{label}: contrast {ratio:.3}:1 < {minimum:.1}:1"
    );
    ratio
}

fn verify_palette(p: Palette) {
    let mut text_min = 21.0_f64;
    let mut control_min = 21.0_f64;
    for (fg, bg, name) in [
        (p.text, p.background, "text on background"),
        (p.text, p.surface, "text on surface"),
        (p.text, p.raised, "text on raised"),
        (p.text, p.control, "text on control"),
        (p.text, p.hover, "text on hover"),
        (p.text, p.pressed, "text on pressed"),
        (p.secondary, p.background, "secondary on background"),
        (p.secondary, p.surface, "secondary on surface"),
        (p.secondary, p.raised, "secondary on raised"),
        (p.secondary, p.control, "secondary on control"),
        (p.disabled_text, p.control, "disabled on control"),
        (p.disabled_text, p.surface, "disabled on surface"),
        (p.accent_text, p.background, "accent label on background"),
        (p.accent_text, p.surface, "accent label on surface"),
        (p.accent_text, p.raised, "accent label on raised"),
        (p.accent_text, p.control, "accent label on control"),
        (p.on_accent, p.accent, "action text/inner focus"),
        (p.on_accent, p.accent_hover, "hover action text"),
        (p.on_accent, p.accent_pressed, "pressed action text"),
        (p.danger, p.surface, "error text"),
        (p.danger, p.background, "error text on canvas"),
        (p.danger, p.raised, "error text on raised"),
        (p.warning, p.surface, "warning text"),
        (p.warning, p.background, "warning text on canvas"),
        (p.warning, p.raised, "warning text on raised"),
        (p.success, p.surface, "success text"),
        (p.success, p.background, "success text on canvas"),
        (p.success, p.raised, "success text on raised"),
        (p.text, p.map_bg, "map canvas label"),
        (p.secondary, p.map_bg, "map canvas secondary"),
        (p.text, p.map_tile, "map normal label"),
        (p.secondary, p.map_tile, "map detail"),
        (p.text, p.map_tile_selected, "map selected label"),
        (p.secondary, p.map_tile_selected, "map selected detail"),
        (p.map_primary, p.map_tile, "map primary status"),
        (
            p.map_primary,
            p.map_tile_selected,
            "map selected primary status",
        ),
        (
            p.map_invalid_text,
            p.map_invalid,
            "rejected map placement label",
        ),
    ] {
        text_min = text_min.min(floor(name, fg, bg, 4.5));
    }
    for (fg, bg, name) in [
        (p.border, p.background, "control edge on canvas"),
        (p.border, p.surface, "control edge on surface"),
        (p.border, p.control, "control edge against fill"),
        (p.border, p.hover, "control edge against hover"),
        (p.border, p.pressed, "control edge against pressed"),
        (p.focus, p.background, "focus on background"),
        (p.focus, p.surface, "focus on surface"),
        (p.focus, p.control, "focus on control"),
        (p.focus, p.hover, "focus on hovered control"),
        (p.focus, p.pressed, "focus on pressed control"),
        (p.accent, p.background, "action fill on background"),
        (p.accent, p.surface, "action fill on surface"),
        (p.accent, p.control, "active slider fill on track"),
        (p.accent_hover, p.surface, "hover action fill"),
        (p.accent_pressed, p.surface, "pressed action fill"),
        (p.border, p.control, "empty slider affordance"),
        (p.map_border, p.map_bg, "tile border on map"),
        (p.map_border, p.map_tile, "tile border against tile"),
        (
            p.map_selected_border,
            p.map_bg,
            "selected tile outline on map",
        ),
        (
            p.map_selected_border,
            p.map_tile_selected,
            "selected tile outline",
        ),
        (
            p.map_invalid_border,
            p.map_bg,
            "rejected tile outline on map",
        ),
        (
            p.map_invalid_border,
            p.map_invalid,
            "rejected tile outline vs fill",
        ),
    ] {
        control_min = control_min.min(floor(name, fg, bg, 3.0));
    }
    eprintln!(
        "{:?}: minimum text {text_min:.3}:1; control boundary {control_min:.3}:1",
        p.appearance
    );
}

#[test]
fn light_palette_normal_text_control_and_map_contrast() {
    verify_palette(Palette::light());
}

#[test]
fn dark_palette_normal_text_control_and_map_contrast() {
    verify_palette(Palette::dark());
}

#[test]
fn native_high_contrast_mapping_uses_exact_user_color_pairs() {
    let (background, text, highlight, highlight_text) = (
        rgb(0, 0, 0),
        rgb(255, 255, 0),
        rgb(255, 255, 255),
        rgb(0, 0, 0),
    );
    let p = Palette::contrast_from_colors(background, text, highlight, highlight_text);
    assert_eq!(p.appearance, Appearance::HighContrast);
    assert!(p.is_dark());
    assert_eq!(p.background, background);
    assert_eq!(p.surface, background);
    assert_eq!(p.map_grid, background); // no decorative background pattern
    assert_eq!(p.map_tile_selected, background);
    assert_eq!(p.text, text);
    assert_eq!(p.disabled_text, text);
    assert_eq!(p.warning, text);
    assert_eq!(p.focus, text);
    assert_eq!(p.accent, highlight);
    assert_eq!(p.on_accent, highlight_text);
    verify_palette(p);
    // Contrast themes can use a light background too.
    let p = Palette::contrast_from_colors(
        rgb(255, 255, 255),
        rgb(20, 20, 20),
        rgb(0, 0, 100),
        rgb(255, 255, 255),
    );
    assert!(!p.is_dark());
    verify_palette(p);
}

#[test]
fn win32_colour_order_and_reference_contrast_ratios() {
    assert_eq!(rgb(0x12, 0x34, 0x56), 0x00563412);
    assert!((contrast_ratio(rgb(0, 0, 0), rgb(255, 255, 255)) - 21.0).abs() < 1e-10);
    assert_eq!(contrast_ratio(rgb(10, 20, 30), rgb(10, 20, 30)), 1.0);
    let dark = Palette::dark();
    assert!(dark.is_dark());
    assert!(!Palette::light().is_dark());
    // The bright dark-mode fill intentionally needs dark text.
    assert!(contrast_ratio(rgb(255, 255, 255), dark.accent) < 4.5);
    assert!(contrast_ratio(dark.on_accent, dark.accent) > 7.0);
}

#[test]
fn test_override_is_thread_local_and_reversible() {
    let original = current();
    let previous = set_for_test(Palette::dark());
    assert_eq!(previous, original);
    assert_eq!(current(), Palette::dark());
    let separate = std::thread::spawn(current).join().unwrap();
    assert_eq!(separate, Palette::light());
    set_for_test(previous);
    assert_eq!(current(), original);
}

#[cfg(windows)]
#[test]
fn native_appearance_query_and_gdi_brush_cache_without_mutating_settings() {
    // This reads actual UI preference APIs on the Windows CI runner. The
    // WinRT query is optional and must gracefully fall back on a headless or
    // older host. No theme, registry, DPI, or other system setting is changed.
    let (previous, previous_scale) = (current(), text_scale_percent());
    refresh_from_system();
    let native = current();
    assert!((100..=225).contains(&text_scale_percent()));
    match native.appearance {
        Appearance::Light => assert_eq!(native, Palette::light()),
        Appearance::Dark => assert_eq!(native, Palette::dark()),
        Appearance::HighContrast => {
            assert_eq!(native.surface, native.background);
            assert_eq!(native.map_grid, native.background);
        }
    }
    let first = brush(native.surface);
    assert!(!first.is_null());
    assert_eq!(brush(native.surface), first);
    let another = brush(native.control);
    assert!(!another.is_null());
    // Restore only the thread-local test cache (not OS preferences).
    set_for_test(previous);
    set_text_scale_for_test(previous_scale);
}
