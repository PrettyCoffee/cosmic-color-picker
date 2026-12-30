//! Frozen screenshots of all monitors and their place in the global layout.
//!
//! Wayland describes monitor positions in *logical* pixels: a 4K monitor at
//! 200% scaling is 1920×1080 logical pixels wide. Screenshots are in
//! *physical* pixels. This module converts between the two, so the magnifier
//! can look up pixels across monitor edges even when the monitors use
//! different scales.

/// A frozen screenshot in display orientation. Pixels are `0x00RRGGBB`, row by row.
#[derive(Debug, Clone)]
pub struct Screenshot {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u32>,
}

impl Screenshot {
    /// The pixel at `(x, y)`, or `None` outside the image.
    pub fn get(&self, x: i32, y: i32) -> Option<u32> {
        if x < 0 || y < 0 || x as u32 >= self.width || y as u32 >= self.height {
            return None;
        }
        Some(self.pixels[y as usize * self.width as usize + x as usize])
    }
}

/// A rectangle in global logical coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x as f64
            && y >= self.y as f64
            && x < (self.x + self.w) as f64
            && y < (self.y + self.h) as f64
    }

    pub fn intersects(&self, other: &Rect) -> bool {
        self.x < other.x + other.w
            && other.x < self.x + self.w
            && self.y < other.y + other.h
            && other.y < self.y + self.h
    }
}

/// One monitor: where it is (logical) and what it showed (physical).
#[derive(Debug)]
pub struct Screen {
    pub logical: Rect,
    pub shot: Screenshot,
}

impl Screen {
    /// Physical pixels per logical pixel, horizontally.
    pub fn scale_x(&self) -> f64 {
        self.shot.width as f64 / self.logical.w.max(1) as f64
    }

    /// Physical pixels per logical pixel, vertically.
    pub fn scale_y(&self) -> f64 {
        self.shot.height as f64 / self.logical.h.max(1) as f64
    }

    /// The physical pixel under a surface-local logical position.
    pub fn pixel_at(&self, local_x: f64, local_y: f64) -> (i32, i32) {
        (
            (local_x * self.scale_x()).floor() as i32,
            (local_y * self.scale_y()).floor() as i32,
        )
    }

    /// Surface-local logical position to global logical position.
    pub fn to_global(&self, local_x: f64, local_y: f64) -> (f64, f64) {
        (
            self.logical.x as f64 + local_x,
            self.logical.y as f64 + local_y,
        )
    }
}

/// Looks up the color of physical pixel `(px, py)` of screen `hovered`.
///
/// Pixels outside that screen are found on whichever other screen covers the
/// same spot in the global layout. Gaps between monitors give `None`.
pub fn sample(screens: &[Screen], hovered: usize, px: i32, py: i32) -> Option<u32> {
    let home = &screens[hovered];
    if let Some(color) = home.shot.get(px, py) {
        return Some(color);
    }
    // Center of the pixel in global logical coordinates.
    let gx = home.logical.x as f64 + (px as f64 + 0.5) / home.scale_x();
    let gy = home.logical.y as f64 + (py as f64 + 0.5) / home.scale_y();
    screens
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != hovered)
        .find(|(_, s)| s.logical.contains(gx, gy))
        .and_then(|(_, s)| {
            let (x, y) = s.pixel_at(gx - s.logical.x as f64, gy - s.logical.y as f64);
            s.shot.get(x, y)
        })
}

