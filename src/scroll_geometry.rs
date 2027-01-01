//! Pure, pixel-based scrolling math shared by native UI and hardware-free
//! tests. A scroll changes just the translated content origin; the layout
//! uses unscrolled coordinates and only reflows for actual size/page changes.

const DEFAULT_DPI: u32 = 96;
const WHEEL_DELTA_UNITS: i64 = 120;
/// SPI_GETWHEELSCROLLLINES returns this value for one screen per detent.
pub const WHEEL_PAGE_SCROLL: u32 = u32::MAX;

fn valid_dpi(dpi: u32) -> i64 {
    i64::from(if dpi == 0 { DEFAULT_DPI } else { dpi })
}

fn bounded_i32(value: i64) -> i32 {
    value.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

/// Convert one signed DIP measurement to pixels (nearest, half away from
/// zero). Use 64-bit intermediates so unusual work-area sizes/DPI cannot
/// overflow the signed coordinates handed to Win32.
pub fn dip_to_px(dip: i32, dpi: u32) -> i32 {
    let scaled = i64::from(dip) * valid_dpi(dpi);
    let rounded = if scaled >= 0 {
        scaled + 48
    } else {
        scaled - 48
    };
    bounded_i32(rounded / 96)
}

/// Round each vertical advance exactly as the native layout does. Scaling
/// the total DIP height once differs at fractional DPI (for example 120/144
/// dpi) when several independently laid-out monitor cards are present.
pub fn scaled_sum(dips: impl IntoIterator<Item = i32>, dpi: u32) -> i32 {
    dips.into_iter()
        .fold(0i32, |sum, dip| sum.saturating_add(dip_to_px(dip, dpi)))
}

/// Rebase an offset when the window moves between DPI-scaled displays without
/// discarding its current logical position. Clamp against new metrics after
/// the viewport and content have been laid out.
pub fn rescale_offset(offset: i32, old_dpi: u32, new_dpi: u32) -> i32 {
    let old = valid_dpi(old_dpi);
    let new = valid_dpi(new_dpi);
    let scaled = i64::from(offset.max(0)) * new;
    bounded_i32((scaled + old / 2) / old)
}

/// Windows' scroll range includes both endpoints. For a nonempty content
/// area of H pixels, nMax = H - 1 and the final legal position is
/// nMax - max(nPage - 1, 0). A zero-height viewport uses a one-pixel logical
/// page so even a temporarily hidden window has a valid SCROLLINFO.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScrollMetrics {
    pub content_px: i32,
    pub viewport_px: i32,
    pub range_max: i32,
    pub page: u32,
    pub max_offset: i32,
}

impl ScrollMetrics {
    pub fn new(content_px: i32, viewport_px: i32) -> Self {
        let content_px = content_px.max(0);
        let viewport_px = viewport_px.max(0);
        let range_max = content_px.saturating_sub(1).max(0);
        let page = viewport_px.max(1).min(content_px.max(1)) as u32;
        let max_offset = range_max.saturating_sub(page as i32 - 1).max(0);
        Self {
            content_px,
            viewport_px,
            range_max,
            page,
            max_offset,
        }
    }

    pub fn clamp(self, offset: i32) -> i32 {
        offset.clamp(0, self.max_offset)
    }

    pub fn scroll_by(self, offset: i32, delta: i32) -> i32 {
        self.clamp(self.clamp(offset).saturating_add(delta))
    }

    /// Preserve a focus target through layout only if it was already revealed.
    /// These bounds are relative to the old viewport, not the scroll canvas.
    /// A partially clipped ordinary control may be intentional manual scroll;
    /// do not force it back into view on a background refresh or resize.
    pub fn focus_is_revealed(self, top: i32, bottom: i32) -> bool {
        if self.viewport_px <= 0 || bottom <= top {
            return false;
        }
        if i64::from(bottom) - i64::from(top) > i64::from(self.viewport_px) {
            top < self.viewport_px && bottom > 0
        } else {
            top >= 0 && bottom <= self.viewport_px
        }
    }

