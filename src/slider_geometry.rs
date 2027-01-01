//! Paint geometry based on the native trackbar's actual thumb/channel bounds.
//! Logical values and hit testing remain native; these are presentation only.

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct BoxRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl BoxRect {
    pub fn width(self) -> i32 {
        self.right.saturating_sub(self.left).max(0)
    }

    pub fn height(self) -> i32 {
        self.bottom.saturating_sub(self.top).max(0)
    }

    pub fn valid(self) -> bool {
        self.width() > 0 && self.height() > 0
    }

    fn intersect(self, other: Self) -> Option<Self> {
        let overlap = Self {
            left: self.left.max(other.left),
            top: self.top.max(other.top),
            right: self.right.min(other.right),
            bottom: self.bottom.min(other.bottom),
        };
        overlap.valid().then_some(overlap)
    }

    pub fn centered_square(self, preferred: i32) -> Self {
        let diameter = preferred.min(self.width()).min(self.height()).max(0);
        let left = self.left.saturating_add((self.width() - diameter) / 2);
        let top = self.top.saturating_add((self.height() - diameter) / 2);
        Self {
            left,
            top,
            right: left.saturating_add(diameter),
            bottom: top.saturating_add(diameter),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct PaintGeometry {
    pub track: BoxRect,
    pub fill: Option<BoxRect>,
    pub knob: BoxRect,
}

/// Zero has no active fill and max fills the full channel. Intermediate
/// values end at the actual thumb center, not a second estimated slider path.
/// The visible thumb never extends outside the native hit target.
#[allow(clippy::too_many_arguments)]
pub(super) fn layout(
    bounds: BoxRect,
    channel: BoxRect,
    native_thumb: BoxRect,
    position: i32,
    min: i32,
    max: i32,
    track_height: i32,
    thumb_size: i32,
) -> Option<PaintGeometry> {
    if !bounds.valid() || !channel.valid() || max <= min || track_height < 1 || thumb_size < 2 {
        return None;
    }
    let hit = native_thumb.intersect(bounds)?;
    if hit.width() < 2 || hit.height() < 2 {
        return None;
    }
    let knob = hit.centered_square(thumb_size);
    let x = knob.left.saturating_add(knob.width() / 2);
    let y = knob.top.saturating_add(knob.height() / 2);
    let height = track_height.min(bounds.height());
    let top = y
        .saturating_sub(height / 2)
        .clamp(bounds.top, bounds.bottom.saturating_sub(height));
    let track = BoxRect {
        left: channel.left.min(x).max(bounds.left),
        top,
        right: channel.right.max(x).min(bounds.right),
        bottom: top.saturating_add(height),
    };
    if !track.valid() {
        return None;
    }
    let fill_end = if position <= min {
        track.left
    } else if position >= max {
        track.right
    } else {
        x.clamp(track.left, track.right)
    };
    let fill = BoxRect {
        right: fill_end,
        ..track
    };
    Some(PaintGeometry {
        track,
        fill: fill.valid().then_some(fill),
        knob,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> BoxRect {
        BoxRect {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn zero_and_max_fill_use_authoritative_endpoint_even_if_channel_extends() {
        let bounds = rect(0, 0, 240, 48);
        let channel = rect(4, 20, 236, 28);
        let min_thumb = rect(0, 4, 24, 44);
        let max_thumb = rect(216, 4, 240, 44);
        let min = layout(bounds, channel, min_thumb, 0, 0, 100, 8, 24).unwrap();
        let max = layout(bounds, channel, max_thumb, 100, 0, 100, 8, 24).unwrap();
        assert_eq!(min.fill, None);
        assert_eq!(max.fill, Some(max.track));
        assert_eq!(min.knob, rect(0, 12, 24, 36));
        assert_eq!(max.knob, rect(216, 12, 240, 36));
        assert_eq!(min.track.height(), 8);
        assert_eq!(max.track.height(), 8);
    }

    #[test]
    fn actual_thumb_center_sets_visual_fill_and_height_not_window_midline() {
        let g = layout(
            rect(0, 0, 260, 60),
            rect(12, 10, 248, 18),
            rect(97, 6, 113, 38), // intentionally not centered in the window
            40,
            0,
            100,
            8,
            24,
        )
        .unwrap();
        assert_eq!(
            g.knob,
            rect(97, 14, 113, 30),
            "visual circle fits the native 16px hit width"
        );
        assert_eq!(g.track, rect(12, 18, 248, 26));
        assert_eq!(g.fill, Some(rect(12, 18, 105, 26)));
    }

    #[test]
    fn high_dpi_and_tiny_controls_stay_clipped_or_leave_native_default() {
        let bounds = rect(0, 0, 640, 96);
        let g = layout(
            bounds,
            rect(24, 44, 616, 52),
            rect(307, 10, 333, 86),
            50,
            0,
            100,
            16,
            48,
        )
        .unwrap();
        assert_eq!(g.knob.width(), 26);
        assert_eq!(g.knob.height(), 26);
        assert_eq!(g.track.height(), 16);
        assert!(
            layout(
                bounds,
                BoxRect::default(),
                rect(0, 0, 20, 20),
                0,
                0,
                100,
                8,
                40
            )
            .is_none()
        );
        assert!(
            layout(
                rect(0, 0, 1, 1),
                rect(0, 0, 1, 1),
                rect(0, 0, 1, 1),
                0,
                0,
                100,
                4,
                20
            )
            .is_none()
        );
        assert!(
            layout(
                bounds,
                rect(10, 10, 20, 20),
                rect(-10, -10, -1, -1),
                0,
                0,
                100,
                4,
                20
            )
            .is_none()
        );
    }

    #[test]
    fn no_secondary_value_interpolation_assumes_percent_range() {
        let bounds = rect(0, 0, 200, 48);
        let channel = rect(10, 22, 190, 26);
        let thumb = rect(60, 14, 80, 34);
        let g = layout(bounds, channel, thumb, 300, -100, 1000, 4, 20).unwrap();
        assert_eq!(g.fill.unwrap().right, 70);
        assert!(layout(bounds, channel, thumb, 1, 100, 100, 4, 20).is_none());
    }
}
