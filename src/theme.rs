//! Dashboard appearance tokens and Windows system-appearance adapter.
//!
//! Source classes: semantic roles and the 4.5:1 normal-text floor come from
//! the Apple Design Skill's `hig/color.md › System colors` and
//! `hig/accessibility.md › Vision` (principles translated to Win32).
//! Colors below are *original Kaiju palette suggestions*, not Apple's system
//! RGB values; their WCAG sRGB contrast is independently computed in tests.
//! The 3:1 relevant-control boundary/focus floor is the WCAG non-text
//! contrast requirement. Decorative map grid and separator lines are not
//! used to convey information. All surfaces are opaque; no faux glass.
//!
//! Windows preference detection uses documented UISettings foreground color
//! and the SPI_GETHIGHCONTRAST / GetSysColor pair. See Microsoft Learn:
//! <https://learn.microsoft.com/windows/apps/desktop/modernize/ui/apply-windows-themes>
//! <https://learn.microsoft.com/windows/win32/winauto/high-contrast-parameter>

use std::cell::Cell;

/// Win32 COLORREF, in 0x00BBGGRR byte order (not a packed CSS RGB hex).
pub const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    r as u32 | ((g as u32) << 8) | ((b as u32) << 16)
}

const fn hex(color: u32) -> u32 {
    rgb((color >> 16) as u8, (color >> 8) as u8, color as u8)
}

/// Named roles instead of one-off RGB literals across owner-drawn surfaces.
/// Contrast themes use the user's real chosen Windows system color pair,
/// not a hardcoded black-and-white approximation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Appearance {
    Light,
    Dark,
    HighContrast,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Palette {
    pub appearance: Appearance,
    pub background: u32,
    pub surface: u32,
    pub raised: u32,
    pub control: u32,
    pub hover: u32,
    pub pressed: u32,
    pub text: u32,
    pub secondary: u32,
    pub disabled_text: u32,
    /// Identifiable input/control outline, not the decorative separator.
    pub border: u32,
    pub separator: u32,
    pub accent: u32,
    pub accent_hover: u32,
    pub accent_pressed: u32,
    pub on_accent: u32,
    pub accent_text: u32,
    /// Focus ring on neutral surfaces; use on_accent inside a filled accent.
    pub focus: u32,
    pub danger: u32,
    pub warning: u32,
    pub success: u32,
    pub map_bg: u32,
    pub map_grid: u32,
    pub map_tile: u32,
    pub map_tile_selected: u32,
    pub map_border: u32,
    pub map_selected_border: u32,
    pub map_primary: u32,
    pub map_invalid: u32,
    pub map_invalid_text: u32,
    pub map_invalid_border: u32,
}

impl Palette {
    /// Quiet, cool paper surfaces and a calibrated deep teal action color;
    /// the monitor map carries the visual identity, not the entire shell.
    pub const fn light() -> Self {
        Self {
            appearance: Appearance::Light,
            background: hex(0xEEF3F5),
            surface: hex(0xFFFFFF),
            raised: hex(0xF7FAFB),
            control: hex(0xF5F8F9),
            hover: hex(0xE5EFF0),
            pressed: hex(0xD5E7E7),
            text: hex(0x172B35),
            secondary: hex(0x465D69),
            disabled_text: hex(0x566B75),
            border: hex(0x687E86),
            separator: hex(0xD4E0E3),
            accent: hex(0x006B68),
            accent_hover: hex(0x005B59),
            accent_pressed: hex(0x004C4B),
            on_accent: hex(0xFFFFFF),
            accent_text: hex(0x005F5D),
            focus: hex(0x006A8E),
            danger: hex(0xA6323C),
            warning: hex(0x895300),
            success: hex(0x17674D),
            map_bg: hex(0xE3EEF1),
            map_grid: hex(0xCCDDE1),
            map_tile: hex(0xF8FCFD),
            map_tile_selected: hex(0xD5EFEF),
            map_border: hex(0x647F8B),
            map_selected_border: hex(0x006F86),
            map_primary: hex(0x005F5D),
            map_invalid: hex(0xFCE8E2),
            map_invalid_text: hex(0x8D3522),
            map_invalid_border: hex(0x9D462E),
        }
    }

    /// The familiar Kaiju desk palette, softer and less neon. A dark label
    /// on the bright accent is intentional (white on this fill fails WCAG).
    pub const fn dark() -> Self {
        Self {
            appearance: Appearance::Dark,
            background: hex(0x101923),
            surface: hex(0x1B2833),
            raised: hex(0x22333F),
            control: hex(0x263944),
            hover: hex(0x304953),
            pressed: hex(0x3A5963),
            text: hex(0xF0F5F7),
            secondary: hex(0xA6B9C3),
            disabled_text: hex(0xACC0CA),
            border: hex(0x91A8B4),
            separator: hex(0x394C57),
            accent: hex(0x63DDD2),
            accent_hover: hex(0x83E5DB),
            accent_pressed: hex(0x42C6BD),
            on_accent: hex(0x10242C),
            accent_text: hex(0x76E4DC),
            focus: hex(0x81E4F0),
            danger: hex(0xFFADA7),
            warning: hex(0xF1BE77),
            success: hex(0x8DE3B5),
            map_bg: hex(0x10212E),
            map_grid: hex(0x243C47),
            map_tile: hex(0x233844),
            map_tile_selected: hex(0x194B52),
            map_border: hex(0x89A6B3),
            map_selected_border: hex(0x79DEE0),
            map_primary: hex(0x9DE8D7),
            map_invalid: hex(0x492C2D),
            map_invalid_text: hex(0xFFC7B7),
            map_invalid_border: hex(0xE28B78),
        }
    }

