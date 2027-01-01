//! Exercise actual production geometry, independent of Win32/hardware.
#[path = "../src/design_grid.rs"]
mod design_grid;
#[path = "../src/design_tokens.rs"]
#[allow(dead_code)]
mod design_tokens;
#[path = "../src/scroll_geometry.rs"]
#[allow(dead_code)]
mod scroll_geometry;

use design_grid::{FieldRow, Grid, Segment, Space};
use scroll_geometry::dip_to_px;

#[test]
fn spacing_tokens_share_a_single_four_dip_base() {
    assert_eq!(
        [
            Space::BASE,
            Space::INLINE,
            Space::ROW,
            Space::INSET,
            Space::GROUP,
            Space::SECTION,
            Space::MAJOR,
            Space::TITLE,
            Space::HEADER,
            Space::HERO
        ],
        [4, 8, 12, 16, 20, 24, 32, 40, 48, 64]
    );
    assert_eq!(Grid::MAX_CONTENT_DIP, 960);
    assert_eq!(Grid::REGULAR_GUTTER_DIP, 16);
    assert_eq!(Grid::COMPACT_GUTTER_DIP, 8);
}

#[test]
fn centered_content_respects_cap_and_outer_margins() {
    assert_eq!(
        Grid::content_width(1920, 16, 960),
        Segment { x: 480, width: 960 }
    );
    assert_eq!(
        Grid::content_width(481, 16, 960),
        Segment { x: 16, width: 449 }
    );
    assert_eq!(Grid::content_width(9, 16, 960), Segment { x: 4, width: 0 });
    assert_eq!(Grid::content_width(i32::MAX, i32::MAX, i32::MAX).width, 0);
    assert_eq!(Grid::content_width(i32::MIN, 16, 960), Segment::default());
    assert_eq!(Grid::content_width(100, -16, -960).width, 0);
}

#[test]
fn adjacent_spans_have_exact_gutter_and_no_lost_pixels() {
    for width in 0..=1537 {
        for gutter in [0, 8, 16, 24, 32] {
            let grid = Grid::new(width, gutter);
            assert_eq!(grid.width(), width);
            assert_eq!(grid.span(0, 24), Segment { x: 0, width });
            for cut in 1..24 {
                let a = grid.span(0, cut);
                let b = grid.span(cut, 24 - cut);
                assert_eq!(a.x, 0);
                assert!(a.width >= 0 && b.width >= 0);
                assert_eq!(b.x - a.end(), grid.gutter());
                assert_eq!(b.end(), width);
            }
            let widths = (0..24).map(|i| grid.span(i, 1).width);
            assert_eq!(widths.sum::<i32>() + 23 * grid.gutter(), width);
            assert_eq!(grid.span(255, 255), Segment { x: width, width: 0 });
        }
    }
}

#[test]
fn measured_form_minima_drive_stacking() {
    let grid = Grid::new(700, 16);
    let expected = FieldRow::Inline {
        field: grid.span(0, 16),
        action: grid.span(16, 8),
    };
    assert_eq!(grid.split_field(300, 170), expected);
    let whole = grid.span(0, 24);
    // Larger system text requires larger measured minimums; do not make
    // smaller fonts or truncate a caption just to preserve an inline row.
    assert_eq!(
        grid.split_field(300, 250),
        FieldRow::Stacked {
            field: whole,
            action: whole
        }
    );
    let compact = Grid::new(350, 8);
    let whole = compact.span(0, 24);
    assert_eq!(
        compact.split_field(200, 144),
        FieldRow::Stacked {
            field: whole,
            action: whole
        }
    );
    assert!(matches!(
        Grid::new(0, 0).split_field(0, 0),
        FieldRow::Stacked { .. }
    ));
}

#[test]
fn two_up_only_when_both_independent_minimums_fit() {
    let grid = Grid::new(865, 16);
    let [left, right] = grid.two_up(424).unwrap();
    assert_eq!(left.width, 424);
    assert_eq!(right.width, 425);
    assert_eq!(right.x - left.end(), 16);
    assert_eq!(right.end(), 865);
    assert!(grid.two_up(425).is_none());
    assert!(grid.two_up_for(424, 425).is_some());
    assert!(grid.two_up_for(425, 424).is_none());
    assert!(Grid::new(355, 8).two_up(280).is_none());
}

#[test]
fn dpi_conversion_keeps_a_single_shared_pixel_grid() {
    for dpi in [96, 120, 144, 168, 192, 216, 240, 288, 384] {
        let viewport = dip_to_px(1001, dpi);
        let margin = dip_to_px(Space::INSET, dpi);
        let max_width = dip_to_px(Grid::MAX_CONTENT_DIP, dpi);
        let gutter = dip_to_px(Grid::REGULAR_GUTTER_DIP, dpi);
        let outer = Grid::content_width(viewport, margin, max_width);
        let grid = Grid::new(outer.width, gutter);
        let halves = grid.two_up(dip_to_px(320, dpi)).unwrap();
        assert_eq!(halves[0].end() + gutter, halves[1].x);
        assert_eq!(halves[1].end(), outer.width);
        assert!(outer.end() + margin <= viewport);
        assert!(matches!(
            grid.split_field(dip_to_px(250, dpi), dip_to_px(145, dpi)),
            FieldRow::Inline { .. }
        ));
    }
}

#[test]
fn extreme_signed_inputs_remain_bounded() {
    for width in [i32::MIN, -1, 0, 1, i32::MAX] {
        for gutter in [i32::MIN, -1, 0, 1, i32::MAX] {
            let grid = Grid::new(width, gutter);
            assert_eq!(grid.span(0, 24).width, width.max(0));
            for start in [0, 1, 12, 23, 24, 255] {
                for count in [0, 1, 12, 24, 255] {
                    let span = grid.span(start, count);
                    assert!(span.x >= 0 && span.width >= 0);
                    assert!(span.end() <= width.max(0));
                }
            }
            let _ = grid.split_field(i32::MAX, i32::MAX);
            let _ = grid.two_up_for(i32::MIN, i32::MAX);
        }
    }
}
