//! Shows the "Color copied" toast through the desktop's notification service.

use std::io::{self, Read, Write};

use crate::color::format_hex;
use crate::dbus::{self, Writer};

const SWATCH_SIZE: i32 = 64;
const NOTIFY_SERIAL: u32 = dbus::FIRST_SERIAL;

/// Shows a toast for `color` (`0x00RRGGBB`). Blocks for at most a few seconds.
pub fn notify_copied(color: u32) -> io::Result<()> {
    let (mut reader, mut writer) = dbus::open()?;
    writer.write_all(&dbus::method_call(
        NOTIFY_SERIAL,
        "org.freedesktop.Notifications",
        "/org/freedesktop/Notifications",
        "org.freedesktop.Notifications",
        "Notify",
        "susssasa{sv}i",
        &notify_body(color),
    ))?;
    wait_for_reply(&mut reader, NOTIFY_SERIAL)
}

/// Arguments of `Notify` (signature `susssasa{sv}i`).
fn notify_body(color: u32) -> Vec<u8> {
    let mut w = Writer::default();
    w.str("Color Picker"); // app_name
    w.u32(0); // replaces_id
    w.str(""); // app_icon
    w.str("Color copied"); // summary
    w.str(&format_hex(color)); // body
    w.array(4, |_| {}); // actions: none
    w.array(8, |w| {
        // Don't keep the toast in the notification history.
        w.struct_(|w| {
            w.str("transient");
            w.variant("b", |w| w.bool(true));
        });
        // A swatch of the color as the notification image.
        w.struct_(|w| {
            w.str("image-data");
            w.variant("(iiibiiay)", |w| {
                w.struct_(|w| {
                    w.i32(SWATCH_SIZE); // width
                    w.i32(SWATCH_SIZE); // height
                    w.i32(SWATCH_SIZE * 3); // rowstride
                    w.bool(false); // has_alpha
                    w.i32(8); // bits_per_sample
                    w.i32(3); // channels
                    w.array(1, |w| w.buf.extend(swatch_rgb(color, SWATCH_SIZE as usize)));
                });
            });
        });
    });
    w.i32(3000); // expire_timeout in ms
    w.buf
}

/// A `size × size` RGB image filled with `color`.
fn swatch_rgb(color: u32, size: usize) -> Vec<u8> {
    let rgb = [(color >> 16) as u8, (color >> 8) as u8, color as u8];
    rgb.repeat(size * size)
}

/// Reads messages until the reply to `serial` arrives.
fn wait_for_reply(reader: &mut impl Read, serial: u32) -> io::Result<()> {
    loop {
        let message = dbus::read_message(reader)?;
        if message.reply_serial != Some(serial) {
            continue; // The Hello reply, the NameAcquired signal, …
        }
        return match message.kind {
            dbus::METHOD_RETURN => Ok(()),
            dbus::ERROR => Err(io::Error::other(format!(
                "notification refused: {}",
                message.error_name.unwrap_or_default()
            ))),
            _ => continue,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notify_message_is_well_formed() {
        let body = notify_body(0x001e_90ff);
        // The body is 8-aligned in the message, so it can be checked on its own.
        let mut pos = 0;
        let read_u32 = |pos: &mut usize| {
            *pos = pos.next_multiple_of(4);
            let v = u32::from_le_bytes(body[*pos..*pos + 4].try_into().unwrap());
            *pos += 4;
            v
        };
        let read_str = |pos: &mut usize| {
            let len = read_u32(pos) as usize;
            let s = String::from_utf8(body[*pos..*pos + len].to_vec()).unwrap();
            assert_eq!(body[*pos + len], 0);
            *pos += len + 1;
            s
        };
        assert_eq!(read_str(&mut pos), "Color Picker");
        assert_eq!(read_u32(&mut pos), 0);
        assert_eq!(read_str(&mut pos), "");
        assert_eq!(read_str(&mut pos), "Color copied");
        assert_eq!(read_str(&mut pos), "#1E90FF");
        assert_eq!(read_u32(&mut pos), 0); // no actions
        let hints_len = read_u32(&mut pos) as usize;
        pos = pos.next_multiple_of(8);
        let hints_end = pos + hints_len;
        assert_eq!(read_str(&mut pos), "transient");
        assert_eq!(&body[pos..pos + 3], &[1, b'b', 0]);
        pos += 3;
        assert_eq!(read_u32(&mut pos), 1);
        pos = pos.next_multiple_of(8);
        assert_eq!(read_str(&mut pos), "image-data");
        // The swatch is 64 × 64 × 3 bytes, followed by expire_timeout.
        let swatch = 64 * 64 * 3;
        assert!(hints_end > pos + swatch);
        let tail = hints_end.next_multiple_of(4);
        assert_eq!(tail + 4, body.len());
        assert_eq!(
            i32::from_le_bytes(body[tail..tail + 4].try_into().unwrap()),
            3000
        );
        // Last swatch bytes are the color.
        assert_eq!(&body[hints_end - 3..hints_end], &[0x1e, 0x90, 0xff]);
    }

    /// Sends a real toast. Run with `cargo test -- --ignored real_toast`.
    #[test]
    #[ignore]
    fn real_toast() {
        notify_copied(0x001e_90ff).unwrap();
    }
}
