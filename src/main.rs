//! cosmic-color-picker: pick a color from the screen on the COSMIC desktop.
//!
//! Run it (e.g. from a keyboard shortcut). The screen freezes and a magnifier
//! follows the pointer, more slowly when the pointer moves slowly. Scrolling
//! zooms. Left click copies the hovered color as `#RRGGBB` and shows a toast;
//! Escape or right click cancels. While the color is in the
//! clipboard, a tray icon shows it and offers it in other formats.

mod capture;
mod clipboard;
mod color;
mod dbus;
mod magnifier;
mod motion;
mod notify;
mod overlay;
mod screens;
mod swatch;
mod tray;

use std::io::Write;
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use wayland_client::{Connection, globals::registry_queue_init};

use crate::clipboard::Forked;
use crate::overlay::{App, Outcome};
use crate::screens::Screen;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("cosmic-color-picker: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let conn = Connection::connect_to_env()
        .context("can't connect to the Wayland compositor (is this a Wayland session?)")?;
    let (globals, mut queue) =
        registry_queue_init::<App>(&conn).context("reading Wayland globals")?;
    let qh = queue.handle();
    let mut app = App::new(&globals, &qh)?;

    // Monitors, their layout and the seat arrive over the next roundtrips.
    queue.roundtrip(&mut app)?;
    queue.roundtrip(&mut app)?;

    let (outputs, layout): (Vec<_>, Vec<_>) = app.outputs().into_iter().unzip();
    if outputs.is_empty() {
        bail!("no monitors found");
    }
    // Fail now, before the screen freezes, if there is nothing to copy to.
    app.init_clipboard(&qh)?;

    // Freeze the screen: capture every monitor before anything is shown.
    let capture = capture::capture_outputs(&conn, &globals, app.shm(), &outputs, app.pointer())?;
    app.screens = layout
        .into_iter()
        .zip(capture.shots)
        .map(|(logical, shot)| Screen { logical, shot })
        .collect();

    app.create_overlays(&qh, outputs)?;
    // Show the magnifier at once instead of waiting for the first pointer motion.
    if let Some(cursor) = capture.cursor {
        app.set_initial_pointer(cursor.output, cursor.x, cursor.y);
    }
    while app.outcome.is_none() {
        queue.blocking_dispatch(&mut app)?;
    }

    let Some(Outcome::Picked { color, serial }) = app.outcome else {
        return Ok(()); // Cancelled with Escape or right click.
    };

    app.set_clipboard(&qh, color, serial)?;
    app.close_overlays();
    queue.roundtrip(&mut app)?;

    // The clipboard only lives as long as this process, so continue in the
    // background. The original process shows the toast and ends.
    match clipboard::daemonize().context("starting the background process")? {
        Forked::Parent => {
            if let Err(e) = notify::notify_copied(color) {
                eprintln!("cosmic-color-picker: couldn't show the notification: {e}");
            }
            clipboard::exit_parent();
        }
        Forked::Child => {
            // The tray icon is optional: without it, the clipboard still works.
            // No eprintln: it panics if the terminal has been closed.
            if let Err(e) = tray::spawn(color, app.clipboard_text()) {
                let _ = writeln!(std::io::stderr(), "cosmic-color-picker: tray icon: {e}");
            }
            while !app.clipboard_lost {
                queue.blocking_dispatch(&mut app)?;
            }
            Ok(())
        }
    }
}