/// Moves a position by `delta` logical pixels, across monitor edges if needed.
///
/// `pos` is surface-local on screen `hovered`; the result is the new screen
/// and the position on it. Where there is no monitor, movement stops at the edge.
pub fn move_by(
    screens: &[Screen],
    hovered: usize,
    pos: (f64, f64),
    delta: (f64, f64),
) -> (usize, (f64, f64)) {
    let (gx, gy) = screens[hovered].to_global(pos.0 + delta.0, pos.1 + delta.1);
    let index = screens
        .iter()
        .position(|s| s.logical.contains(gx, gy))
        .unwrap_or(hovered);
    let area = &screens[index].logical;
    // Stay just inside the far edge, so there is always a pixel at the
    // position. 1/256 is the precision of Wayland coordinates.
    let clamp = |v: f64, size: i32| v.min(size as f64 - 1.0 / 256.0).max(0.0);
    (
        index,
        (
            clamp(gx - area.x as f64, area.w),
            clamp(gy - area.y as f64, area.h),
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A screenshot whose pixel value encodes its own coordinates: 0x00XXXYYY.
    fn coded_shot(w: u32, h: u32) -> Screenshot {
        let mut pixels = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            for x in 0..w {
                pixels.push((x << 12) | y);
            }
        }
        Screenshot {
            width: w,
            height: h,
            pixels,
        }
    }

    /// Screen A: 100×50 logical at (0, 0), scale 1.
    /// Screen B: 50×50 logical at (100, 10), scale 1.5 (75×75 physical).
    fn two_screens() -> Vec<Screen> {
        vec![
            Screen {
                logical: Rect {
                    x: 0,
                    y: 0,
                    w: 100,
                    h: 50,
                },
                shot: coded_shot(100, 50),
            },
            Screen {
                logical: Rect {
                    x: 100,
                    y: 10,
                    w: 50,
                    h: 50,
                },
                shot: coded_shot(75, 75),
            },
        ]
    }

    #[test]
    fn scale_and_pixel_mapping() {
        let s = two_screens();
        assert_eq!(s[1].scale_x(), 1.5);
        assert_eq!(s[1].pixel_at(10.0, 10.0), (15, 15));
        assert_eq!(s[1].pixel_at(10.9, 0.5), (16, 0));
        assert_eq!(s[1].to_global(1.0, 2.0), (101.0, 12.0));
    }

    #[test]
    fn sample_inside_hovered_screen() {
        let s = two_screens();
        assert_eq!(sample(&s, 0, 7, 3), Some((7 << 12) | 3));
        assert_eq!(sample(&s, 1, 74, 74), Some((74 << 12) | 74));
    }

    #[test]
    fn sample_across_the_seam_with_different_scales() {
        let s = two_screens();
        // Pixel 100 of A (just past its right edge) has its center at global
        // x = 100.5, which is local x 0.5 on B → physical 0.75 → pixel 0.
        // Global y = 20.5 → local 10.5 on B → physical 15.75 → pixel 15.
        assert_eq!(sample(&s, 0, 100, 20), Some(15));
        // And back: pixel -1 of B is global x 99.67 → A pixel 99.
        // B's pixel row 30 → global y = 10 + 30.5 / 1.5 = 30.33 → A row 30.
        assert_eq!(sample(&s, 1, -1, 30), Some((99 << 12) | 30));
    }

    #[test]
    fn sample_in_a_gap_is_none() {
        let s = two_screens();
        // Right of A, above B (B starts at y = 10).
        assert_eq!(sample(&s, 0, 100, 5), None);
        // Left of everything.
        assert_eq!(sample(&s, 0, -1, 5), None);
        // Below A.
        assert_eq!(sample(&s, 0, 10, 50), None);
    }

    #[test]
    fn move_inside_a_screen() {
        let s = two_screens();
        assert_eq!(move_by(&s, 0, (10.0, 10.0), (2.5, -3.0)), (0, (12.5, 7.0)));
    }

    #[test]
    fn move_across_the_seam() {
        let s = two_screens();
        assert_eq!(move_by(&s, 0, (99.0, 20.0), (3.0, 0.0)), (1, (2.0, 10.0)));
        assert_eq!(move_by(&s, 1, (2.0, 10.0), (-3.0, 0.0)), (0, (99.0, 20.0)));
    }

    #[test]
    fn move_stops_at_outer_edges_and_gaps() {
        let s = two_screens();
        assert_eq!(move_by(&s, 0, (5.0, 5.0), (-20.0, -20.0)), (0, (0.0, 0.0)));
        // Right of A, but above B: stays on A's last pixel column.
        let (index, (x, y)) = move_by(&s, 0, (99.0, 5.0), (10.0, 0.0));
        assert_eq!((index, s[0].pixel_at(x, y)), (0, (99, 5)));
        // Bottom right corner of B: its last physical pixel.
        let (index, (x, y)) = move_by(&s, 1, (40.0, 40.0), (100.0, 100.0));
        assert_eq!((index, s[1].pixel_at(x, y)), (1, (74, 74)));
    }

    #[test]
    fn rect_intersection() {
        let a = Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 50,
        };
        assert!(a.intersects(&Rect {
            x: 90,
            y: 40,
            w: 20,
            h: 20
        }));
        assert!(!a.intersects(&Rect {
            x: 100,
            y: 0,
            w: 20,
            h: 20
        }));
        assert!(!a.intersects(&Rect {
            x: -20,
            y: 0,
            w: 20,
            h: 20
        }));
        assert!(a.contains(0.0, 0.0));
        assert!(!a.contains(100.0, 10.0));
    }
}