    /// Windows contrast themes can have varied user-selected colors, so use
    /// the exact system-selected window/text and highlight/highlight-text
    /// pairs. Don't invent low-emphasis grays or decorative grid patterns.
    /// States remain distinct via borders, labels, line styles and native
    /// enabled/disabled/focus semantics, rather than hue alone.
    pub const fn contrast_from_colors(
        background: u32,
        text: u32,
        highlight: u32,
        highlight_text: u32,
    ) -> Self {
        Self {
            appearance: Appearance::HighContrast,
            background,
            surface: background,
            raised: background,
            control: background,
            hover: background,
            pressed: background,
            text,
            secondary: text,
            disabled_text: text,
            border: text,
            separator: text,
            accent: highlight,
            accent_hover: highlight,
            accent_pressed: highlight,
            on_accent: highlight_text,
            accent_text: text,
            focus: text,
            danger: text,
            warning: text,
            success: text,
            map_bg: background,
            map_grid: background,
            map_tile: background,
            map_tile_selected: background,
            map_border: text,
            map_selected_border: text,
            map_primary: text,
            map_invalid: background,
            map_invalid_text: text,
            map_invalid_border: text,
        }
    }

    /// Title bar appearance follows the system even for custom contrast
    /// themes. When HighContrast is active, don't force a DWM titlebar color.
    pub const fn is_dark(self) -> bool {
        match self.appearance {
            Appearance::Light => false,
            Appearance::Dark => true,
            Appearance::HighContrast => !is_light(self.background),
        }
    }
}

/// Microsoft UISettings example uses perceived RGB brightness, not an
/// exact white/black equality check. It works for tinted system themes too.
const fn is_light(color: u32) -> bool {
    let r = color & 0xff;
    let g = (color >> 8) & 0xff;
    let b = (color >> 16) & 0xff;
    (2 * r + 5 * g + b) > 8 * 128
}

thread_local! {
    // All GDI painting happens on the UI thread. This Copy-only cache has no
    // system queries, COM activation, mutex or allocation on the paint path.
    static CURRENT: Cell<Palette> = const { Cell::new(Palette::light()) };
    static TEXT_SCALE_PERCENT: Cell<u32> = const { Cell::new(100) };
}

pub fn current() -> Palette {
    CURRENT.with(Cell::get)
}

/// Windows' accessibility text size is separate from display DPI. The
/// documented UISettings.TextScaleFactor range is 100–225%. Layout may need
/// additional room or scrolling to accommodate it; this is the real cached
/// preference, not a claim every native control already supports that range.
pub fn text_scale_percent() -> u32 {
    TEXT_SCALE_PERCENT.with(Cell::get)
}

#[cfg(any(windows, test))]
fn normalized_text_scale(scale: f64) -> Option<u32> {
    scale
        .is_finite()
        .then(|| (scale.clamp(1.0, 2.25) * 100.0).round() as u32)
}

/// Only changes the in-memory test cache.
#[cfg(test)]
pub fn set_text_scale_for_test(percent: u32) -> u32 {
    TEXT_SCALE_PERCENT.with(|value| value.replace(percent.clamp(100, 225)))
}

/// Scoped in-memory override for synthetic native screenshot/regression
/// tests; never writes the user's Windows preferences.
#[cfg(test)]
pub fn set_for_test(palette: Palette) -> Palette {
    CURRENT.with(|current| current.replace(palette))
}

