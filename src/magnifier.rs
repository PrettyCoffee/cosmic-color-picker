//! Draws the round magnifier into a pixel buffer.
//!
//! The magnifier shows the screen pixels around the pointer, each enlarged into
//! a square cell, with a grid between the cells. The center cell is the hovered
//! pixel and gets a contrasting outline. Around the grid is a ring filled with
//! the hovered color. Zooming changes the size of the cells, not of the circle.

/// Size of one enlarged pixel at each zoom level, in logical pixels.
const ZOOM_LEVELS: [f64; 7] = [3.0, 5.0, 7.0, 10.0, 14.0, 20.0, 28.0];
/// The zoom level at startup.
pub const DEFAULT_ZOOM: usize = 3;
/// Number of screen pixels shown across the magnifier at the default zoom.
const DEFAULT_CELLS: i32 = 15;
/// Width of the colored ring, in logical pixels.
const RING_LOGICAL: f64 = 6.0;

/// Shown for cells that are outside every monitor.
const OUTSIDE_COLOR: u32 = 0x00_2a_2a_2a;
const GRID_LINE_COLOR: u32 = 0x00_80_80_80;
const GRID_LINE_ALPHA: f64 = 0.35;
/// Cells smaller than this (in physical pixels) get no grid lines, because the
/// lines would cover too much of the picture.
const GRID_LINE_MIN_CELL: i32 = 6;
const OUTER_EDGE_ALPHA: f64 = 0.75; // black, outside the ring
const INNER_EDGE_ALPHA: f64 = 0.75; // white, between ring and grid

/// The zoom level `steps` further in (positive) or out (negative) from `zoom`.
pub fn zoom_by(zoom: usize, steps: i32) -> usize {
    zoom.saturating_add_signed(steps as isize)
        .min(ZOOM_LEVELS.len() - 1)
}

/// Size of an enlarged pixel compared to the default zoom level.
pub fn magnification(zoom: usize) -> f64 {
    ZOOM_LEVELS[zoom] / ZOOM_LEVELS[DEFAULT_ZOOM]
}

/// Sizes in buffer (physical) pixels for one monitor scale and zoom level.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Geometry {
    /// Size of the square magnifier surface in logical pixels.
    pub logical_size: i32,
    /// Width and height of the buffer in physical pixels.
    pub side: i32,
    /// Diameter of the circle inside the ring in physical pixels.
    pub diameter: i32,
    /// Size of one cell in physical pixels.
    pub cell: i32,
    /// Number of cells across the grid. Odd, so one cell is the exact center.
    /// The grid covers the whole circle, which cuts off its outer cells.
    pub cells: i32,
    /// Width of the colored ring in physical pixels.
    pub ring: i32,
    /// Width of the thin edge lines in physical pixels.
    pub edge: i32,
}

impl Geometry {
    pub fn new(scale: f64, zoom: usize) -> Geometry {
        let scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        let cell_at = |zoom: usize| ((ZOOM_LEVELS[zoom] * scale).round() as i32).max(2);
        // Independent of the zoom level, so the circle keeps its size.
        let diameter = DEFAULT_CELLS * cell_at(DEFAULT_ZOOM);
        let cell = cell_at(zoom);
        // The smallest odd number of cells that covers the circle.
        let cells = (diameter as f64 / cell as f64).ceil() as i32 | 1;
        let edge = (scale.round() as i32).max(1);
        let ring = ((RING_LOGICAL * scale).round() as i32).max(2 * edge + 1);
        // Circle + ring + outer edge on both sides, plus 1 px for antialiasing.
        let needed = diameter + 2 * (ring + edge + 1);
        let logical_size = (needed as f64 / scale).ceil() as i32;
        // round(ceil(n / s) * s) >= n, so the buffer always fits the circle.
        let side = (logical_size as f64 * scale).round() as i32;
        Geometry {
            logical_size,
            side,
            diameter,
            cell,
            cells,
            ring,
            edge,
        }
    }

    fn grid(&self) -> i32 {
        self.cells * self.cell
    }

    /// Top-left corner of the grid inside the buffer. Negative if the grid is larger.
    fn grid_offset(&self) -> i32 {
        (self.side - self.grid()) / 2
    }

    /// Center of the circle (= center of the grid) in buffer pixels.
    fn center(&self) -> f64 {
        self.grid_offset() as f64 + self.grid() as f64 / 2.0
    }
}