    /// Child bounds in the *unscrolled content's* pixel coordinates, not
    /// viewport coordinates. Keep focus visible with the minimum motion. A
    /// control taller than the viewport cannot fit; if any of it is already
    /// visible, don't ping-pong between its upper and lower edges on repeat
    /// focus notifications. Padding only matters when revealing a clipped
    /// child, so every focus notification doesn't otherwise shift the page.
    pub fn reveal(self, offset: i32, child_top: i32, child_bottom: i32, padding: i32) -> i32 {
        let offset = self.clamp(offset);
        if self.viewport_px == 0 || child_bottom <= child_top || self.max_offset == 0 {
            return offset;
        }
        let top = i64::from(child_top);
        let bottom = i64::from(child_bottom);
        let leading = i64::from(offset);
        let viewport = i64::from(self.viewport_px);
        let trailing = leading + viewport;
        if top >= leading && bottom <= trailing {
            return offset;
        }
        let child_height = bottom - top;
        if child_height > viewport {
            // Oversized: avoid scrolling if already
            // visible. If fully outside the viewport, reveal its near edge.
            if top < trailing && bottom > leading {
                return offset;
            }
            let target = if bottom <= leading {
                bottom - viewport
            } else {
                top
            };
            return self.clamp(bounded_i32(target));
        }
        let padding = i64::from(padding.max(0)).min((viewport - child_height) / 2);
        let target = if top < leading {
            top - padding
        } else {
            bottom - viewport + padding
        };
        self.clamp(bounded_i32(target))
    }
}

/// High-resolution wheel/touchpad input reports fractions of WHEEL_DELTA.
/// Accumulate fractional *pixels*, not whole notches: e.g. ten 12-unit
/// events move the same distance as one 120-unit event but show intermediate
/// motion. The remainder stays strictly within one pixel.
#[derive(Default, Debug)]
pub struct WheelAccumulator {
    remainder: i64,
    pixels_per_detent: i64,
}

impl WheelAccumulator {
    pub fn reset(&mut self) {
        self.remainder = 0;
        self.pixels_per_detent = 0;
    }

    /// `lines` is the live SPI_GETWHEELSCROLLLINES value (0 disables wheel
    /// scroll; UINT_MAX means one page). Large ordinary line counts are capped
    /// at one viewport per detent. Positive Windows wheel deltas scroll up,
    /// and negative deltas scroll down. A blocked direction at either end
    /// discards its fractional residue rather than creating a delayed jump
    /// on the next opposite-direction gesture.
    pub fn apply(
        &mut self,
        delta: i32,
        lines: u32,
        line_px: i32,
        metrics: ScrollMetrics,
        offset: i32,
    ) -> i32 {
        let offset = metrics.clamp(offset);
        if lines == 0 || metrics.viewport_px == 0 || metrics.max_offset == 0 {
            self.reset();
            return offset;
        }
        let page = i64::from(metrics.viewport_px);
        let step = if lines == WHEEL_PAGE_SCROLL {
            page
        } else {
            (i64::from(line_px.max(1)) * i64::from(lines)).min(page)
        };
        if self.pixels_per_detent != step {
            // DPI, viewport or Windows preferences changed; no stale
            // fractional step should survive into the new configuration.
            self.remainder = 0;
            self.pixels_per_detent = step;
        }
        if delta == 0 {
            return offset;
        }
        let accumulated = self.remainder - i64::from(delta) * step;
        let movement = accumulated / WHEEL_DELTA_UNITS;
        self.remainder = accumulated % WHEEL_DELTA_UNITS;
        let desired = i64::from(offset) + movement;
        let next = metrics.clamp(bounded_i32(desired));
        if (next == 0 && accumulated < 0) || (next == metrics.max_offset && accumulated > 0) {
            self.remainder = 0;
        }
        next
    }
}
