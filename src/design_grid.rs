//! Hardware-free layout geometry. Spacing is defined in device-independent
//! pixels; callers convert once at the current DPI before constructing grids.
//! Accessibility text scaling changes measured minimum widths, not gutters.

use crate::design_tokens;

/// Convenient aliases to the single shared design token source.
pub struct Space;

impl Space {
    pub const BASE: i32 = design_tokens::MICRO;
    pub const INLINE: i32 = design_tokens::RELATED;
    pub const ROW: i32 = design_tokens::ROW_GAP;
    pub const INSET: i32 = design_tokens::PANEL_INSET;
    pub const GROUP: i32 = 5 * design_tokens::UNIT;
    pub const SECTION: i32 = design_tokens::SECTION_GAP;
    pub const MAJOR: i32 = design_tokens::LARGE;
    pub const TITLE: i32 = design_tokens::CONTROL_MIN;
    pub const HEADER: i32 = design_tokens::SLIDER_COMFORT;
    pub const HERO: i32 = 16 * design_tokens::UNIT;
}

/// Horizontal geometry, in pixels and relative to the enclosing row.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Segment {
    pub x: i32,
    pub width: i32,
}

impl Segment {
    pub fn end(self) -> i32 {
        self.x.saturating_add(self.width)
    }
}

/// Stacked spans share horizontal bounds; caller lays out their vertical
/// positions in reading/tab order. Inline spans are disjoint.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FieldRow {
    Inline { field: Segment, action: Segment },
    Stacked { field: Segment, action: Segment },
}

/// 24 columns with proportional tracks and a fixed gutter between spans.
/// Round boundaries, never independently rounded widths: adjacent spans
/// therefore consume every pixel, including an odd-width remainder.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Grid {
    width: i32,
    gutter: i32,
}

impl Grid {
    pub const COLUMNS: u8 = 24;
    pub const MAX_CONTENT_DIP: i32 = design_tokens::CONTENT_MAX;
    pub const REGULAR_GUTTER_DIP: i32 = design_tokens::GUTTER;
    pub const COMPACT_GUTTER_DIP: i32 = design_tokens::RELATED;

    pub fn new(width: i32, gutter: i32) -> Self {
        let width = width.max(0);
        // The normal window minimum readily accommodates 23 gutters.
        // When briefly minimized or squeezed smaller, cap the gutter so
        // no column can become negative or extend outside the parent.
        let gutter = gutter.clamp(0, width / (i32::from(Self::COLUMNS) - 1));
        Self { width, gutter }
    }

    pub fn width(self) -> i32 {
        self.width
    }

    pub fn gutter(self) -> i32 {
        self.gutter
    }

    /// Full-width centered content, respecting both margins and the cap.
    /// At impossible widths return an empty segment rather than overflowing.
    pub fn content_width(viewport: i32, margin: i32, max_width: i32) -> Segment {
        let viewport = viewport.max(0);
        let available = (i64::from(viewport) - 2 * i64::from(margin.max(0))).max(0);
        let width = available.min(i64::from(max_width.max(0))) as i32;
        Segment {
            x: (viewport - width) / 2,
            width,
        }
    }

    fn boundary(self, column: u8) -> i64 {
        (i64::from(self.width) + i64::from(self.gutter)) * i64::from(column)
            / i64::from(Self::COLUMNS)
    }

    /// Half-open columns [start, start+count). Invalid requests are clipped
    /// to the grid. Empty requests have an empty segment at that boundary.
    pub fn span(self, start: u8, count: u8) -> Segment {
        let start = start.min(Self::COLUMNS);
        let end = start.saturating_add(count).min(Self::COLUMNS);
        let x = self.boundary(start).min(i64::from(self.width));
        let right = if start == end {
            x
        } else {
            (self.boundary(end) - i64::from(self.gutter)).clamp(x, i64::from(self.width))
        };
        Segment {
            x: x as i32,
            width: (right - x) as i32,
        }
    }

    /// Prefer a 16/8 field/action split only when both controls' measured
    /// minimum widths fit. Full-width vertical stacking requires no second
    /// horizontal scroll region and keeps the field before its action.
    pub fn split_field(self, min_field: i32, min_action: i32) -> FieldRow {
        let field = self.span(0, 16);
        let action = self.span(16, 8);
        if field.width > 0
            && action.width > 0
            && field.width >= min_field.max(0)
            && action.width >= min_action.max(0)
        {
            FieldRow::Inline { field, action }
        } else {
            let whole = self.span(0, Self::COLUMNS);
            FieldRow::Stacked {
                field: whole,
                action: whole,
            }
        }
    }

    /// Two equal-span cards only when even the narrower one meets its
    /// measured minimum. Otherwise the caller should render one card/row.
    pub fn two_up(self, min_column: i32) -> Option<[Segment; 2]> {
        self.two_up_for(min_column, min_column)
    }

    /// Allow unequal card minima while retaining aligned half-width columns.
    pub fn two_up_for(self, min_left: i32, min_right: i32) -> Option<[Segment; 2]> {
        let left = self.span(0, 12);
        let right = self.span(12, 12);
        if left.width > 0
            && right.width > 0
            && left.width >= min_left.max(0)
            && right.width >= min_right.max(0)
        {
            Some([left, right])
        } else {
            None
        }
    }
}