/// A clip rectangle in buffer pixels: `x0..x1`, `y0..y1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Clip {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

impl Clip {
    #[cfg(test)]
    pub fn full(side: i32) -> Clip {
        Clip {
            x0: 0,
            y0: 0,
            x1: side,
            y1: side,
        }
    }
}

/// Draws the magnifier into `canvas`: `g.side × g.side` pixels, premultiplied ARGB8888.
///
/// `sample(dx, dy)` returns the screen pixel `dx`, `dy` away from the hovered
/// one, or `None` if there is none there. Pixels outside `clip` stay transparent.
pub fn render(
    canvas: &mut [u8],
    g: &Geometry,
    clip: Clip,
    sample: impl Fn(i32, i32) -> Option<u32>,
) {
    let side = g.side;
    assert!(
        canvas.len() >= (side * side * 4) as usize,
        "canvas too small"
    );

    let half = g.cells / 2;
    let off = g.grid_offset();
    let center = g.center();
    let hovered = sample(0, 0).unwrap_or(OUTSIDE_COLOR);
    let outline = contrast_color(hovered);
    let outline_width = 2 * g.edge;

    let r_grid = g.diameter as f64 / 2.0;
    let r_inner_edge = r_grid + g.edge as f64;
    let r_ring = r_grid + g.ring as f64;
    let r_out = r_ring + g.edge as f64;

    // Center cell, and the band around it that holds its outline.
    let c0 = off + half * g.cell;
    let c1 = c0 + g.cell;

    // Colors of the visible cells, looked up once per cell instead of per pixel.
    let cells: Vec<u32> = (-half..=half)
        .flat_map(|dy| (-half..=half).map(move |dx| (dx, dy)))
        .map(|(dx, dy)| sample(dx, dy).unwrap_or(OUTSIDE_COLOR))
        .collect();

    for y in 0..side {
        for x in 0..side {
            let idx = ((y * side + x) * 4) as usize;
            let px = &mut canvas[idx..idx + 4];
            if x < clip.x0 || x >= clip.x1 || y < clip.y0 || y >= clip.y1 {
                px.copy_from_slice(&[0, 0, 0, 0]);
                continue;
            }

            let dx = x as f64 + 0.5 - center;
            let dy = y as f64 + 0.5 - center;
            let d = (dx * dx + dy * dy).sqrt();

            let (color, alpha) = if d >= r_out + 0.5 {
                (0, 0.0)
            } else if d > r_ring {
                // Dark outer edge, antialiased on the outside.
                (0, OUTER_EDGE_ALPHA * (r_out + 0.5 - d).clamp(0.0, 1.0))
            } else if d > r_inner_edge {
                (hovered, 1.0)
            } else if d > r_grid {
                (mix(hovered, 0x00ff_ffff, INNER_EDGE_ALPHA), 1.0)
            } else {
                let in_band = |v: i32| v >= c0 - outline_width && v < c1 + outline_width;
                let in_cell = |v: i32| v >= c0 && v < c1;
                if in_band(x) && in_band(y) && !(in_cell(x) && in_cell(y)) {
                    (outline, 1.0)
                } else {
                    let gx = x - off;
                    let gy = y - off;
                    // `cells` is indexed from the top-left cell, not from the center.
                    let i = gx.div_euclid(g.cell).clamp(0, g.cells - 1);
                    let j = gy.div_euclid(g.cell).clamp(0, g.cells - 1);
                    let base = cells[(j * g.cells + i) as usize];
                    let on_line = g.cell >= GRID_LINE_MIN_CELL
                        && (gx.rem_euclid(g.cell) == 0 || gy.rem_euclid(g.cell) == 0);
                    if on_line {
                        (mix(base, GRID_LINE_COLOR, GRID_LINE_ALPHA), 1.0)
                    } else {
                        (base, 1.0)
                    }
                }
            };
            px.copy_from_slice(&premultiplied(color, alpha).to_le_bytes());
        }
    }
}

/// Black or white, whichever stands out more against `color`.
fn contrast_color(color: u32) -> u32 {
    let (r, g, b) = channels(color);
    let luminance = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    if luminance > 140.0 {
        0x0000_0000
    } else {
        0x00ff_ffff
    }
}

pub(crate) fn channels(color: u32) -> (f64, f64, f64) {
    (
        ((color >> 16) & 0xff) as f64,
        ((color >> 8) & 0xff) as f64,
        (color & 0xff) as f64,
    )
}

