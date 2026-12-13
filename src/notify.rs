//! Shows the "Color copied" toast through the desktop's notification service.
//!
//! This is a minimal D-Bus client: it connects to the session bus, sends one
//! `org.freedesktop.Notifications.Notify` call and waits for the answer. It
//! exists so the picker doesn't need a D-Bus library (zbus alone would add
//! 66 crates). Only the parts of the D-Bus wire format needed here are
//! implemented: https://dbus.freedesktop.org/doc/dbus-specification.html

use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::net::{SocketAddr, UnixStream};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(2);
const SWATCH_SIZE: i32 = 64;
const NOTIFY_SERIAL: u32 = 2;

/// Shows a toast for `color` (`0x00RRGGBB`). Blocks for at most a few seconds.
pub fn notify_copied(color: u32) -> io::Result<()> {
    let stream = connect()?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut writer = stream;

    // SAFETY: getuid has no preconditions and can't fail.
    let uid = unsafe { libc::getuid() };
    authenticate(&mut reader, &mut writer, uid)?;

    let hello = method_call(
        1,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "Hello",
        "",
        &[],
    );
    let notify = method_call(
        NOTIFY_SERIAL,
        "org.freedesktop.Notifications",
        "/org/freedesktop/Notifications",
        "org.freedesktop.Notifications",
        "Notify",
        "susssasa{sv}i",
        &notify_body(color),
    );
    writer.write_all(&hello)?;
    writer.write_all(&notify)?;
    writer.flush()?;

    wait_for_reply(&mut reader, NOTIFY_SERIAL)
}

// ---------------------------------------------------------------------------
// Connection and authentication

/// Connects to the session bus named in `DBUS_SESSION_BUS_ADDRESS`, falling
/// back to `$XDG_RUNTIME_DIR/bus`.
fn connect() -> io::Result<UnixStream> {
    let mut last_error = io::Error::new(io::ErrorKind::NotFound, "no D-Bus session bus address");
    if let Ok(address) = std::env::var("DBUS_SESSION_BUS_ADDRESS") {
        for target in parse_address(&address) {
            match connect_to(&target) {
                Ok(stream) => return Ok(stream),
                Err(e) => last_error = e,
            }
        }
    }
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR")
        && let Ok(stream) = UnixStream::connect(format!("{dir}/bus"))
    {
        return Ok(stream);
    }
    Err(last_error)
}

#[derive(Debug, PartialEq, Eq)]
enum BusTarget {
    Path(String),
    Abstract(Vec<u8>),
}

fn connect_to(target: &BusTarget) -> io::Result<UnixStream> {
    match target {
        BusTarget::Path(path) => UnixStream::connect(path),
        BusTarget::Abstract(name) => {
            use std::os::linux::net::SocketAddrExt;
            UnixStream::connect_addr(&SocketAddr::from_abstract_name(name)?)
        }
    }
}

/// Parses a D-Bus address list such as `unix:path=/run/user/1000/bus,guid=…;…`.
fn parse_address(address: &str) -> Vec<BusTarget> {
    let mut targets = Vec::new();
    for entry in address.split(';') {
        let Some(params) = entry.strip_prefix("unix:") else {
            continue;
        };
        for param in params.split(',') {
            if let Some(path) = param.strip_prefix("path=") {
                targets.push(BusTarget::Path(
                    String::from_utf8_lossy(&unescape(path)).into_owned(),
                ));
            } else if let Some(name) = param.strip_prefix("abstract=") {
                targets.push(BusTarget::Abstract(unescape(name)));
            }
        }
    }
    targets
}

