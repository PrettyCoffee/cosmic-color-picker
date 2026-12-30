//! Draws the color swatches of the tray icon and its menu.

use crate::magnifier::mix;

/// Gray, so the edge is visible on light and dark panels.
const BORDER_COLOR: u32 = 0x0080_8080;

/// Size of the tray icon in pixels. The panel scales it down.
pub const ICON_SIZE: i32 = 64;
/// Size of the menu icons in pixels; COSMIC shows them at 14 logical pixels.
const MENU_ICON_SIZE: i32 = 28;

/// The tray icon as `ICON_SIZE × ICON_SIZE` pixels with the bytes A, R, G, B.
pub fn icon_argb(color: u32) -> Vec<u8> {
    let mut pixels = render(ICON_SIZE, 4.0, 14.0, 4.0, color);
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.rotate_right(1);
    }
    pixels
}

/// The swatch in the menu, as a PNG file.
pub fn icon_png(color: u32) -> Vec<u8> {
    encode_png(
        MENU_ICON_SIZE,
        &render(MENU_ICON_SIZE, 0.0, 6.0, 2.0, color),
    )
}

/// A rounded square with a border and antialiased edges, as `size × size`
/// pixels with the bytes R, G, B, A (not premultiplied).
fn render(size: i32, margin: f64, corner_radius: f64, border: f64, color: u32) -> Vec<u8> {
    let half = size as f64 / 2.0;
    // Center of the corner circles, seen from the center of the square.
    let corner = half - margin - corner_radius;
    let mut pixels = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let dx = (x as f64 + 0.5 - half).abs() - corner;
            let dy = (y as f64 + 0.5 - half).abs() - corner;
            // Distance to the outer edge; negative inside.
            let distance = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - corner_radius;
            let alpha = (0.5 - distance).clamp(0.0, 1.0);
            let fill = (0.5 - distance - border).clamp(0.0, 1.0);
            let [_, r, g, b] = mix(BORDER_COLOR, color, fill).to_be_bytes();
            pixels.extend([r, g, b, (alpha * 255.0).round() as u8]);
        }
    }
    pixels
}

// ---------------------------------------------------------------------------
// PNG

/// Encodes `size × size` RGBA pixels. The data is stored uncompressed, which
/// keeps this short; `size` must be below 128 to fit into one block.
fn encode_png(size: i32, rgba: &[u8]) -> Vec<u8> {
    let mut rows = Vec::with_capacity(rgba.len() + size as usize);
    for row in rgba.chunks_exact(size as usize * 4) {
        rows.push(0); // no filter
        rows.extend(row);
    }

    let mut header = Vec::new();
    header.extend((size as u32).to_be_bytes());
    header.extend((size as u32).to_be_bytes());
    header.extend([8, 6, 0, 0, 0]); // 8 bits per channel, RGBA, not interlaced

    let length = rows.len() as u16;
    let mut data = vec![0x78, 0x01]; // zlib header
    data.push(1); // the last block, stored
    data.extend(length.to_le_bytes());
    data.extend((!length).to_le_bytes());
    data.extend(&rows);
    data.extend(adler32(&rows).to_be_bytes());

    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    for (kind, content) in [(b"IHDR", header), (b"IDAT", data), (b"IEND", Vec::new())] {
        png.extend((content.len() as u32).to_be_bytes());
        let checked_from = png.len();
        png.extend(kind);
        png.extend(content);
        let crc = crc32(&png[checked_from..]);
        png.extend(crc.to_be_bytes());
    }
    png
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            let xor = if crc & 1 == 1 { 0xedb8_8320 } else { 0 };
            crc = crc >> 1 ^ xor;
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in data {
        a = (a + byte as u32) % 65521;
        b = (b + a) % 65521;
    }
    b << 16 | a
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksums() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        assert_eq!(adler32(b"Wikipedia"), 0x11e6_0398);
    }

    #[test]
    fn tray_icon_pixels() {
        let icon = icon_argb(0x001e_90ff);
        let size = ICON_SIZE as usize;
        assert_eq!(icon.len(), size * size * 4);
        let pixel = |x: usize, y: usize| &icon[(y * size + x) * 4..][..4];
        assert_eq!(pixel(32, 32), [0xff, 0x1e, 0x90, 0xff]);
        // The border starts after the margin.
        assert_eq!(pixel(5, 32), [0xff, 0x80, 0x80, 0x80]);
        assert_eq!(pixel(3, 32)[0], 0);
        // The corners are rounded off.
        for (x, y) in [(5, 5), (58, 5), (5, 58), (58, 58)] {
            assert_eq!(pixel(x, y)[0], 0, "corner {x},{y}");
        }
    }

    #[test]
    fn png_layout() {
        let png = icon_png(0x001e_90ff);
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&png[12..16], b"IHDR");
        assert_eq!(&png[16..24], [0, 0, 0, 28, 0, 0, 0, 28]);
        // One filter byte per row, 11 bytes around the stored block.
        let data = 28 * (1 + 28 * 4) + 11;
        assert_eq!(png.len(), 8 + 3 * 12 + 13 + data);
        assert_eq!(&png[png.len() - 8..png.len() - 4], b"IEND");
    }
}
