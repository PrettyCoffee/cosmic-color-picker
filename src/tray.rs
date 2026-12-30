//! The tray icon that shows the copied color while it is in the clipboard.
//!
//! The icon is a "StatusNotifierItem": we register it over D-Bus, and the
//! panel asks us for its picture and its menu (`com.canonical.dbusmenu`) and
//! tells us about clicks. The panel draws everything itself. The icon goes
//! away on its own when this process ends and its bus connection closes.
//!
//! This runs on its own thread. It must never panic, because that would end
//! the whole process and lose the clipboard.

use std::io::{self, Write};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

use crate::color::Format;
use crate::dbus::{self, Received, Writer};
use crate::swatch;

const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
const ITEM: &str = "org.kde.StatusNotifierItem";
const ITEM_PATH: &str = "/StatusNotifierItem";
const MENU: &str = "com.canonical.dbusmenu";
const MENU_PATH: &str = "/MenuBar";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

const UNKNOWN_METHOD: &str = "org.freedesktop.DBus.Error.UnknownMethod";
const UNKNOWN_PROPERTY: &str = "org.freedesktop.DBus.Error.UnknownProperty";
const INVALID_ARGS: &str = "org.freedesktop.DBus.Error.InvalidArgs";

/// Menu ids. The formats have the ids 1, 2, 3 in the order of `Format::ALL`.
const ROOT_ID: i32 = 0;
const TITLE_ID: i32 = 4;
const SEPARATOR_ID: i32 = 5;
/// The rows from top to bottom.
const ROWS: [i32; 5] = [TITLE_ID, SEPARATOR_ID, 1, 2, 3];

/// Type of a menu node: id, properties, children.
const NODE: &str = "(ia{sv}av)";

/// Shows the tray icon from a new thread. `text` is what the clipboard serves;
/// the menu replaces it to switch the format.
pub fn spawn(color: u32, text: Arc<Mutex<String>>) -> io::Result<()> {
    thread::Builder::new().name("tray".into()).spawn(move || {
        if let Err(e) = run(color, text) {
            // No eprintln: it panics if the terminal has been closed.
            let _ = writeln!(io::stderr(), "cosmic-color-picker: tray icon: {e}");
        }
    })?;
    Ok(())
}

/// Serves the tray icon until the bus connection fails.
fn run(color: u32, text: Arc<Mutex<String>>) -> io::Result<()> {
    let mut tray = Tray::new(color, text);
    let (mut reader, mut writer) = dbus::open()?;
    // Listen first, so a panel that starts right now isn't missed.
    writer.write_all(&tray.watch_for_panel())?;
    writer.write_all(&tray.register())?;
    // From now on, wait for the panel as long as it takes.
    writer.set_read_timeout(None)?;
    loop {
        let message = dbus::read_message(&mut reader)?;
        for response in tray.handle(&message) {
            writer.write_all(&response)?;
        }
    }
}

struct Tray {
    color: u32,
    text: Arc<Mutex<String>>,
    selected: Format,
    /// Counts the changes of the menu.
    revision: u32,
    last_serial: u32,
    icon: Vec<u8>,
    swatch: Vec<u8>,
}

