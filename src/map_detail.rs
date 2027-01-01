//! Responsive map annotation and connected-edge cue planning. The desktop
//! geometry is always authoritative; labels adapt to room, never stretch tiles.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Detail {
    Full,
    Compact,
    Number,
    None,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn detail(
    width: i32,
    height: i32,
    line: i32,
    number_line: i32,
    gap: i32,
    number_width: i32,
    compact_width: i32,
    full_width: i32,
) -> Detail {
    if width >= full_width && height >= number_line + 2 * line + 2 * gap {
        Detail::Full
    } else if width >= compact_width && height >= 2 * line + gap {
        Detail::Compact
    } else if width >= number_width && height >= line {
        Detail::Number
    } else {
        Detail::None
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct LogicalRect {
    pub left: i64,
    pub top: i64,
    pub right: i64,
    pub bottom: i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Edge {
    Vertical { x: i64, from: i64, to: i64 },
    Horizontal { y: i64, from: i64, to: i64 },
}

/// Only actual positive-length shared edges are shown as connected. A corner
/// touch, overlap, or physical gap is never represented as a valid joint.
pub(super) fn shared_edge(a: LogicalRect, b: LogicalRect) -> Option<Edge> {
    if a.right == b.left || b.right == a.left {
        let from = a.top.max(b.top);
        let to = a.bottom.min(b.bottom);
        if to > from {
            return Some(Edge::Vertical {
                x: if a.right == b.left { a.right } else { b.right },
                from,
                to,
            });
        }
    }
    if a.bottom == b.top || b.bottom == a.top {
        let from = a.left.max(b.left);
        let to = a.right.min(b.right);
        if to > from {
            return Some(Edge::Horizontal {
                y: if a.bottom == b.top {
                    a.bottom
                } else {
                    b.bottom
                },
                from,
                to,
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_tiles_show_full_details_and_small_tiles_do_not_shrink_type() {
        let style = |w, h, body, heading| detail(w, h, body, heading, 4, 15, 94, 126);
        assert_eq!(style(180, 92, 17, 24), Detail::Full);
        assert_eq!(style(110, 48, 17, 24), Detail::Compact);
        assert_eq!(style(45, 100, 17, 24), Detail::Number);
        assert_eq!(style(180, 28, 17, 24), Detail::Number);
        assert_eq!(style(12, 100, 17, 24), Detail::None);
        // Large system type moves detail out rather than clipping or reducing it.
        assert_eq!(style(180, 92, 34, 48), Detail::Compact);
        assert_eq!(style(180, 64, 34, 48), Detail::Number);
    }

    #[test]
    fn joints_only_for_shared_positive_edges_even_at_negative_coordinates() {
        let a = LogicalRect {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1080,
        };
        let b = LogicalRect {
            left: 0,
            top: 120,
            right: 1080,
            bottom: 2040,
        };
        assert_eq!(
            shared_edge(a, b),
            Some(Edge::Vertical {
                x: 0,
                from: 120,
                to: 1080
            })
        );
        assert_eq!(shared_edge(b, a), shared_edge(a, b));
        let below = LogicalRect {
            left: -1000,
            top: 1080,
            right: 920,
            bottom: 2160,
        };
        assert_eq!(
            shared_edge(a, below),
            Some(Edge::Horizontal {
                y: 1080,
                from: -1000,
                to: 0
            })
        );
        assert_eq!(shared_edge(a, LogicalRect { top: 1080, ..b }), None);
        assert_eq!(shared_edge(a, LogicalRect { left: 1, ..b }), None);
        assert_eq!(shared_edge(a, LogicalRect { left: -1, ..b }), None);
    }
}
