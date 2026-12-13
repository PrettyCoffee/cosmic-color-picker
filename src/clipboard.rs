//! Clipboard helpers.
//!
//! On Wayland the program that copied something has to stay alive and hand
//! the data to every app that pastes. So after a copy the picker forks into
//! the background and keeps serving the color until another app takes over
//! the clipboard (see `App` in `overlay.rs`).

/// MIME types offered for the copied text.
pub const MIME_TYPES: [&str; 5] = [
    "text/plain;charset=utf-8",
    "text/plain",
    "UTF8_STRING",
    "STRING",
    "TEXT",
];

/// `0x00RRGGBB` → `#RRGGBB`.
pub fn format_hex(color: u32) -> String {
    format!("#{:06X}", color & 0x00ff_ffff)
}

/// Which side of [`daemonize`] we're on.
pub enum Forked {
    /// The original process. It must not touch the Wayland connection any
    /// more and should end soon with [`exit_parent`].
    Parent,
    /// The background process that keeps serving the clipboard.
    Child,
}

/// Forks into the background. The child starts a new session, so closing the
/// terminal that started the picker doesn't kill it.
///
/// Must be called while the program is single-threaded (it is).
pub fn daemonize() -> std::io::Result<Forked> {
    // SAFETY: the program has only one thread, so the child gets a complete
    // copy of the process state.
    match unsafe { libc::fork() } {
        -1 => Err(std::io::Error::last_os_error()),
        0 => {
            // SAFETY: plain syscall without pointer arguments.
            unsafe { libc::setsid() };
            Ok(Forked::Child)
        }
        _ => Ok(Forked::Parent),
    }
}

/// Ends the parent after [`daemonize`] without running destructors, which
/// would otherwise try to clean up Wayland objects the child still uses.
pub fn exit_parent() -> ! {
    // SAFETY: `_exit` ends the process immediately; nothing is touched afterwards.
    unsafe { libc::_exit(0) }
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
}