/// The result of a method call: the types and content of the reply, or the
/// name of an error.
type Reply = Result<(&'static str, Writer), &'static str>;

impl Tray {
    fn new(color: u32, text: Arc<Mutex<String>>) -> Tray {
        Tray {
            color,
            text,
            selected: Format::Hex,
            revision: 1,
            last_serial: dbus::FIRST_SERIAL - 1,
            icon: swatch::icon_argb(color),
            swatch: swatch::icon_png(color),
        }
    }

    fn next_serial(&mut self) -> u32 {
        // Zero isn't a valid serial.
        self.last_serial = self.last_serial.wrapping_add(1).max(1);
        self.last_serial
    }

    /// Asks the bus to tell us when a panel (re)starts.
    fn watch_for_panel(&mut self) -> Vec<u8> {
        let mut body = Writer::default();
        body.str(&format!(
            "type='signal',sender='{bus}',interface='{bus}',\
             member='NameOwnerChanged',arg0='{WATCHER}'",
            bus = dbus::BUS_NAME
        ));
        dbus::method_call(
            self.next_serial(),
            dbus::BUS_NAME,
            dbus::BUS_PATH,
            dbus::BUS_NAME,
            "AddMatch",
            "s",
            &body.buf,
        )
    }

    /// Adds the icon to the panel. This fails if no panel is running; then
    /// `watch_for_panel` tells us when to try again.
    fn register(&mut self) -> Vec<u8> {
        let mut body = Writer::default();
        body.str(ITEM_PATH);
        dbus::method_call(
            self.next_serial(),
            WATCHER,
            WATCHER_PATH,
            WATCHER,
            "RegisterStatusNotifierItem",
            "s",
            &body.buf,
        )
    }

    /// Returns the messages to send in response to `message`.
    fn handle(&mut self, message: &Received) -> Vec<Vec<u8>> {
        match message.kind {
            dbus::METHOD_CALL => self.handle_call(message),
            dbus::SIGNAL if panel_started(message) => vec![self.register()],
            // Replies to our own calls. If registering failed, there is no
            // panel yet.
            _ => Vec::new(),
        }
    }

    fn handle_call(&mut self, call: &Received) -> Vec<Vec<u8>> {
        let mut messages = Vec::new();
        let mut menu_changed = false;
        let empty = || Ok(("", Writer::default()));

        let target = (
            call.path.as_deref().unwrap_or_default(),
            call.interface.as_deref().unwrap_or_default(),
            call.member.as_deref().unwrap_or_default(),
        );
        let reply: Reply = match target {
            (path, PROPERTIES, "Get") => self.get_property(path, call),
            (path, PROPERTIES, "GetAll") => self.get_all_properties(path, call),
            (MENU_PATH, MENU, "GetLayout") => self.get_layout(call),
            (MENU_PATH, MENU, "AboutToShow") => {
                let mut body = Writer::default();
                body.bool(false); // The menu needs no update first.
                Ok(("b", body))
            }
            (MENU_PATH, MENU, "Event") => {
                if let Some(format) = clicked_id(call).and_then(format_of) {
                    self.select(format);
                    menu_changed = true;
                }
                empty()
            }
            (ITEM_PATH, ITEM, "ProvideXdgActivationToken") => empty(),
            (_, "org.freedesktop.DBus.Peer", "Ping") => empty(),
            // Includes `Activate`: the panel then opens the menu instead.
            _ => Err(UNKNOWN_METHOD),
        };

        if call.flags & dbus::NO_REPLY_EXPECTED == 0 {
            let serial = self.next_serial();
            messages.push(match reply {
                Ok((signature, body)) => dbus::method_return(serial, call, signature, &body.buf),
                Err(name) => dbus::error(serial, call, name, "not supported by this tray icon"),
            });
        }
        if menu_changed {
            messages.push(self.layout_updated());
        }
        messages
    }

    /// Puts the color into the clipboard as `format`.
    fn select(&mut self, format: Format) {
        self.selected = format;
        self.revision = self.revision.wrapping_add(1);
        *self.text.lock().unwrap_or_else(PoisonError::into_inner) = format.format(self.color);
    }

    /// Tells the panel to load the menu again.
    fn layout_updated(&mut self) -> Vec<u8> {
        let mut body = Writer::default();
        body.u32(self.revision);
        body.i32(ROOT_ID);
        dbus::signal(
            self.next_serial(),
            MENU_PATH,
            MENU,
            "LayoutUpdated",
            "ui",
            &body.buf,
        )
    }

    // -----------------------------------------------------------------------
    // Properties

    fn properties(&self, path: &str, interface: &str) -> Vec<(&'static str, Value<'_>)> {
        match (path, interface) {
            (ITEM_PATH, ITEM) => vec![
                ("Category", Value::Str("ApplicationStatus")),
                ("Id", Value::Str("cosmic-color-picker")),
                ("Title", Value::Str("Color Picker")),
                ("Status", Value::Str("Active")),
                // Must be empty, or the panel ignores the pixels.
                ("IconName", Value::Str("")),
                ("IconThemePath", Value::Str("")),
                ("IconPixmap", Value::Pixmap(swatch::ICON_SIZE, &self.icon)),
                // Makes a left click open the menu.
                ("ItemIsMenu", Value::Bool(true)),
                ("Menu", Value::Path(MENU_PATH)),
            ],
            (MENU_PATH, MENU) => vec![
                ("Version", Value::U32(3)),
                ("Status", Value::Str("normal")),
                ("TextDirection", Value::Str("ltr")),
                ("IconThemePath", Value::NoStrings),
            ],
            _ => Vec::new(),
        }
    }

    fn get_property(&self, path: &str, call: &Received) -> Reply {
        let mut args = call.args();
        let (Some(interface), Some(name)) = (args.string(), args.string()) else {
            return Err(INVALID_ARGS);
        };
        let properties = self.properties(path, &interface);
        let (_, value) = properties
            .iter()
            .find(|(n, _)| *n == name)
            .ok_or(UNKNOWN_PROPERTY)?;
        let mut body = Writer::default();
        value.write(&mut body);
        Ok(("v", body))
    }

    fn get_all_properties(&self, path: &str, call: &Received) -> Reply {
        let interface = call.args().string().ok_or(INVALID_ARGS)?;
        let mut body = Writer::default();
        write_dict(&mut body, &self.properties(path, &interface));
        Ok(("a{sv}", body))
    }

    // -----------------------------------------------------------------------
    // Menu

    fn get_layout(&self, call: &Received) -> Reply {
        let mut args = call.args();
        let (Some(id), Some(depth)) = (args.i32(), args.i32()) else {
            return Err(INVALID_ARGS);
        };
        if id != ROOT_ID && !ROWS.contains(&id) {
            return Err(INVALID_ARGS);
        }
        let mut body = Writer::default();
        body.u32(self.revision);
        self.write_node(&mut body, id, depth != 0);
        Ok(("u(ia{sv}av)", body))
    }

    /// Writes a menu row, or the whole menu for `ROOT_ID`.
    fn write_node(&self, w: &mut Writer, id: i32, with_children: bool) {
        let label;
        let properties = match (id, format_of(id)) {
            (_, Some(format)) => {
                label = format.format(self.color);
                vec![
                    ("label", Value::Str(&label)),
                    ("toggle-type", Value::Str("radio")),
                    ("toggle-state", Value::I32((format == self.selected) as i32)),
                ]
            }
            (ROOT_ID, _) => vec![("children-display", Value::Str("submenu"))],
            (TITLE_ID, _) => vec![
                ("label", Value::Str("Color picker")),
                ("icon-data", Value::Bytes(&self.swatch)),
                ("enabled", Value::Bool(false)),
            ],
            _ => vec![("type", Value::Str("separator"))],
        };
        w.struct_(|w| {
            w.i32(id);
            write_dict(w, &properties);
            w.array(1, |w| {
                if id == ROOT_ID && with_children {
                    for child in ROWS {
                        w.variant(NODE, |w| self.write_node(w, child, false));
                    }
                }
            });
        });
    }
}

/// The format in the menu row `id`.
fn format_of(id: i32) -> Option<Format> {
    let index = usize::try_from(id).ok()?.checked_sub(1)?;
    Format::ALL.get(index).copied()
}

/// The menu row that an `Event` call reports as clicked.
fn clicked_id(call: &Received) -> Option<i32> {
    let mut args = call.args();
    let id = args.i32()?;
    (args.string()? == "clicked").then_some(id)
}

/// Whether `signal` says that a panel took over the tray.
fn panel_started(signal: &Received) -> bool {
    if signal.sender.as_deref() != Some(dbus::BUS_NAME)
        || signal.member.as_deref() != Some("NameOwnerChanged")
    {
        return false;
    }
    let mut args = signal.args();
    let (name, _old_owner, new_owner) = (args.string(), args.string(), args.string());
    name.as_deref() == Some(WATCHER) && new_owner.is_some_and(|owner| !owner.is_empty())
}

/// A property value. The panel drops the whole menu if a type is wrong.
enum Value<'a> {
    Str(&'a str),
    Path(&'a str),
    Bool(bool),
    U32(u32),
    I32(i32),
    Bytes(&'a [u8]),
    /// An empty list of strings.
    NoStrings,
    /// A list with one square image: its size and its ARGB bytes.
    Pixmap(i32, &'a [u8]),
}

impl Value<'_> {
    /// Writes the value as a variant.
    fn write(&self, w: &mut Writer) {
        match *self {
            Value::Str(v) => w.variant("s", |w| w.str(v)),
            Value::Path(v) => w.variant("o", |w| w.str(v)),
            Value::Bool(v) => w.variant("b", |w| w.bool(v)),
            Value::U32(v) => w.variant("u", |w| w.u32(v)),
            Value::I32(v) => w.variant("i", |w| w.i32(v)),
            Value::Bytes(v) => w.variant("ay", |w| w.array(1, |w| w.buf.extend(v))),
            Value::NoStrings => w.variant("as", |w| w.array(4, |_| {})),
            Value::Pixmap(size, pixels) => w.variant("a(iiay)", |w| {
                w.array(8, |w| {
                    w.struct_(|w| {
                        w.i32(size);
                        w.i32(size);
                        w.array(1, |w| w.buf.extend(pixels));
                    });
                });
            }),
        }
    }
}

/// Writes properties as `a{sv}`.
fn write_dict(w: &mut Writer, entries: &[(&str, Value)]) {
    w.array(8, |w| {
        for (name, value) in entries {
            w.struct_(|w| {
                w.str(name);
                value.write(w);
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    const COLOR: u32 = 0x001e_90ff;

    fn tray() -> Tray {
        Tray::new(COLOR, Arc::new(Mutex::new("#1E90FF".into())))
    }

    fn receive(bytes: &[u8]) -> Received {
        dbus::read_message(&mut &bytes[..]).unwrap()
    }

    fn call(path: &str, interface: &str, member: &str, args: impl FnOnce(&mut Writer)) -> Received {
        let mut body = Writer::default();
        args(&mut body);
        // The handlers don't look at the signature.
        receive(&dbus::method_call(
            50, ":1.1", path, interface, member, "s", &body.buf,
        ))
    }

    fn event(id: i32, kind: &str) -> Received {
        call(MENU_PATH, MENU, "Event", |w| {
            w.i32(id);
            w.str(kind);
            w.variant("i", |w| w.i32(0));
            w.u32(0);
        })
    }

    /// The only message in `response`.
    fn single(response: &[Vec<u8>]) -> Received {
        assert_eq!(response.len(), 1);
        receive(&response[0])
    }

    fn contains(message: &[u8], text: &str) -> bool {
        message.windows(text.len()).any(|w| w == text.as_bytes())
    }

    #[test]
    fn get_returns_a_variant() {
        let get = |interface: &str, name: &str| {
            tray().handle(&call(ITEM_PATH, PROPERTIES, "Get", |w| {
                w.str(interface);
                w.str(name);
            }))
        };
        let reply = single(&get(ITEM, "Menu"));
        assert_eq!(reply.kind, dbus::METHOD_RETURN);
        assert_eq!(reply.reply_serial, Some(50));
        let mut args = reply.args();
        assert_eq!(args.sig().as_deref(), Some(&b"o"[..]));
        assert_eq!(args.string().as_deref(), Some(MENU_PATH));

        let reply = single(&get(ITEM, "Nonsense"));
        assert_eq!(reply.error_name.as_deref(), Some(UNKNOWN_PROPERTY));
    }

    #[test]
    fn get_all_lists_the_properties() {
        let response = tray().handle(&call(ITEM_PATH, PROPERTIES, "GetAll", |w| w.str(ITEM)));
        assert_eq!(single(&response).kind, dbus::METHOD_RETURN);
        for name in ["IconPixmap", "ItemIsMenu", "cosmic-color-picker"] {
            assert!(contains(&response[0], name), "{name}");
        }
    }

    #[test]
    fn layout_has_all_rows() {
        let response = tray().handle(&call(MENU_PATH, MENU, "GetLayout", |w| {
            w.i32(ROOT_ID);
            w.i32(-1);
            w.array(4, |_| {});
        }));
        let reply = single(&response);
        assert_eq!(reply.args().u32(), Some(1)); // revision
        for text in [
            "Color picker",
            "#1E90FF",
            "rgb(30, 144, 255)",
            "hsl(210, 100%, 56%)",
            "separator",
        ] {
            assert!(contains(&response[0], text), "{text}");
        }
    }

    #[test]
    fn clicking_a_value_switches_the_clipboard() {
        let mut tray = tray();
        for (id, text) in [
            (2, "rgb(30, 144, 255)"),
            (3, "hsl(210, 100%, 56%)"),
            (1, "#1E90FF"),
        ] {
            let response = tray.handle(&event(id, "clicked"));
            assert_eq!(*tray.text.lock().unwrap(), text);
            assert_eq!(response.len(), 2);
            assert_eq!(receive(&response[0]).reply_serial, Some(50));
            let signal = receive(&response[1]);
            assert_eq!(signal.kind, dbus::SIGNAL);
            assert_eq!(signal.member.as_deref(), Some("LayoutUpdated"));
            assert_eq!(signal.args().u32(), Some(tray.revision));
        }
    }

    #[test]
    fn other_events_change_nothing() {
        let mut tray = tray();
        for (id, kind) in [
            (0, "opened"),
            (2, "hovered"),
            (SEPARATOR_ID, "clicked"),
            (TITLE_ID, "clicked"),
            (-1, "clicked"),
            (99, "clicked"),
        ] {
            let response = tray.handle(&event(id, kind));
            assert_eq!(single(&response).kind, dbus::METHOD_RETURN, "{id} {kind}");
        }
        assert_eq!(*tray.text.lock().unwrap(), "#1E90FF");
        assert_eq!(tray.revision, 1);
    }

    #[test]
    fn unknown_methods_get_an_error() {
        let reply = single(&tray().handle(&call(ITEM_PATH, ITEM, "Activate", |_| {})));
        assert_eq!(reply.error_name.as_deref(), Some(UNKNOWN_METHOD));
    }

    #[test]
    fn no_reply_when_none_is_expected() {
        let mut opened = event(ROOT_ID, "opened");
        opened.flags = dbus::NO_REPLY_EXPECTED;
        assert!(tray().handle(&opened).is_empty());
    }

    #[test]
    fn registers_again_when_a_panel_starts() {
        let changed = |sender: &str, new_owner: &str| {
            let mut body = Writer::default();
            body.str(WATCHER);
            body.str("");
            body.str(new_owner);
            let mut signal = receive(&dbus::signal(
                9,
                dbus::BUS_PATH,
                dbus::BUS_NAME,
                "NameOwnerChanged",
                "sss",
                &body.buf,
            ));
            signal.sender = Some(sender.into());
            tray().handle(&signal)
        };
        let message = single(&changed(dbus::BUS_NAME, ":1.7"));
        assert_eq!(
            message.member.as_deref(),
            Some("RegisterStatusNotifierItem")
        );
        // The panel went away, or someone else pretends to be the bus.
        assert!(changed(dbus::BUS_NAME, "").is_empty());
        assert!(changed(":1.66", ":1.7").is_empty());
    }

    #[test]
    fn malformed_calls_never_panic() {
        for (path, interface, member) in [
            (ITEM_PATH, PROPERTIES, "Get"),
            (ITEM_PATH, PROPERTIES, "GetAll"),
            (MENU_PATH, MENU, "GetLayout"),
            (MENU_PATH, MENU, "Event"),
            (MENU_PATH, MENU, "AboutToShow"),
        ] {
            for length in 0..24 {
                for byte in [0x00, 0x01, 0x7f, 0xff] {
                    let garbage = call(path, interface, member, |w| {
                        w.buf.extend(vec![byte; length]);
                    });
                    let response = tray().handle(&garbage);
                    assert_eq!(response.len(), 1);
                }
            }
        }
    }

    /// Shows a real tray icon for 20 seconds.
    /// Run with `cargo test -- --ignored --nocapture real_tray`.
    #[test]
    #[ignore]
    fn real_tray() {
        let text = Arc::new(Mutex::new(String::from("#1E90FF")));
        let served = Arc::clone(&text);
        let (failed, failure) = mpsc::channel();
        thread::spawn(move || failed.send(run(COLOR, text)));
        if let Ok(result) = failure.recv_timeout(Duration::from_secs(20)) {
            panic!("the tray icon ended early: {result:?}");
        }
        println!("clipboard text: {}", served.lock().unwrap());
    }
}
