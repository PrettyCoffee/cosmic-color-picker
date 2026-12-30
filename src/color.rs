//! Color values as text. Colors are `0x00RRGGBB`.

use crate::magnifier::channels;

/// The formats offered in the tray menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Hex,
    Rgb,
    Hsl,
}

impl Format {
    /// In menu order. The first one is what a pick copies.
    pub const ALL: [Format; 3] = [Format::Hex, Format::Rgb, Format::Hsl];

    pub fn format(self, color: u32) -> String {
        match self {
            Format::Hex => format_hex(color),
            Format::Rgb => format_rgb(color),
            Format::Hsl => format_hsl(color),
        }
    }
}

/// `#RRGGBB`
pub fn format_hex(color: u32) -> String {
    format!("#{:06X}", color & 0x00ff_ffff)
}

/// `rgb(30, 144, 255)`
fn format_rgb(color: u32) -> String {
    let (r, g, b) = channels(color);
    format!("rgb({r}, {g}, {b})")
}

/// `hsl(210, 100%, 56%)`, rounded to whole numbers.
fn format_hsl(color: u32) -> String {
    let (r, g, b) = channels(color);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let range = max - min;
    let lightness = (max + min) / 2.0 / 255.0;
    if range == 0.0 {
        return format!("hsl(0, 0%, {:.0}%)", (lightness * 100.0).round());
    }
    let sector = if max == r {
        ((g - b) / range).rem_euclid(6.0)
    } else if max == g {
        (b - r) / range + 2.0
    } else {
        (r - g) / range + 4.0
    };
    let hue = (sector * 60.0).round() as u32 % 360;
    let saturation = range / 255.0 / (1.0 - (2.0 * lightness - 1.0).abs());
    format!(
        "hsl({hue}, {:.0}%, {:.0}%)",
        (saturation * 100.0).round(),
        (lightness * 100.0).round()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_is_uppercase_with_hash() {
        assert_eq!(format_hex(0x001e_90ff), "#1E90FF");
        assert_eq!(format_hex(0x0000_0000), "#000000");
        assert_eq!(format_hex(0xff12_3456), "#123456");
    }

    #[test]
    fn rgb() {
        assert_eq!(format_rgb(0x001e_90ff), "rgb(30, 144, 255)");
        assert_eq!(format_rgb(0xff00_0000), "rgb(0, 0, 0)");
    }

    #[test]
    fn hsl() {
        for (color, expected) in [
            (0x001e_90ff, "hsl(210, 100%, 56%)"),
            (0x0000_0000, "hsl(0, 0%, 0%)"),
            (0x00ff_ffff, "hsl(0, 0%, 100%)"),
            (0x0080_8080, "hsl(0, 0%, 50%)"),
            (0x00ff_0000, "hsl(0, 100%, 50%)"),
            (0x0000_ff00, "hsl(120, 100%, 50%)"),
            (0x0000_00ff, "hsl(240, 100%, 50%)"),
            (0x0066_3399, "hsl(270, 50%, 40%)"),
            // The hue is 359.8, which must become 0 and not 360.
            (0x00ff_0001, "hsl(0, 100%, 50%)"),
        ] {
            assert_eq!(format_hsl(color), expected, "{color:06x}");
        }
    }
}
