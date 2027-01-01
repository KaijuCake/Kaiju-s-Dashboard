//! Original navigation symbols drawn with the active palette at native DPI.
//! No icon font, emoji, bitmap resources, or platform-brand artwork.
use windows_sys::Win32::{
    Foundation::{POINT, RECT},
    Graphics::Gdi::{
        CreatePen, CreateSolidBrush, DeleteObject, Ellipse, GetStockObject, HDC, HGDIOBJ,
        IntersectClipRect, NULL_BRUSH, PS_SOLID, Polygon, Polyline, RestoreDC, RoundRect, SaveDC,
        SelectObject,
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavGlyph {
    Displays,
    Monitors,
    Audio,
    Devices,
}

/// Map a shared 20-unit symbol grid into a centered square. All symbols use
/// the same nominal outline thickness and optical margins. The caller owns
/// DIP sizing and palette selection; there is no second DPI conversion here.
struct Grid {
    x: i32,
    y: i32,
    side: i32,
}
impl Grid {
    fn new(bounds: RECT) -> Option<Self> {
        let width = bounds.right.checked_sub(bounds.left)?;
        let height = bounds.bottom.checked_sub(bounds.top)?;
        let side = width.min(height);
        if side < 8 {
            return None; // no recognizable symbol can fit
        }
        Some(Self {
            x: bounds.left + (width - side) / 2,
            y: bounds.top + (height - side) / 2,
            side,
        })
    }
    fn scaled(&self, unit: i32) -> i32 {
        ((i64::from(unit) * i64::from(self.side) + 10) / 20) as i32
    }
    fn point(&self, x: i32, y: i32) -> POINT {
        POINT {
            x: self.x + self.scaled(x),
            y: self.y + self.scaled(y),
        }
    }
    fn line<const N: usize>(&self, dc: HDC, coords: [(i32, i32); N]) {
        let points = coords.map(|(x, y)| self.point(x, y));
        unsafe { Polyline(dc, points.as_ptr(), N as i32) };
    }
    fn polygon<const N: usize>(&self, dc: HDC, coords: [(i32, i32); N]) {
        let points = coords.map(|(x, y)| self.point(x, y));
        unsafe { Polygon(dc, points.as_ptr(), N as i32) };
    }
    fn rounded(&self, dc: HDC, [x0, y0, x1, y1]: [i32; 4], corner: i32) {
        let a = self.point(x0, y0);
        let b = self.point(x1, y1);
        let corner = self.scaled(corner).max(1);
        unsafe { RoundRect(dc, a.x, a.y, b.x, b.y, corner, corner) };
    }
    fn circle(&self, dc: HDC, [x0, y0, x1, y1]: [i32; 4]) {
        let a = self.point(x0, y0);
        let b = self.point(x1, y1);
        unsafe { Ellipse(dc, a.x, a.y, b.x, b.y) };
    }
}

/// Draw only the symbol inside the provided rectangle. Foreground and
/// background are semantic COLORREF values supplied by the navigation owner.
/// All GDI selections and clipping are restored before owned objects are freed.
pub fn draw(dc: HDC, glyph: NavGlyph, bounds: RECT, foreground: u32, background: u32) {
    let Some(grid) = Grid::new(bounds) else {
        return;
    };
    unsafe {
        let saved = SaveDC(dc);
        if saved == 0 {
            return;
        }
        IntersectClipRect(dc, bounds.left, bounds.top, bounds.right, bounds.bottom);
        // At 20 physical pixels this is a crisp two-pixel optical stroke;
        // on a larger high-DPI canvas it scales proportionally.
        let stroke = ((i64::from(grid.side) * 3 + 20) / 40).max(1) as i32;
        let pen = CreatePen(PS_SOLID, stroke, foreground);
        let brush = CreateSolidBrush(background);
        if !pen.is_null() && !brush.is_null() {
            SelectObject(dc, pen as HGDIOBJ);
            SelectObject(dc, GetStockObject(NULL_BRUSH));
            match glyph {
                NavGlyph::Displays => {
                    // Landscape and portrait panels: the geometry itself
                    // conveys arrangement; neither symbol depends on color.
                    grid.rounded(dc, [1, 3, 12, 12], 3);
                    grid.line(dc, [(7, 12), (7, 15)]);
                    grid.line(dc, [(3, 16), (11, 16)]);
                    grid.rounded(dc, [13, 5, 19, 18], 3);
                    grid.line(dc, [(15, 15), (17, 15)]);
                }
                NavGlyph::Monitors => {
                    // Three clearly different slider positions, with a
                    // background-painted knob making each track interruption
                    // legible on selected, rest and contrast-theme surfaces.
                    for (y, x) in [(4, 7), (10, 14), (16, 6)] {
                        grid.line(dc, [(2, y), (18, y)]);
                        SelectObject(dc, brush as HGDIOBJ);
                        grid.circle(dc, [x - 2, y - 2, x + 3, y + 3]);
                        SelectObject(dc, GetStockObject(NULL_BRUSH));
                    }
                }
                NavGlyph::Audio => {
                    grid.polygon(dc, [(2, 7), (6, 7), (10, 3), (10, 17), (6, 13), (2, 13)]);
                    grid.line(dc, [(13, 6), (15, 8), (15, 12), (13, 14)]);
                    grid.line(dc, [(16, 3), (18, 6), (19, 10), (18, 14), (16, 17)]);
                }
                NavGlyph::Devices => {
                    // A mouse and a small upright battery; distinct from
                    // display arrangement and the control-sliders icon.
                    grid.rounded(dc, [1, 3, 9, 18], 6);
                    grid.line(dc, [(5, 4), (5, 9)]);
                    grid.line(dc, [(2, 10), (8, 10)]);
                    grid.rounded(dc, [12, 6, 18, 16], 2);
                    grid.line(dc, [(14, 4), (16, 4)]);
                    grid.line(dc, [(15, 9), (15, 13)]);
                }
            }
        }
        RestoreDC(dc, saved);
        if !pen.is_null() {
            DeleteObject(pen as HGDIOBJ);
        }
        if !brush.is_null() {
            DeleteObject(brush as HGDIOBJ);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glyph_grid_preserves_center_and_aspect_ratio() {
        let grid = Grid::new(RECT {
            left: 10,
            top: 20,
            right: 50,
            bottom: 40,
        })
        .unwrap();
        assert_eq!((grid.x, grid.y, grid.side), (20, 20, 20));
        let middle = grid.point(10, 10);
        assert_eq!((middle.x, middle.y), (30, 30));
        let grid = Grid::new(RECT {
            left: 0,
            top: 0,
            right: 30,
            bottom: 40,
        })
        .unwrap();
        assert_eq!((grid.x, grid.y, grid.side), (0, 5, 30));
        let middle = grid.point(10, 10);
        assert_eq!((middle.x, middle.y), (15, 20));
    }
    #[test]
    fn too_small_or_invalid_bounds_are_noops() {
        assert!(
            Grid::new(RECT {
                left: 10,
                top: 20,
                right: 17,
                bottom: 40
            })
            .is_none()
        );
        assert!(
            Grid::new(RECT {
                left: 20,
                top: 20,
                right: 10,
                bottom: 40
            })
            .is_none()
        );
    }
}
