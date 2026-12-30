# cosmic-color-picker

> [!WARNING]
> **This project is vibe coded and code has only been partially reviewed.**

A screen color picker for the COSMIC desktop (Pop!_OS, Wayland). It is a single binary with no configuration and no runtime files.

When you run it, every monitor freezes and a round magnifier follows the pointer. The magnifier shows a pixel grid, and the hovered pixel is outlined with its color in the outer ring.

- **Move slowly** to hit single pixels: the magnifier then moves at a quarter of the pointer speed. Fast movements are not slowed down.
- **Scroll** to zoom in or out. Zooming in also makes slow movements finer. Every pick starts at the default zoom.
- **Left click** copies the color as `#RRGGBB` and shows a "Color copied" notification.
- **Escape** or **right click** cancels without copying.

After a copy, a small background process keeps the color in the clipboard. Wayland requires this, because the clipboard content belongs to the program that copied it. The background process exits as soon as anything else is copied.

### Tray icon

While the color is in the clipboard, the panel shows a tray icon filled with it. Click the icon to open a menu with a swatch and the color as hex, RGB and HSL. Click a value to put that format into the clipboard instead. The check mark shows the current one.

The icon disappears when anything else is copied. The next pick always copies hex again.

## Build

You need Rust (via [rustup](https://rustup.rs)). No system packages are needed.

```sh
cargo build --release --locked
```

The binary is `target/release/cosmic-color-picker`. It only needs glibc, so you can copy it anywhere, e.g. `~/.local/bin/`.

## Keyboard shortcut

COSMIC Settings → Input devices → Keyboard → View and customize shortcuts → Custom → Add shortcut:

- **Command:** the absolute path to the binary, e.g. `/home/you/.local/bin/cosmic-color-picker`
- **Shortcut:** any key combination you like (e.g. super + shift + c)

## Requirements

The compositor must support `wlr-layer-shell`, `ext-image-copy-capture-v1` and `wp-viewporter`. COSMIC (`cosmic-comp`) supports all three. Notifications go to whichever notification service is running (on COSMIC, `cosmic-notifications`). Do Not Disturb hides them; the copy still works.

The slowdown needs `relative-pointer-unstable-v1`, which COSMIC also supports. Without it, the magnifier follows the pointer at normal speed.

The tray icon needs a panel with a system tray (on COSMIC, the "Notifications Tray" applet). Without one there is no icon, but the copy still works.

## Development

```sh
# Format code
cargo fmt
# Lint code
cargo clippy --locked --all-targets -- -D warnings
# Run unit tests
cargo test --locked
```

### Dependencies

`Cargo.lock` is committed, and all builds use `--locked`, so Cargo checks every crate against the checksums in the lockfile.

- **14-day waiting period:** `.cargo/config.toml` sets Cargo's `registry.global-min-publish-age = "14 days"`.
- **Audit:** run `cargo deny --locked check` before the first build and after every `cargo update`. It needs [cargo-deny](https://github.com/EmbarkStudios/cargo-deny) and is configured in `deny.toml`.

### CI and releases

GitHub Actions (`.github/workflows/ci.yml`) runs on every push to `main` and on every pull request:

- **Checks:** formatting, clippy, tests and a release build. It also checks that the binary links no system Wayland or xkbcommon library.
- **Dependency audit:** `cargo deny --locked check`. It also runs daily, to catch new advisories for crates already in use.

To publish a release:

1. Bump `version` in `Cargo.toml` and commit.
2. Tag and push it, e.g. `git tag v0.1.1 && git push`.

After the checks and the audit pass, the workflow publishes a GitHub Release. It contains `cosmic-color-picker-<tag>-x86_64-linux.tar.gz` (only the binary) and a `.sha256` checksum. Verify a download with `sha256sum -c <file>.sha256`. The tag must match the `Cargo.toml` version, or the release is refused.