/// `over` painted with `alpha` on top of `base`.
pub(crate) fn mix(base: u32, over: u32, alpha: f64) -> u32 {
    let (br, bg, bb) = channels(base);
    let (or, og, ob) = channels(over);
    let m = |b: f64, o: f64| (b + (o - b) * alpha).round() as u32;
    (m(br, or) << 16) | (m(bg, og) << 8) | m(bb, ob)
}

/// `0xAARRGGBB` with the color channels premultiplied by alpha, as Wayland expects.
fn premultiplied(color: u32, alpha: f64) -> u32 {
    let a = alpha.clamp(0.0, 1.0);
    let (r, g, b) = channels(color);
    let p = |c: f64| (c * a).round() as u32;
    ((a * 255.0).round() as u32) << 24 | p(r) << 16 | p(g) << 8 | p(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCALES: [f64; 6] = [1.0, 1.25, 1.5, 1.75, 2.0, 3.0];

    fn pixel(canvas: &[u8], g: &Geometry, x: i32, y: i32) -> u32 {
        let i = ((y * g.side + x) * 4) as usize;
        u32::from_le_bytes(canvas[i..i + 4].try_into().unwrap())
    }

    /// Every screen pixel gets a distinct color from its offset.
    fn coded(dx: i32, dy: i32) -> Option<u32> {
        Some(0x0010_1010 + (((dx + 30) as u32) << 16) + (((dy + 30) as u32) << 8))
    }

    fn draw(
        scale: f64,
        clip: Option<Clip>,
        sample: impl Fn(i32, i32) -> Option<u32>,
    ) -> (Geometry, Vec<u8>) {
        draw_zoomed(scale, DEFAULT_ZOOM, clip, sample)
    }

    fn draw_zoomed(
        scale: f64,
        zoom: usize,
        clip: Option<Clip>,
        sample: impl Fn(i32, i32) -> Option<u32>,
    ) -> (Geometry, Vec<u8>) {
        let g = Geometry::new(scale, zoom);
        let mut canvas = vec![0xAAu8; (g.side * g.side * 4) as usize];
        render(&mut canvas, &g, clip.unwrap_or(Clip::full(g.side)), sample);
        (g, canvas)
    }

    #[test]
    fn geometry_fits_the_circle_at_common_scales() {
        for scale in SCALES {
            let g = Geometry::new(scale, DEFAULT_ZOOM);
            assert_eq!(g.cells, DEFAULT_CELLS);
            assert_eq!(g.grid(), g.diameter);
            let needed = g.diameter + 2 * (g.ring + g.edge + 1);
            assert!(
                g.side >= needed,
                "scale {scale}: side {} < needed {needed}",
                g.side
            );
            assert!((g.side as f64 - g.logical_size as f64 * scale).abs() <= 0.5);
        }
    }

    #[test]
    fn zoom_changes_the_cells_but_not_the_circle() {
        for scale in SCALES {
            let default = Geometry::new(scale, DEFAULT_ZOOM);
            for zoom in 0..ZOOM_LEVELS.len() {
                let g = Geometry::new(scale, zoom);
                assert_eq!(g.side, default.side);
                assert_eq!(g.logical_size, default.logical_size);
                assert_eq!(g.diameter, default.diameter);
                assert_eq!(g.cells % 2, 1);
                assert!(g.grid() >= g.diameter, "scale {scale}, zoom {zoom}");
            }
        }
        let cells = [0, 1, 2, 3, 4, 5, 6].map(|zoom| Geometry::new(1.0, zoom).cells);
        assert_eq!(cells, [51, 31, 23, 15, 11, 9, 7]);
    }

    #[test]
    fn zoom_stops_at_both_ends() {
        assert_eq!(zoom_by(DEFAULT_ZOOM, 1), DEFAULT_ZOOM + 1);
        assert_eq!(zoom_by(DEFAULT_ZOOM, -5), 0);
        assert_eq!(zoom_by(DEFAULT_ZOOM, 50), ZOOM_LEVELS.len() - 1);
        assert_eq!(magnification(DEFAULT_ZOOM), 1.0);
    }

    #[test]
    fn cells_show_the_right_pixels_at_every_zoom() {
        for scale in SCALES {
            for zoom in 0..ZOOM_LEVELS.len() {
                let (g, canvas) = draw_zoomed(scale, zoom, None, coded);
                let mid = g.center() as i32;
                // Not the direct neighbors: the outline covers them when zoomed out.
                for (dx, dy) in [(0, 0), (2, 0), (-2, 0), (0, 2), (0, -2)] {
                    assert_eq!(
                        pixel(&canvas, &g, mid + dx * g.cell, mid + dy * g.cell),
                        0xff00_0000 | coded(dx, dy).unwrap(),
                        "scale {scale}, zoom {zoom}, offset {dx},{dy}"
                    );
                }
            }
        }
    }

    #[test]
    fn center_shows_the_hovered_pixel() {
        let (g, canvas) = draw(1.0, None, coded);
        let mid = (g.center()) as i32;
        assert_eq!(
            pixel(&canvas, &g, mid, mid),
            0xff00_0000 | coded(0, 0).unwrap()
        );
    }

    #[test]
    fn neighbor_cells_show_neighbor_pixels() {
        let (g, canvas) = draw(2.0, None, coded);
        let mid = g.center() as i32;
        // One cell to the right, middle of that cell.
        let right = pixel(&canvas, &g, mid + g.cell, mid);
        assert_eq!(right, 0xff00_0000 | coded(1, 0).unwrap());
        // Two cells up.
        let up = pixel(&canvas, &g, mid, mid - 2 * g.cell);
        assert_eq!(up, 0xff00_0000 | coded(0, -2).unwrap());
    }

    #[test]
    fn ring_has_the_hovered_color() {
        let (g, canvas) = draw(1.0, None, |_, _| Some(0x001e_90ff));
        let mid = g.center();
        let r = g.diameter as f64 / 2.0 + g.edge as f64 + 1.5;
        let x = (mid + r) as i32;
        assert_eq!(pixel(&canvas, &g, x, mid as i32), 0xff1e_90ff);
    }

    #[test]
    fn corners_are_transparent() {
        let (g, canvas) = draw(1.5, None, coded);
        for (x, y) in [
            (0, 0),
            (g.side - 1, 0),
            (0, g.side - 1),
            (g.side - 1, g.side - 1),
        ] {
            assert_eq!(pixel(&canvas, &g, x, y), 0, "corner {x},{y}");
        }
    }

    #[test]
    fn center_outline_contrasts_with_the_color() {
        let mid_of = |g: &Geometry| g.center() as i32;
        let (g, dark) = draw(1.0, None, |_, _| Some(0x0010_1010));
        let left_of_cell = mid_of(&g) - g.cell / 2 - 1;
        assert_eq!(pixel(&dark, &g, left_of_cell, mid_of(&g)), 0xffff_ffff);
        let (g, light) = draw(1.0, None, |_, _| Some(0x00f0_f0f0));
        assert_eq!(pixel(&light, &g, left_of_cell, mid_of(&g)), 0xff00_0000);
    }

    #[test]
    fn missing_pixels_are_dark_gray() {
        let (g, canvas) = draw(
            1.0,
            None,
            |dx, _| if dx < 0 { None } else { Some(0x00ff_0000) },
        );
        let mid = g.center() as i32;
        assert_eq!(
            pixel(&canvas, &g, mid - 3 * g.cell, mid),
            0xff00_0000 | OUTSIDE_COLOR
        );
        assert_eq!(pixel(&canvas, &g, mid + 3 * g.cell, mid), 0xffff_0000);
    }

    #[test]
    fn clip_leaves_pixels_transparent() {
        let g = Geometry::new(1.0, DEFAULT_ZOOM);
        let clip = Clip {
            x0: g.side / 2 + 5,
            y0: 0,
            x1: g.side,
            y1: g.side,
        };
        let (g, canvas) = draw(1.0, Some(clip), coded);
        let mid = g.center() as i32;
        assert_eq!(pixel(&canvas, &g, mid, mid), 0);
        assert_eq!(
            pixel(&canvas, &g, mid + 2 * g.cell, mid),
            0xff00_0000 | coded(2, 0).unwrap()
        );
    }

    #[test]
    fn premultiplied_alpha() {
        assert_eq!(premultiplied(0x00ff_8000, 1.0), 0xffff_8000);
        assert_eq!(premultiplied(0x00ff_ffff, 0.0), 0);
        assert_eq!(premultiplied(0x00ff_ffff, 0.5), 0x8080_8080);
    }
}
