//! Platform-independent invalidation policy for the retained map backing image.
//! Moving the HWND or uncovering a region does not invalidate map pixels, while
//! resizing, DPI changes and actual scene/focus changes do.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Extent {
    pub width: i32,
    pub height: i32,
    pub dpi: i32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PaintAction {
    Rebuild,
    Compose,
    CopyDamage,
}

#[derive(Default)]
pub(super) struct PaintPolicy {
    last: Option<(Extent, bool)>,
    dirty: bool,
}

impl PaintPolicy {
    pub fn invalidate(&mut self) {
        self.dirty = true;
    }

    pub fn action(&self, extent: Extent, focused: bool) -> PaintAction {
        match self.last {
            None => PaintAction::Rebuild,
            Some((old, _)) if old != extent => PaintAction::Rebuild,
            Some((_, old_focus)) if self.dirty || old_focus != focused => PaintAction::Compose,
            Some(_) => PaintAction::CopyDamage,
        }
    }

    /// Commit only after both backing surfaces are valid and the scene is
    /// composed. A failed allocation/copy can always fall back to direct paint.
    pub fn composed(&mut self, extent: Extent, focused: bool) {
        self.last = Some((extent, focused));
        self.dirty = false;
    }

    pub fn discard(&mut self) {
        self.last = None;
        self.dirty = true;
    }
}

/// Find the first dot within the visible/clipped region while preserving the
/// grid's fixed origin. The clip may have a negative origin on a scrolled HWND.
pub(super) fn first_dot(start: i32, spacing: i32, visible_min: i32) -> i32 {
    let spacing = spacing.max(1);
    let delta = visible_min.saturating_sub(start).max(0);
    let steps = delta / spacing + i32::from(delta % spacing != 0);
    start.saturating_add(steps.saturating_mul(spacing))
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: Extent = Extent {
        width: 600,
        height: 200,
        dpi: 96,
    };

    #[test]
    fn exposure_and_scroll_reuse_scene_without_rebuilding_grid() {
        let mut policy = PaintPolicy::default();
        assert_eq!(policy.action(BASE, false), PaintAction::Rebuild);
        policy.composed(BASE, false);
        for _ in 0..1000 {
            assert_eq!(policy.action(BASE, false), PaintAction::CopyDamage);
        }
        policy.invalidate();
        assert_eq!(policy.action(BASE, false), PaintAction::Compose);
        policy.composed(BASE, false);
        assert_eq!(policy.action(BASE, true), PaintAction::Compose);
        policy.composed(BASE, true);
        assert_eq!(policy.action(BASE, true), PaintAction::CopyDamage);
    }

    #[test]
    fn dimensions_dpi_and_failed_surfaces_require_rebuild() {
        let mut policy = PaintPolicy::default();
        policy.composed(BASE, false);
        for extent in [
            Extent { width: 550, ..BASE },
            Extent {
                height: 300,
                ..BASE
            },
            Extent { dpi: 144, ..BASE },
        ] {
            assert_eq!(policy.action(extent, false), PaintAction::Rebuild);
        }
        policy.discard();
        assert_eq!(policy.action(BASE, false), PaintAction::Rebuild);
    }

    #[test]
    fn partial_paint_starts_at_next_grid_dot_without_shifting_pattern() {
        assert_eq!(first_dot(8, 16, -10), 8);
        assert_eq!(first_dot(8, 16, 8), 8);
        assert_eq!(first_dot(8, 16, 9), 24);
        assert_eq!(first_dot(8, 16, 24), 24);
        assert_eq!(first_dot(8, 16, 25), 40);
        assert!(first_dot(12, 24, 99) >= 99);
        assert_eq!((first_dot(12, 24, 99) - 12) % 24, 0);
    }
}
