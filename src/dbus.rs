//! A minimal D-Bus client for the session bus.
//!
//! It exists so the picker doesn't need a D-Bus library (zbus alone would add
//! 66 crates). Only the parts of the wire format needed by the toast
//! (`notify.rs`) and the tray icon (`tray.rs`) are implemented:
//! https://dbus.freedesktop.org/doc/dbus-specification.html

use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::net::{SocketAddr, UnixStream};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(2);

/// The bus itself, as a destination and as the sender of its signals.
pub const BUS_NAME: &str = "org.freedesktop.DBus";
pub const BUS_PATH: &str = "/org/freedesktop/DBus";

/// The first serial that is free after [`open`].
pub const FIRST_SERIAL: u32 = 2;

/// Connects to the session bus and logs in. Reads and writes on the returned
/// connection time out after a few seconds. The reply to `Hello` is still to
/// come, so the caller must skip messages it doesn't expect.
pub fn open() -> io::Result<(BufReader<UnixStream>, UnixStream)> {
    let stream = connect()?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut writer = stream;

    // SAFETY: getuid has no preconditions and can't fail.
    let uid = unsafe { libc::getuid() };
    authenticate(&mut reader, &mut writer, uid)?;
    writer.write_all(&method_call(
        1,
        BUS_NAME,
        BUS_PATH,
        BUS_NAME,
        "Hello",
        "",
        &[],
    ))?;
    Ok((reader, writer))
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
pub struct Writer {
    pub buf: Vec<u8>,
}

impl Writer {
    pub fn pad(&mut self, align: usize) {
        while !self.buf.len().is_multiple_of(align) {
            self.buf.push(0);
        }
    }
    pub fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }
    pub fn u32(&mut self, v: u32) {
        self.pad(4);
        self.buf.extend(v.to_le_bytes());
    }
    pub fn i32(&mut self, v: i32) {
        self.pad(4);
        self.buf.extend(v.to_le_bytes());
    }
    pub fn bool(&mut self, v: bool) {
        self.u32(v as u32);
    }
    /// A string or object path.
    pub fn str(&mut self, s: &str) {
        self.u32(s.len() as u32);
        self.buf.extend(s.as_bytes());
        self.buf.push(0);
    }
    /// A type signature.
    pub fn sig(&mut self, s: &str) {
        self.u8(s.len() as u8);
        self.buf.extend(s.as_bytes());
        self.buf.push(0);
    }
    /// An array whose elements align to `element_align`. The length doesn't
    /// count the padding before the first element.
    pub fn array(&mut self, element_align: usize, elements: impl FnOnce(&mut Self)) {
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
    pub fn struct_(&mut self, fields: impl FnOnce(&mut Self)) {
        self.pad(8);
        fields(self);
    }
    pub fn variant(&mut self, signature: &str, value: impl FnOnce(&mut Self)) {
        self.sig(signature);
        value(self);
    }
}

pub const METHOD_CALL: u8 = 1;
pub const METHOD_RETURN: u8 = 2;
pub const ERROR: u8 = 3;
pub const SIGNAL: u8 = 4;

/// Header flag of a method call whose sender doesn't want an answer.
pub const NO_REPLY_EXPECTED: u8 = 1;

/// The header of a message to send. Unused fields stay `None`.
#[derive(Default)]
struct Header<'a> {
    kind: u8,
    serial: u32,
    path: Option<&'a str>,
    interface: Option<&'a str>,
    member: Option<&'a str>,
    error_name: Option<&'a str>,
    reply_serial: Option<u32>,
    destination: Option<&'a str>,
    /// Types of the body; empty if there is no body.
    signature: &'a str,
}

impl Header<'_> {
    /// The complete message.
    fn message(&self, body: &[u8]) -> Vec<u8> {
        let mut w = Writer::default();
        w.u8(b'l'); // little-endian
        w.u8(self.kind);
        w.u8(0); // flags
        w.u8(1); // protocol version
        w.u32(body.len() as u32);
        w.u32(self.serial);
        w.array(8, |w| {
            let mut text = |code: u8, signature: &str, value: Option<&str>| {
                if let Some(value) = value {
                    w.struct_(|w| {
                        w.u8(code);
                        w.variant(signature, |w| w.str(value));
                    });
                }
            };
            text(1, "o", self.path);
            text(2, "s", self.interface);
            text(3, "s", self.member);
            text(4, "s", self.error_name);
            text(6, "s", self.destination);
            if let Some(serial) = self.reply_serial {
                w.struct_(|w| {
                    w.u8(5);
                    w.variant("u", |w| w.u32(serial));
                });
            }
            if !self.signature.is_empty() {
                w.struct_(|w| {
                    w.u8(8);
                    w.variant("g", |w| w.sig(self.signature));
                });
            }
        });
        w.pad(8);
        w.buf.extend(body);
        w.buf
    }
}

/// A complete METHOD_CALL message.
pub fn method_call(
    serial: u32,
    destination: &str,
    path: &str,
    interface: &str,
    member: &str,
    signature: &str,
    body: &[u8],
) -> Vec<u8> {
    Header {
        kind: METHOD_CALL,
        serial,
        path: Some(path),
        interface: Some(interface),
        member: Some(member),
        destination: Some(destination),
        signature,
        ..Header::default()
    }
    .message(body)
}

/// The successful answer to `call`.
pub fn method_return(serial: u32, call: &Received, signature: &str, body: &[u8]) -> Vec<u8> {
    Header {
        kind: METHOD_RETURN,
        serial,
        reply_serial: Some(call.serial),
        destination: call.sender.as_deref(),
        signature,
        ..Header::default()
    }
    .message(body)
}

