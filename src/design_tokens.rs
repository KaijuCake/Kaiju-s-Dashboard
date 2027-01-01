//! Shared layout/typography metrics in **unscaled logical DIPs**.
//!
//! See docs/UI_DESIGN_SYSTEM.md. The 8-DIP rhythm is a major beat of a single
//! 4-DIP grid, not a second scale. Scale at the native layout/paint boundary.
//! 1/2-DIP strokes and the 14-DIP secondary font are intentional optical
//! exceptions, not alternate spacing grids.

pub const UNIT: i32 = 4;
pub const MICRO: i32 = UNIT;
pub const RELATED: i32 = 2 * UNIT;
pub const ROW_GAP: i32 = 3 * UNIT;
pub const PANEL_INSET: i32 = 4 * UNIT;
pub const GUTTER: i32 = 4 * UNIT;
pub const SECTION_GAP: i32 = 6 * UNIT;
pub const LARGE: i32 = 8 * UNIT;
pub const WINDOW_PAD: i32 = PANEL_INSET;
pub const CONTENT_MAX: i32 = 240 * UNIT;

pub const CONTROL_MIN: i32 = 10 * UNIT;
pub const SLIDER_MIN: i32 = 11 * UNIT;
pub const SLIDER_COMFORT: i32 = 12 * UNIT;
pub const CONTROL_RADIUS: i32 = ROW_GAP;
pub const CARD_RADIUS: i32 = PANEL_INSET;
pub const BORDER: i32 = 1;
pub const FOCUS_BORDER: i32 = 2;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TypeMetric {
    /// Nominal text size in DIPs, not an actual font measurement.
    pub size: i32,
    /// Starting line-box height in DIPs. Layout must expand for real font
    /// metrics, system accessibility settings and wrapped text.
    pub line: i32,
    pub semibold: bool,
}

pub const TITLE: TypeMetric = TypeMetric {
    size: 28,
    line: 36,
    semibold: true,
};
pub const HEADING: TypeMetric = TypeMetric {
    size: 20,
    line: 24,
    semibold: true,
};
pub const BODY: TypeMetric = TypeMetric {
    size: 16,
    line: 24,
    semibold: false,
};
pub const META: TypeMetric = TypeMetric {
    size: 14,
    line: 20,
    semibold: false,
};
pub const VALUE: TypeMetric = TypeMetric {
    size: 16,
    line: 24,
    semibold: true,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spacing_is_one_four_dip_grid() {
        assert_eq!(UNIT, 4);
        for metric in [
            MICRO,
            RELATED,
            ROW_GAP,
            PANEL_INSET,
            GUTTER,
            SECTION_GAP,
            LARGE,
            WINDOW_PAD,
            CONTENT_MAX,
            CONTROL_MIN,
            SLIDER_MIN,
            SLIDER_COMFORT,
            CONTROL_RADIUS,
            CARD_RADIUS,
        ] {
            assert!(metric > 0 && metric % UNIT == 0, "off-grid metric {metric}");
        }
        assert_eq!(
            [MICRO, RELATED, ROW_GAP, PANEL_INSET, SECTION_GAP, LARGE],
            [4, 8, 12, 16, 24, 32]
        );
        assert_eq!(GUTTER, PANEL_INSET);
        assert_eq!(WINDOW_PAD, PANEL_INSET);
    }

    #[test]
    fn component_metrics_preserve_hit_targets_and_focus() {
        assert_eq!([CONTROL_MIN, SLIDER_MIN, SLIDER_COMFORT], [40, 44, 48]);
        assert_eq!([CONTROL_RADIUS, CARD_RADIUS], [12, 16]);
        assert_eq!([BORDER, FOCUS_BORDER], [1, 2]);
        assert_eq!(CONTENT_MAX, 960);
    }

    #[test]
    fn type_metrics_preserve_hierarchy_and_line_rhythm() {
        assert_eq!(
            [TITLE.size, HEADING.size, BODY.size, META.size],
            [28, 20, 16, 14]
        );
        assert_eq!(
            [TITLE.line, HEADING.line, BODY.line, META.line],
            [36, 24, 24, 20]
        );
        assert_eq!(VALUE.size, BODY.size);
        assert_eq!(VALUE.line, BODY.line);
        assert_eq!(
            [
                TITLE.semibold,
                HEADING.semibold,
                BODY.semibold,
                META.semibold,
                VALUE.semibold
            ],
            [true, true, false, false, true]
        );
        for metric in [TITLE, HEADING, BODY, META, VALUE] {
            assert!(metric.line >= metric.size);
            assert_eq!(metric.line % UNIT, 0);
        }
    }
}