/// Undoes the `%XX` escaping of D-Bus addresses.
fn unescape(value: &str) -> Vec<u8> {
    let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2]))
        {
            out.push(hi << 4 | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

/// The SASL `EXTERNAL` handshake: the bus checks our uid through the socket.
fn authenticate(reader: &mut impl BufRead, writer: &mut impl Write, uid: u32) -> io::Result<()> {
    writer.write_all(&[0])?;
    writer.write_all(auth_line(uid).as_bytes())?;
    writer.flush()?;
    let mut line = String::new();
    reader.read_line(&mut line)?;
    if !line.starts_with("OK ") {
        return Err(io::Error::other(format!(
            "D-Bus authentication failed: {}",
            line.trim()
        )));
    }
    writer.write_all(b"BEGIN\r\n")?;
    Ok(())
}

/// `AUTH EXTERNAL <uid as decimal text, hex encoded>`.
fn auth_line(uid: u32) -> String {
    let hex: String = uid
        .to_string()
        .bytes()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("AUTH EXTERNAL {hex}\r\n")
}

// ---------------------------------------------------------------------------
// Writing messages

/// Builds D-Bus values with the right alignment. Offsets count from the start
/// of the message; the body starts 8-aligned, so a body can be built in its
/// own `Writer` too.
#[derive(Default)]
struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    fn pad(&mut self, align: usize) {
        while !self.buf.len().is_multiple_of(align) {
            self.buf.push(0);
        }
    }
    fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }
    fn u32(&mut self, v: u32) {
        self.pad(4);
        self.buf.extend(v.to_le_bytes());
    }
    fn i32(&mut self, v: i32) {
        self.pad(4);
        self.buf.extend(v.to_le_bytes());
    }
    fn bool(&mut self, v: bool) {
        self.u32(v as u32);
    }
    /// A string or object path.
    fn str(&mut self, s: &str) {
        self.u32(s.len() as u32);
        self.buf.extend(s.as_bytes());
        self.buf.push(0);
    }
    /// A type signature.
    fn sig(&mut self, s: &str) {
        self.u8(s.len() as u8);
        self.buf.extend(s.as_bytes());
        self.buf.push(0);
    }
    /// An array whose elements align to `element_align`. The length doesn't
    /// count the padding before the first element.
    fn array(&mut self, element_align: usize, elements: impl FnOnce(&mut Self)) {
        self.pad(4);
        let len_at = self.buf.len();
        self.buf.extend([0; 4]);
        self.pad(element_align);
        let start = self.buf.len();
        elements(self);
        let len = (self.buf.len() - start) as u32;
        self.buf[len_at..len_at + 4].copy_from_slice(&len.to_le_bytes());
    }
    /// A struct or dict entry: always 8-aligned.
    fn struct_(&mut self, fields: impl FnOnce(&mut Self)) {
        self.pad(8);
        fields(self);
    }
    fn variant(&mut self, signature: &str, value: impl FnOnce(&mut Self)) {
        self.sig(signature);
        value(self);
    }
}

/// A complete METHOD_CALL message.
fn method_call(
    serial: u32,
    destination: &str,
    path: &str,
    interface: &str,
    member: &str,
    signature: &str,
    body: &[u8],
) -> Vec<u8> {
    let mut w = Writer::default();
    w.u8(b'l'); // little-endian
    w.u8(1); // METHOD_CALL
    w.u8(0); // flags
    w.u8(1); // protocol version
    w.u32(body.len() as u32);
    w.u32(serial);
    w.array(8, |w| {
        let field = |w: &mut Writer, code: u8, sig: &str, value: &str| {
            w.struct_(|w| {
                w.u8(code);
                w.variant(sig, |w| {
                    if sig == "g" {
                        w.sig(value)
                    } else {
                        w.str(value)
                    }
                });
            });
        };
        field(w, 1, "o", path);
        field(w, 2, "s", interface);
        field(w, 3, "s", member);
        field(w, 6, "s", destination);
        if !signature.is_empty() {
            field(w, 8, "g", signature);
        }
    });
    w.pad(8);
    w.buf.extend(body);
    w.buf
}