#[cfg(windows)]
mod system {
    use super::*;
    use std::{cell::RefCell, collections::HashMap, mem::size_of};
    use windows::UI::ViewManagement::{UIColorType, UISettings};
    use windows::Win32::System::WinRT::{RO_INIT_SINGLETHREADED, RoInitialize, RoUninitialize};
    use windows_sys::Win32::{
        Graphics::Gdi::{
            COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_WINDOW, COLOR_WINDOWTEXT, CreateSolidBrush,
            DeleteObject, GetSysColor, GetSysColorBrush, HBRUSH,
        },
        UI::{
            Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW},
            WindowsAndMessaging::{SPI_GETHIGHCONTRAST, SystemParametersInfoW},
        },
    };

    fn contrast_active() -> bool {
        let mut settings = HIGHCONTRASTW {
            cbSize: size_of::<HIGHCONTRASTW>() as u32,
            ..Default::default()
        };
        let ok = unsafe {
            SystemParametersInfoW(
                SPI_GETHIGHCONTRAST,
                settings.cbSize,
                (&mut settings as *mut HIGHCONTRASTW).cast(),
                0,
            )
        };
        ok != 0 && settings.dwFlags & HCF_HIGHCONTRASTON != 0
    }

    fn preferences() -> (Option<bool>, Option<u32>) {
        // The UI is STA. If called by a test/host with an existing apartment,
        // activation may still work even when this STA init is refused.
        // Balance only a successful WinRT initialization.
        let initialized = unsafe { RoInitialize(RO_INIT_SINGLETHREADED).is_ok() };
        let (dark, scale) = match UISettings::new() {
            Ok(settings) => (
                settings
                    .GetColorValue(UIColorType::Foreground)
                    .ok()
                    .map(|c| is_light(rgb(c.R, c.G, c.B))),
                settings
                    .TextScaleFactor()
                    .ok()
                    .and_then(normalized_text_scale),
            ),
            Err(_) => (None, None),
        };
        if initialized {
            unsafe { RoUninitialize() };
        }
        (dark, scale)
    }

    fn system_palette(dark_preference: Option<bool>) -> Palette {
        if contrast_active() {
            return Palette::contrast_from_colors(
                unsafe { GetSysColor(COLOR_WINDOW) },
                unsafe { GetSysColor(COLOR_WINDOWTEXT) },
                unsafe { GetSysColor(COLOR_HIGHLIGHT) },
                unsafe { GetSysColor(COLOR_HIGHLIGHTTEXT) },
            );
        }
        // Classic system colors are the safe fallback on older/unavailable
        // WinRT hosts, not a guessed registry value or forced dark mode.
        let dark =
            dark_preference.unwrap_or_else(|| !is_light(unsafe { GetSysColor(COLOR_WINDOW) }));
        if dark {
            Palette::dark()
        } else {
            Palette::light()
        }
    }

    /// Call before creating windows/classes and on appearance/text-size
    /// setting changes. Returns true if either the palette or text scale
    /// changed. Never call from a draw/WM_CTLCOLOR hot path.
    pub fn refresh_from_system() -> bool {
        let (dark, scale) = preferences();
        let next = system_palette(dark);
        let changed = CURRENT.with(|current| current.replace(next) != next);
        // Keep last successful text scale if the runtime is momentarily
        // unavailable, rather than dropping a user's larger text preference.
        let text_changed = scale.is_some_and(|scale| {
            TEXT_SCALE_PERCENT.with(|current| current.replace(scale) != scale)
        });
        changed || text_changed
    }

    #[derive(Default)]
    struct BrushCache(HashMap<u32, HBRUSH>);
    impl Drop for BrushCache {
        fn drop(&mut self) {
            for handle in self.0.values() {
                unsafe { DeleteObject(*handle) };
            }
        }
    }
    thread_local! {
        // Stable handles for WM_CTLCOLOR until the UI thread exits. Keep
        // previous theme brushes valid through a native control's paint.
        // These are NOT window-class background brushes: class ownership
        // would let Windows delete a cached handle.
        static BRUSHES: RefCell<BrushCache> = RefCell::new(BrushCache::default());
    }

    /// Stable GDI solid brush for a control's WM_CTLCOLOR return value.
    /// Do not register as a class hbrBackground or delete this handle.
    pub fn brush(color: u32) -> HBRUSH {
        BRUSHES.with(|cache| {
            let mut cache = cache.borrow_mut();
            if let Some(&handle) = cache.0.get(&color) {
                return handle;
            }
            let handle = unsafe { CreateSolidBrush(color) };
            if handle.is_null() {
                // The system owns this fallback; don't cache as an owned GDI
                // object or delete it.
                return unsafe { GetSysColorBrush(COLOR_WINDOW) };
            }
            cache.0.insert(color, handle);
            handle
        })
    }
}

#[cfg(windows)]
pub use system::{brush, refresh_from_system};

#[cfg(test)]
pub fn contrast_ratio(a: u32, b: u32) -> f64 {
    fn luminance(color: u32) -> f64 {
        fn linear(byte: u32) -> f64 {
            let s = f64::from(byte & 0xff) / 255.0;
            if s <= 0.04045 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * linear(color) + 0.7152 * linear(color >> 8) + 0.0722 * linear(color >> 16)
    }
    let (l1, l2) = (luminance(a), luminance(b));
    (l1.max(l2) + 0.05) / (l1.min(l2) + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_system_text_preference_and_synthetic_override() {
        assert_eq!(normalized_text_scale(1.0), Some(100));
        assert_eq!(normalized_text_scale(1.35), Some(135));
        assert_eq!(normalized_text_scale(2.25), Some(225));
        assert_eq!(normalized_text_scale(3.0), Some(225));
        assert_eq!(normalized_text_scale(0.0), Some(100));
        assert_eq!(normalized_text_scale(f64::NAN), None);
        assert_eq!(normalized_text_scale(f64::INFINITY), None);
        let previous = set_text_scale_for_test(175);
        assert_eq!(text_scale_percent(), 175);
        assert_eq!(std::thread::spawn(text_scale_percent).join().unwrap(), 100);
        set_text_scale_for_test(previous);
    }
}
