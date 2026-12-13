# cosmic-color-picker

A screen color picker for the COSMIC desktop (Pop!_OS, Wayland). It is a single binary with no configuration and no runtime files.

When you run it, every monitor freezes and a round magnifier follows the pointer. The magnifier shows a pixel grid, and the hovered pixel is outlined with its color in the outer ring.

- **Left click** copies the color as `#RRGGBB` and shows a "Color copied" notification.
- **Escape** or **right click** cancels without copying.

After a copy, a small background process keeps the color in the clipboard. Wayland requires this, because the clipboard content belongs to the program that copied it. The background process exits as soon as anything else is copied.

## Build

You need Rust (via [rustup](https://rustup.rs)). No system packages are needed.

```sh
cargo build --release --locked
```

The binary is `target/release/cosmic-color-picker`. It only needs glibc, so you can copy it anywhere, e.g. `~/.local/bin/`.

## Keyboard shortcut

COSMIC Settings → Keyboard → Keyboard Shortcuts → Custom Shortcuts → Add shortcut:

- **Command:** the absolute path to the binary, e.g. `/home/you/.local/bin/cosmic-color-picker`
- **Shortcut:** any key combination you like

## Requirements

The compositor must support `wlr-layer-shell`, `ext-image-copy-capture-v1` and `wp-viewporter`. COSMIC (`cosmic-comp`) supports all three. Notifications go to whichever notification service is running (on COSMIC, `cosmic-notifications`). Do Not Disturb hides them; the copy still works.

## Development

```sh
cargo test --locked                                         # unit tests
cargo test --locked -- --ignored live_capture --nocapture   # captures your monitors, prints sizes only
cargo test --locked -- --ignored real_toast                 # sends one real notification
cargo clippy --locked --all-targets -- -D warnings
```

### Dependencies

`Cargo.lock` is committed, and all builds use `--locked`, so Cargo checks every crate against the checksums in the lockfile.

Run `scripts/audit-deps.sh` before the first build and after every `cargo update`. It checks every locked crate version against OSV, which includes the RustSec advisory database. It also flags versions published less than 14 days ago (set `MIN_AGE_DAYS` to change the limit). Hold such versions back with:

```sh
cargo update -p <crate> --precise <older-version>
```