/// Arguments of `Notify` (signature `susssasa{sv}i`).
fn notify_body(color: u32) -> Vec<u8> {
    let mut w = Writer::default();
    w.str("Color Picker"); // app_name
    w.u32(0); // replaces_id
    w.str(""); // app_icon
    w.str("Color copied"); // summary
    w.str(&crate::clipboard::format_hex(color)); // body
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

// ---------------------------------------------------------------------------
// Reading replies

/// The header of a received message, as far as we need it.
#[derive(Debug, PartialEq, Eq)]
struct Received {
    kind: u8,
    reply_serial: Option<u32>,
    error_name: Option<String>,
}

const METHOD_RETURN: u8 = 2;
const ERROR: u8 = 3;

/// Reads messages until the reply to `serial` arrives.
fn wait_for_reply(reader: &mut impl Read, serial: u32) -> io::Result<()> {
    loop {
        let message = read_message(reader)?;
        if message.reply_serial != Some(serial) {
            continue; // The Hello reply, the NameAcquired signal, …
        }
        return match message.kind {
            METHOD_RETURN => Ok(()),
            ERROR => Err(io::Error::other(format!(
                "notification refused: {}",
                message.error_name.unwrap_or_default()
            ))),
            _ => continue,
        };
    }
}

fn read_message(reader: &mut impl Read) -> io::Result<Received> {
    let mut fixed = [0u8; 16];
    reader.read_exact(&mut fixed)?;
    let little = match fixed[0] {
        b'l' => true,
        b'B' => false,
        _ => return Err(io::Error::other("bad D-Bus message")),
    };
    let u32_at = |b: &[u8], i: usize| {
        let bytes = [b[i], b[i + 1], b[i + 2], b[i + 3]];
        if little {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        }
    };
    let body_len = u32_at(&fixed, 4) as usize;
    let fields_len = u32_at(&fixed, 12) as usize;
    if body_len > 64 << 20 || fields_len > 64 << 20 {
        return Err(io::Error::other("D-Bus message too large"));
    }
    let padded = (16 + fields_len).next_multiple_of(8) - 16;
    let mut rest = vec![0u8; padded + body_len];
    reader.read_exact(&mut rest)?;

    let mut message = Received {
        kind: fixed[1],
        reply_serial: None,
        error_name: None,
    };
    let mut fields = HeaderCursor {
        data: &rest[..fields_len],
        pos: 0,
        little,
    };
    // Walk the header fields: an array of (byte code, variant value).
    // Stop quietly at anything unexpected; the reply serial comes first in practice.
    while fields.pos < fields.data.len() {
        let Some(()) = fields.align(8) else { break };
        let (Some(code), Some(sig)) = (fields.u8(), fields.sig()) else {
            break;
        };
        match (code, sig.as_slice()) {
            (5, b"u") => message.reply_serial = fields.u32(),
            (4, b"s") => message.error_name = fields.string(),
            (_, b"u") => drop(fields.u32()),
            (_, b"s" | b"o") => drop(fields.string()),
            (_, b"g") => drop(fields.sig()),
            _ => break,
        }
    }
    Ok(message)
}

/// Reads header fields without ever panicking on malformed input.
/// `pos` is relative to byte 16 of the message, which is 8-aligned.
struct HeaderCursor<'a> {
    data: &'a [u8],
    pos: usize,
    little: bool,
}