/// The answer to a `call` that failed.
pub fn error(serial: u32, call: &Received, name: &str, text: &str) -> Vec<u8> {
    let mut body = Writer::default();
    body.str(text);
    Header {
        kind: ERROR,
        serial,
        error_name: Some(name),
        reply_serial: Some(call.serial),
        destination: call.sender.as_deref(),
        signature: "s",
        ..Header::default()
    }
    .message(&body.buf)
}

/// A signal to everyone who listens for it.
pub fn signal(
    serial: u32,
    path: &str,
    interface: &str,
    member: &str,
    signature: &str,
    body: &[u8],
) -> Vec<u8> {
    Header {
        kind: SIGNAL,
        serial,
        path: Some(path),
        interface: Some(interface),
        member: Some(member),
        signature,
        ..Header::default()
    }
    .message(body)
}

// ---------------------------------------------------------------------------
// Reading messages

/// A received message with the header fields we need.
#[derive(Debug, Default)]
pub struct Received {
    pub kind: u8,
    pub flags: u8,
    pub serial: u32,
    pub path: Option<String>,
    pub interface: Option<String>,
    pub member: Option<String>,
    pub error_name: Option<String>,
    pub reply_serial: Option<u32>,
    pub sender: Option<String>,
    little: bool,
    body: Vec<u8>,
}

impl Received {
    /// Reads the arguments, starting at the first one.
    pub fn args(&self) -> Cursor<'_> {
        Cursor {
            data: &self.body,
            pos: 0,
            little: self.little,
        }
    }
}

pub fn read_message(reader: &mut impl Read) -> io::Result<Received> {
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

    let body = rest.split_off(padded);

    let mut message = Received {
        kind: fixed[1],
        flags: fixed[2],
        serial: u32_at(&fixed, 8),
        little,
        ..Received::default()
    };
    let mut fields = Cursor {
        data: &rest[..fields_len],
        pos: 0,
        little,
    };
    // Walk the header fields: an array of (byte code, variant value).
    // Stop quietly at anything unexpected.
    while fields.pos < fields.data.len() {
        let Some(()) = fields.align(8) else { break };
        let (Some(code), Some(sig)) = (fields.u8(), fields.sig()) else {
            break;
        };
        match (code, sig.as_slice()) {
            (5, b"u") => message.reply_serial = fields.u32(),
            (1, b"o") => message.path = fields.string(),
            (2, b"s") => message.interface = fields.string(),
            (3, b"s") => message.member = fields.string(),
            (4, b"s") => message.error_name = fields.string(),
            (7, b"s") => message.sender = fields.string(),
            (_, b"u") => drop(fields.u32()),
            (_, b"s" | b"o") => drop(fields.string()),
            (_, b"g") => drop(fields.sig()),
            _ => break,
        }
    }
    message.body = body;
    Ok(message)
}

/// Reads header fields or arguments without ever panicking on malformed input.
/// `data` must start at an 8-aligned position of the message.
pub struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
    little: bool,
}

impl Cursor<'_> {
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
    pub fn u32(&mut self) -> Option<u32> {
        self.align(4)?;
        let little = self.little;
        let b: [u8; 4] = self.take(4)?.try_into().ok()?;
        Some(if little {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        })
    }
    pub fn i32(&mut self) -> Option<i32> {
        self.u32().map(|v| v as i32)
    }
    pub fn string(&mut self) -> Option<String> {
        let len = self.u32()? as usize;
        let text = String::from_utf8_lossy(self.take(len)?).into_owned();
        self.take(1)?; // trailing NUL
        Some(text)
    }
    pub fn sig(&mut self) -> Option<Vec<u8>> {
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
        assert_eq!(parsed.kind, METHOD_RETURN);
        assert_eq!(parsed.serial, 9);
        assert_eq!(parsed.reply_serial, Some(2));
        assert_eq!(parsed.sender.as_deref(), Some(":1.42"));
        assert_eq!(parsed.error_name, None);
        assert_eq!(parsed.args().u32(), Some(77));
    }

    #[test]
    fn messages_survive_a_round_trip() {
        let mut body = Writer::default();
        body.i32(-5);
        body.str("clicked");
        let sent = method_call(7, ":1.2", "/Menu", "a.b", "Event", "is", &body.buf);
        let call = read_message(&mut &sent[..]).unwrap();
        assert_eq!((call.kind, call.flags, call.serial), (METHOD_CALL, 0, 7));
        assert_eq!(call.path.as_deref(), Some("/Menu"));
        assert_eq!(call.interface.as_deref(), Some("a.b"));
        assert_eq!(call.member.as_deref(), Some("Event"));
        let mut args = call.args();
        assert_eq!(args.i32(), Some(-5));
        assert_eq!(args.string().as_deref(), Some("clicked"));
        assert_eq!(args.u32(), None);

        let reply = read_message(&mut &error(8, &call, "a.Error", "no")[..]).unwrap();
        assert_eq!((reply.kind, reply.reply_serial), (ERROR, Some(7)));
        assert_eq!(reply.error_name.as_deref(), Some("a.Error"));
        assert_eq!(reply.args().string().as_deref(), Some("no"));
    }

    #[test]
    fn unescape_percent() {
        assert_eq!(unescape("/a%2fb%"), b"/a/b%".to_vec());
        assert_eq!(unescape("plain"), b"plain".to_vec());
    }
}