impl HeaderCursor<'_> {
    fn align(&mut self, n: usize) -> Option<()> {
        self.pos = self.pos.next_multiple_of(n);
        (self.pos <= self.data.len()).then_some(())
    }
    fn take(&mut self, n: usize) -> Option<&[u8]> {
        let bytes = self.data.get(self.pos..self.pos.checked_add(n)?)?;
        self.pos += n;
        Some(bytes)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }
    fn u32(&mut self) -> Option<u32> {
        self.align(4)?;
        let little = self.little;
        let b: [u8; 4] = self.take(4)?.try_into().ok()?;
        Some(if little {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        })
    }
    fn string(&mut self) -> Option<String> {
        let len = self.u32()? as usize;
        let text = String::from_utf8_lossy(self.take(len)?).into_owned();
        self.take(1)?; // trailing NUL
        Some(text)
    }
    fn sig(&mut self) -> Option<Vec<u8>> {
        let len = self.u8()? as usize;
        let sig = self.take(len)?.to_vec();
        self.take(1)?; // trailing NUL
        Some(sig)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_line_hex_encodes_the_decimal_uid() {
        assert_eq!(auth_line(1000), "AUTH EXTERNAL 31303030\r\n");
        assert_eq!(auth_line(0), "AUTH EXTERNAL 30\r\n");
    }

    #[test]
    fn addresses() {
        assert_eq!(
            parse_address("unix:path=/run/user/1000/bus"),
            vec![BusTarget::Path("/run/user/1000/bus".into())]
        );
        assert_eq!(
            parse_address("unix:abstract=/tmp/dbus-x,guid=abc;unix:path=/a%20b"),
            vec![
                BusTarget::Abstract(b"/tmp/dbus-x".to_vec()),
                BusTarget::Path("/a b".into())
            ]
        );
        assert_eq!(parse_address("tcp:host=localhost,port=1"), vec![]);
    }

    #[test]
    fn hello_message_bytes() {
        let m = method_call(
            1,
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "Hello",
            "",
            &[],
        );
        // Fixed header: little-endian, METHOD_CALL, no flags, version 1, empty body, serial 1.
        assert_eq!(&m[..12], &[b'l', 1, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0]);
        // First header field: PATH (1), signature "o", then the string.
        assert_eq!(&m[16..20], &[1, 1, b'o', 0]);
        assert_eq!(u32::from_le_bytes(m[20..24].try_into().unwrap()), 21);
        assert_eq!(&m[24..45], b"/org/freedesktop/DBus");
        assert_eq!(m.len() % 8, 0);
        let fields_len = u32::from_le_bytes(m[12..16].try_into().unwrap()) as usize;
        assert_eq!((16 + fields_len).next_multiple_of(8), m.len());
    }

    #[test]
    fn array_length_skips_leading_padding() {
        let mut w = Writer::default();
        w.u8(7);
        w.array(8, |w| w.struct_(|w| w.u8(1)));
        // 1 byte + 3 padding, 4 length bytes → 8, no padding needed, 1 element byte.
        assert_eq!(u32::from_le_bytes(w.buf[4..8].try_into().unwrap()), 1);
        let mut w = Writer::default();
        w.array(8, |w| w.struct_(|w| w.u8(1)));
        // Length at 0..4, then 4 bytes of padding to reach 8, which aren't counted.
        assert_eq!(u32::from_le_bytes(w.buf[0..4].try_into().unwrap()), 1);
        assert_eq!(w.buf.len(), 9);
    }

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

    #[test]
    fn reads_a_reply_header() {
        // Build a METHOD_RETURN with REPLY_SERIAL = 2 the same way the bus would.
        let mut w = Writer::default();
        w.u8(b'l');
        w.u8(METHOD_RETURN);
        w.u8(0);
        w.u8(1);
        w.u32(4); // body: one u32
        w.u32(9);
        w.array(8, |w| {
            w.struct_(|w| {
                w.u8(5);
                w.variant("u", |w| w.u32(2));
            });
            w.struct_(|w| {
                w.u8(7);
                w.variant("s", |w| w.str(":1.42"));
            });
        });
        w.pad(8);
        w.u32(77);
        let parsed = read_message(&mut &w.buf[..]).unwrap();
        assert_eq!(
            parsed,
            Received {
                kind: METHOD_RETURN,
                reply_serial: Some(2),
                error_name: None
            }
        );
    }

    #[test]
    fn unescape_percent() {
        assert_eq!(unescape("/a%2fb%"), b"/a/b%".to_vec());
        assert_eq!(unescape("plain"), b"plain".to_vec());
    }

    /// Sends a real toast. Run with `cargo test -- --ignored real_toast`.
    #[test]
    #[ignore]
    fn real_toast() {
        notify_copied(0x001e_90ff).unwrap();
    }
}
