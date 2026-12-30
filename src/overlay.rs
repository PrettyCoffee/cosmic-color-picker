//! The full-screen overlay on every monitor, the magnifier, input and clipboard.

use std::io::Write;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, FrameCallbackData, Region},
    data_device_manager::{
        DataDeviceManagerState, WritePipe,
        data_device::{DataDevice, DataDeviceHandler},
        data_offer::{DataOfferHandler, DragOffer},
        data_source::{CopyPasteSource, DataSourceHandler},
    },
    delegate_dispatch2, delegate_registry,
    dispatch2::Dispatch2,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        Capability, SeatHandler, SeatState,
        pointer::{PointerEvent, PointerEventKind, PointerHandler},
        relative_pointer::{RelativeMotionEvent, RelativePointerHandler, RelativePointerState},
    },
    shell::{
        WaylandSurface,
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
    },
    shm::{
        Shm, ShmHandler,
        slot::{Buffer, SlotPool},
    },
    subcompositor::SubcompositorState,
};
use wayland_client::{
    Connection, QueueHandle, WEnum,
    globals::GlobalList,
    protocol::{
        wl_data_device::WlDataDevice,
        wl_data_device_manager::DndAction,
        wl_data_source::WlDataSource,
        wl_keyboard::{self, KeyState, WlKeyboard},
        wl_output::{self, WlOutput},
        wl_pointer::WlPointer,
        wl_seat::WlSeat,
        wl_shm,
        wl_subsurface::WlSubsurface,
        wl_surface::WlSurface,
    },
};
use wayland_protocols::wp::{
    relative_pointer::zv1::client::zwp_relative_pointer_v1::ZwpRelativePointerV1,
    viewporter::client::{
        wp_viewport::{self, WpViewport},
        wp_viewporter::{self, WpViewporter},
    },
};

use crate::clipboard;
use crate::color::format_hex;
use crate::magnifier::{self, Clip, Geometry};
use crate::motion::{self, ScrollSteps, Slowdown};
use crate::screens::{self, Rect, Screen};

/// Linux input event codes (linux/input-event-codes.h).
const KEY_ESC: u32 = 1;
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;

/// Redraw anyway if the compositor hasn't sent a frame callback in this long.
const FRAME_TIMEOUT: Duration = Duration::from_millis(100);

/// How the picking ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Cancelled,
    Picked { color: u32, serial: u32 },
}

pub struct App {
    registry_state: RegistryState,
    output_state: OutputState,
    seat_state: SeatState,
    compositor: CompositorState,
    subcompositor: SubcompositorState,
    shm: Shm,
    layer_shell: LayerShell,
    data_device_manager: DataDeviceManagerState,
    viewporter: WpViewporter,
    relative_pointer_state: RelativePointerState,

    /// One per monitor, in the same order as `overlays`.
    pub screens: Vec<Screen>,
    overlays: Vec<Overlay>,

    pointer: Option<WlPointer>,
    /// Reports how far the pointer moved. `None` if the compositor doesn't
    /// support it; then the magnifier follows the pointer position.
    relative_pointer: Option<ZwpRelativePointerV1>,
    keyboard: Option<WlKeyboard>,
    data_device: Option<DataDevice>,

    /// Index of the monitor under the center of the magnifier.
    hovered: Option<usize>,
    /// Center of the magnifier on the hovered monitor, in surface-local
    /// logical pixels. Because slow movements are damped, the (hidden) pointer
    /// can be somewhere else.
    pointer_pos: (f64, f64),
    /// The last monitor and position of the hidden pointer the compositor told us.
    reported_pos: Option<(usize, (f64, f64))>,
    /// The magnifier already moved by a relative movement in this pointer frame.
    moved_relative: bool,
    slowdown: Slowdown,
    scroll: ScrollSteps,
    zoom: usize,
    needs_redraw: bool,
    frame_pending: bool,
    last_draw: Instant,

    pub outcome: Option<Outcome>,
    clipboard_source: Option<CopyPasteSource>,
    /// What the next paste gets. The tray menu changes it to switch the format.
    clipboard_text: Arc<Mutex<String>>,
    /// Another app took over the clipboard; the background process can end.
    pub clipboard_lost: bool,
}

/// The overlay on one monitor.
struct Overlay {
    output: WlOutput,
    layer: LayerSurface,
    viewport: WpViewport,
    configured: bool,
    /// Holds the frozen screenshot shown as the background.
    _background: Option<(SlotPool, Buffer)>,

    magnifier: WlSurface,
    magnifier_sub: WlSubsurface,
    magnifier_viewport: WpViewport,
    magnifier_pool: SlotPool,
    magnifier_buffers: Vec<Buffer>,
    geometry: Geometry,
    magnifier_visible: bool,
}

impl Drop for Overlay {
    fn drop(&mut self) {
        // Roles and helpers go before their surfaces. The layer surface
        // destroys itself and its wl_surface when it's dropped after this.
        self.magnifier_viewport.destroy();
        self.magnifier_sub.destroy();
        self.magnifier.destroy();
        self.viewport.destroy();
    }
}

impl App {
    pub fn new(globals: &GlobalList, qh: &QueueHandle<App>) -> Result<App> {
        let compositor = CompositorState::bind(globals, qh).context("wl_compositor is missing")?;
        let subcompositor =
            SubcompositorState::bind(compositor.wl_compositor().clone(), globals, qh)
                .context("wl_subcompositor is missing")?;
        Ok(App {
            registry_state: RegistryState::new(globals),
            output_state: OutputState::new(globals, qh),
            seat_state: SeatState::new(globals, qh),
            shm: Shm::bind(globals, qh).context("wl_shm is missing")?,
            layer_shell: LayerShell::bind(globals, qh)
                .context("the compositor doesn't support layer shell")?,
            data_device_manager: DataDeviceManagerState::bind(globals, qh)
                .context("wl_data_device_manager is missing")?,
            viewporter: globals
                .bind(qh, 1..=1, ViewporterData)
                .context("wp_viewporter is missing")?,
            relative_pointer_state: RelativePointerState::bind(globals, qh),
            compositor,
            subcompositor,
            screens: Vec::new(),
            overlays: Vec::new(),
            pointer: None,
            relative_pointer: None,
            keyboard: None,
            data_device: None,
            hovered: None,
            pointer_pos: (0.0, 0.0),
            reported_pos: None,
            moved_relative: false,
            slowdown: Slowdown::default(),
            scroll: ScrollSteps::default(),
            zoom: magnifier::DEFAULT_ZOOM,
            needs_redraw: false,
            frame_pending: false,
            last_draw: Instant::now(),
            outcome: None,
            clipboard_source: None,
            clipboard_text: Arc::default(),
            clipboard_lost: false,
        })
    }

    pub fn shm(&self) -> &Shm {
        &self.shm
    }

    pub fn pointer(&self) -> Option<&WlPointer> {
        self.pointer.as_ref()
    }

    /// Places the magnifier at the pointer position found during capture, so
    /// it shows up before the pointer first moves. `x`, `y` are pixels of the
    /// screenshot of monitor `index`.
    pub fn set_initial_pointer(&mut self, index: usize, x: i32, y: i32) {
        let Some(screen) = self.screens.get(index) else {
            return;
        };
        if self.hovered.is_none() {
            self.hovered = Some(index);
            self.pointer_pos = (
                (x as f64 + 0.5) / screen.scale_x(),
                (y as f64 + 0.5) / screen.scale_y(),
            );
            self.needs_redraw = true;
        }
    }

    /// Sets up the clipboard on the first seat. SCTK reports seats that exist
    /// at startup only through `SeatState`, not through `new_seat`, so this
    /// must be called after the initial roundtrips.
    pub fn init_clipboard(&mut self, qh: &QueueHandle<App>) -> Result<()> {
        if self.data_device.is_none() {
            let seat = self
                .seat_state
                .seats()
                .next()
                .context("no seat found, so there is no clipboard to copy to")?;
            self.data_device = Some(self.data_device_manager.get_data_device(qh, &seat));
        }
        Ok(())
    }

    /// All monitors with their place in the global layout (logical pixels).
    pub fn outputs(&self) -> Vec<(WlOutput, Rect)> {
        self.output_state
            .outputs()
            .filter_map(|output| {
                let info = self.output_state.info(&output)?;
                let (x, y) = info.logical_position.unwrap_or(info.location);
                let (w, h) = info.logical_size.unwrap_or_else(|| {
                    // Without xdg-output: derive it from the mode, scale and rotation.
                    let mode = info
                        .modes
                        .iter()
                        .find(|m| m.current)
                        .map(|m| m.dimensions)
                        .unwrap_or((0, 0));
                    let s = info.scale_factor.max(1);
                    let (w, h) = (mode.0 / s, mode.1 / s);
                    match info.transform {
                        wl_output::Transform::_90
                        | wl_output::Transform::_270
                        | wl_output::Transform::Flipped90
                        | wl_output::Transform::Flipped270 => (h, w),
                        _ => (w, h),
                    }
                });
                (w > 0 && h > 0).then_some((output, Rect { x, y, w, h }))
            })
            .collect()
    }

    /// Creates one overlay per monitor. `screens` must already hold the screenshots.
    pub fn create_overlays(&mut self, qh: &QueueHandle<App>, outputs: Vec<WlOutput>) -> Result<()> {
        for (index, output) in outputs.into_iter().enumerate() {
            let surface = self.compositor.create_surface(qh);
            let layer = self.layer_shell.create_layer_surface(
                qh,
                surface,
                Layer::Overlay,
                Some("cosmic-color-picker"),
                Some(&output),
            );
            layer.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
            layer.set_exclusive_zone(-1);
            layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
            layer.set_size(0, 0);
            let viewport = self
                .viewporter
                .get_viewport(layer.wl_surface(), qh, ViewporterData);

            let (magnifier_sub, magnifier) = self
                .subcompositor
                .create_subsurface(layer.wl_surface().clone(), qh);
            // The magnifier must not catch pointer events, or they would arrive
            // in its own coordinates instead of the monitor's.
            let empty = Region::new(&self.compositor).context("creating an input region")?;
            magnifier.set_input_region(Some(empty.wl_region()));
            let magnifier_viewport = self.viewporter.get_viewport(&magnifier, qh, ViewporterData);

            let geometry = Geometry::new(self.screens[index].scale_x(), self.zoom);
            let magnifier_pool =
                SlotPool::new((geometry.side * geometry.side * 4) as usize * 2, &self.shm)
                    .context("allocating magnifier buffers")?;

            // The first commit without a buffer asks the compositor for a configure.
            layer.commit();

            self.overlays.push(Overlay {
                output,
                layer,
                viewport,
                configured: false,
                _background: None,
                magnifier,
                magnifier_sub,
                magnifier_viewport,
                magnifier_pool,
                magnifier_buffers: Vec::new(),
                geometry,
                magnifier_visible: false,
            });
        }
        Ok(())
    }

    /// Sets the clipboard to `color`. The `serial` of the click proves to the
    /// compositor that the user asked for it.
    pub fn set_clipboard(&mut self, qh: &QueueHandle<App>, color: u32, serial: u32) -> Result<()> {
        let device = self
            .data_device
            .as_ref()
            .context("no clipboard available (no seat)")?;
        let source = self
            .data_device_manager
            .create_copy_paste_source(qh, clipboard::MIME_TYPES);
        source.set_selection(device, serial);
        self.clipboard_text = Arc::new(Mutex::new(format_hex(color)));
        self.clipboard_source = Some(source);
        Ok(())
    }

    /// The text being served, shared with the tray menu.
    pub fn clipboard_text(&self) -> Arc<Mutex<String>> {
        Arc::clone(&self.clipboard_text)
    }

    /// Removes all overlays from the screen.
    pub fn close_overlays(&mut self) {
        self.overlays.clear();
        self.screens.clear();
        self.hovered = None;
    }

    fn finish(&mut self, outcome: Outcome) {
        if self.outcome.is_none() {
            self.outcome = Some(outcome);
        }
    }

    fn overlay_for_surface(&self, surface: &WlSurface) -> Option<usize> {
        self.overlays
            .iter()
            .position(|o| o.layer.wl_surface() == surface)
    }

    /// Drops the overlay and screen at `index`, e.g. when a monitor was unplugged.
    fn remove_overlay(&mut self, index: usize) {
        self.overlays.remove(index);
        self.screens.remove(index);
        self.hovered = match self.hovered {
            Some(h) if h == index => None,
            Some(h) if h > index => Some(h - 1),
            other => other,
        };
        if self.overlays.is_empty() {
            self.finish(Outcome::Cancelled);
        }
    }

    /// Puts the center of the magnifier at `position` on monitor `index`.
    fn jump_to(&mut self, qh: &QueueHandle<App>, index: usize, position: (f64, f64)) {
        self.hovered = Some(index);
        self.pointer_pos = position;
        self.request_redraw(qh);
    }

    /// Handles a pointer position from the compositor. Usually the magnifier
    /// ignores it and goes by relative movements. It follows the position at
    /// the start, and for devices that only report positions, like tablets.
    fn pointer_reported(
        &mut self,
        qh: &QueueHandle<App>,
        index: usize,
        position: (f64, f64),
        moved_relative: bool,
    ) {
        let reported = Some((index, position));
        let previous = std::mem::replace(&mut self.reported_pos, reported);
        // The compositor may repeat a position without any movement. Following
        // it would make the magnifier jump back to the hidden pointer.
        let moved_absolute = !moved_relative && previous != reported;
        if previous.is_none() || self.hovered.is_none() || moved_absolute {
            self.jump_to(qh, index, position);
        }
    }

    /// Zooms by `steps` levels; positive zooms in.
    fn zoom_by(&mut self, qh: &QueueHandle<App>, steps: i32) {
        let zoom = magnifier::zoom_by(self.zoom, steps);
        if zoom == self.zoom {
            return;
        }
        self.zoom = zoom;
        // The buffers still fit: zooming doesn't change the size of the magnifier.
        for (overlay, screen) in self.overlays.iter_mut().zip(&self.screens) {
            overlay.geometry = Geometry::new(screen.scale_x(), zoom);
        }
        self.request_redraw(qh);
    }

    fn request_redraw(&mut self, qh: &QueueHandle<App>) {
        self.needs_redraw = true;
        if !self.frame_pending || self.last_draw.elapsed() > FRAME_TIMEOUT {
            self.draw(qh);
        }
    }

    /// Draws the magnifier on every monitor it overlaps and hides it elsewhere.
    fn draw(&mut self, qh: &QueueHandle<App>) {
        let Some(hovered) = self.hovered else { return };
        if self.outcome.is_some() {
            return;
        }
        self.needs_redraw = false;

        let screens = &self.screens;
        let home = &screens[hovered];
        let (lx, ly) = self.pointer_pos;
        let (px, py) = home.pixel_at(lx, ly);
        let (gx, gy) = home.to_global(lx, ly);
        let sample = |dx: i32, dy: i32| screens::sample(screens, hovered, px + dx, py + dy);

        for (index, overlay) in self.overlays.iter_mut().enumerate() {
            if !overlay.configured {
                continue;
            }
            let screen = &screens[index];
            let g = overlay.geometry;
            let size = g.logical_size;
            // Top-left corner of the magnifier, in global logical pixels.
            let left = (gx - size as f64 / 2.0).round() as i32;
            let top = (gy - size as f64 / 2.0).round() as i32;
            let area = Rect {
                x: left,
                y: top,
                w: size,
                h: size,
            };

            if !area.intersects(&screen.logical) {
                overlay.hide_magnifier();
                continue;
            }

            // Only draw the part that lies on this monitor.
            let scale = g.side as f64 / size as f64;
            let to_buffer = |v: i32| (v as f64 * scale).round() as i32;
            let clip = Clip {
                x0: to_buffer(screen.logical.x - left).clamp(0, g.side),
                y0: to_buffer(screen.logical.y - top).clamp(0, g.side),
                x1: to_buffer(screen.logical.x + screen.logical.w - left).clamp(0, g.side),
                y1: to_buffer(screen.logical.y + screen.logical.h - top).clamp(0, g.side),
            };

            let Some(buffer_index) = overlay.free_magnifier_buffer() else {
                // The compositor still holds every buffer; try again next frame.
                self.needs_redraw = true;
                continue;
            };
            let buffer = &overlay.magnifier_buffers[buffer_index];
            let Some(canvas) = buffer.canvas(&mut overlay.magnifier_pool) else {
                continue;
            };
            magnifier::render(canvas, &g, clip, sample);

            if buffer.attach_to(&overlay.magnifier).is_err() {
                continue;
            }
            overlay.magnifier.damage_buffer(0, 0, g.side, g.side);
            overlay.magnifier_viewport.set_destination(size, size);
            overlay.magnifier.commit();
            overlay
                .magnifier_sub
                .set_position(left - screen.logical.x, top - screen.logical.y);
            overlay.magnifier_visible = true;
            overlay.layer.commit();
        }

        // Ask for a frame callback on the hovered monitor even if nothing could
        // be drawn there, so a skipped frame is retried.
        if let Some(overlay) = self.overlays.get(hovered) {
            let parent = overlay.layer.wl_surface();
            parent.frame(qh, FrameCallbackData(parent.clone()));
            parent.commit();
            self.frame_pending = true;
        }
        self.last_draw = Instant::now();
    }

    /// Shows the frozen screenshot on a freshly configured overlay.
    fn show_background(&mut self, index: usize, width: u32, height: u32) -> Result<()> {
        let screen = &mut self.screens[index];
        // The configure size is the authoritative logical size of the monitor.
        if width > 0 && height > 0 {
            screen.logical.w = width as i32;
            screen.logical.h = height as i32;
        }
        let shot = &screen.shot;
        let (w, h) = (shot.width as i32, shot.height as i32);

        let mut pool =
            SlotPool::new((w * h * 4) as usize, &self.shm).context("allocating the background")?;
        let (buffer, canvas) = pool.create_buffer(w, h, w * 4, wl_shm::Format::Xrgb8888)?;
        for (dst, &pixel) in canvas.as_chunks_mut::<4>().0.iter_mut().zip(&shot.pixels) {
            *dst = (pixel | 0xff00_0000).to_le_bytes();
        }

        let overlay = &mut self.overlays[index];
        let surface = overlay.layer.wl_surface();
        buffer.attach_to(surface)?;
        surface.damage_buffer(0, 0, w, h);
        overlay
            .viewport
            .set_destination(screen.logical.w, screen.logical.h);
        overlay.layer.commit();
        overlay._background = Some((pool, buffer));

        // The scale may differ from the first guess; resize the magnifier to match.
        let geometry = Geometry::new(screen.scale_x(), self.zoom);
        if geometry != overlay.geometry {
            overlay.geometry = geometry;
            overlay.magnifier_buffers.clear();
        }
        overlay.configured = true;
        Ok(())
    }
}

impl Overlay {
    /// Index of a magnifier buffer the compositor isn't using, creating one if needed.
    fn free_magnifier_buffer(&mut self) -> Option<usize> {
        let pool = &mut self.magnifier_pool;
        if let Some(index) = self
            .magnifier_buffers
            .iter()
            .position(|b| b.canvas(pool).is_some())
        {
            return Some(index);
        }
        if self.magnifier_buffers.len() >= 3 {
            return None;
        }
        let side = self.geometry.side;
        let (buffer, _) = pool
            .create_buffer(side, side, side * 4, wl_shm::Format::Argb8888)
            .ok()?;
        self.magnifier_buffers.push(buffer);
        Some(self.magnifier_buffers.len() - 1)
    }

    fn hide_magnifier(&mut self) {
        if self.magnifier_visible {
            self.magnifier.attach(None, 0, 0);
            self.magnifier.commit();
            self.layer.commit();
            self.magnifier_visible = false;
        }
    }
}

// ---------------------------------------------------------------------------
// SCTK handlers

impl CompositorHandler for App {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlSurface,
        _: i32,
    ) {
    }

    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlSurface,
        _: wl_output::Transform,
    ) {
    }

    fn frame(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &WlSurface, _: u32) {
        self.frame_pending = false;
        if self.needs_redraw {
            self.draw(qh);
        }
    }

    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlSurface,
        _: &WlOutput,
    ) {
    }

    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlSurface,
        _: &WlOutput,
    ) {
    }
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }

    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlOutput) {
        // Monitors plugged in while picking have no screenshot; ignore them.
    }

    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlOutput) {}

    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, output: WlOutput) {
        if let Some(index) = self.overlays.iter().position(|o| o.output == output) {
            self.remove_overlay(index);
        }
    }
}

impl LayerShellHandler for App {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        if let Some(index) = self.overlay_for_surface(layer.wl_surface()) {
            self.remove_overlay(index);
        }
    }

    fn configure(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _: u32,
    ) {
        let Some(index) = self.overlay_for_surface(layer.wl_surface()) else {
            return;
        };
        if self.overlays[index].configured {
            return;
        }
        let (w, h) = configure.new_size;
        if let Err(e) = self.show_background(index, w, h) {
            eprintln!("cosmic-color-picker: showing monitor {}: {e:#}", index + 1);
            self.remove_overlay(index);
            return;
        }
        // Any newly shown monitor may hold part of the magnifier.
        if self.hovered.is_some() {
            self.request_redraw(qh);
        }
    }
}

impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }

    /// Only called for seats added after startup; see `init_clipboard`.
    fn new_seat(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: WlSeat) {
        if self.data_device.is_none() {
            self.data_device = Some(self.data_device_manager.get_data_device(qh, &seat));
        }
    }

    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Pointer && self.pointer.is_none() {
            self.pointer = self.seat_state.get_pointer(qh, &seat).ok();
            self.relative_pointer = self.pointer.as_ref().and_then(|pointer| {
                self.relative_pointer_state
                    .get_relative_pointer(pointer, qh)
                    .ok()
            });
        }
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = Some(seat.get_keyboard(qh, KeyboardData));
        }
    }

    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Pointer
            && let Some(pointer) = self.pointer.take()
        {
            if let Some(relative_pointer) = self.relative_pointer.take() {
                relative_pointer.destroy();
            }
            pointer.release();
        }
        if capability == Capability::Keyboard
            && let Some(keyboard) = self.keyboard.take()
        {
            keyboard.release();
        }
    }

    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlSeat) {}
}

impl PointerHandler for App {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        pointer: &WlPointer,
        events: &[PointerEvent],
    ) {
        // Relative movements arrive before the frame they belong to.
        let moved_relative = std::mem::take(&mut self.moved_relative);
        for event in events {
            if self.outcome.is_some() {
                return;
            }
            let Some(index) = self.overlay_for_surface(&event.surface) else {
                continue;
            };
            match event.kind {
                PointerEventKind::Enter { serial } => {
                    // Hide the cursor: the magnifier marks the pointer position.
                    pointer.set_cursor(serial, None, 0, 0);
                    self.pointer_reported(qh, index, event.position, moved_relative);
                }
                PointerEventKind::Motion { .. } => {
                    self.pointer_reported(qh, index, event.position, moved_relative);
                }
                PointerEventKind::Press {
                    button: BTN_LEFT,
                    serial,
                    ..
                } => {
                    // Pick the outlined pixel, not the one under the hidden pointer.
                    let Some(hovered) = self.hovered else {
                        continue;
                    };
                    let screen = &self.screens[hovered];
                    let (px, py) = screen.pixel_at(self.pointer_pos.0, self.pointer_pos.1);
                    if let Some(color) = screen.shot.get(px, py) {
                        self.finish(Outcome::Picked { color, serial });
                    }
                }
                PointerEventKind::Press {
                    button: BTN_RIGHT, ..
                } => self.finish(Outcome::Cancelled),
                PointerEventKind::Axis { vertical, .. } => {
                    let steps =
                        self.scroll
                            .add(vertical.value120, vertical.discrete, vertical.absolute);
                    if vertical.stop {
                        self.scroll.reset();
                    }
                    self.zoom_by(qh, steps);
                }
                _ => {}
            }
        }
    }
}

impl RelativePointerHandler for App {
    /// Moves the magnifier, damped when the movement is slow. The compositor
    /// sends this even when the pointer is stopped by the edge of the screen,
    /// so the magnifier reaches the edge although it lags behind the pointer.
    fn relative_pointer_motion(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        _: &ZwpRelativePointerV1,
        _: &WlPointer,
        event: RelativeMotionEvent,
    ) {
        let Some(hovered) = self.hovered else { return };
        if self.outcome.is_some() {
            return;
        }
        let slow_gain = motion::slow_gain(magnifier::magnification(self.zoom));
        let delta = self.slowdown.apply(event.delta, event.utime, slow_gain);
        let (hovered, position) = screens::move_by(&self.screens, hovered, self.pointer_pos, delta);
        self.moved_relative = true;
        self.jump_to(qh, hovered, position);
    }
}

impl ShmHandler for App {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl DataDeviceHandler for App {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlDataDevice,
        _: f64,
        _: f64,
        _: &WlSurface,
    ) {
    }
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {}
    fn motion(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice, _: f64, _: f64) {}
    fn selection(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {}
    fn drop_performed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {}
}

impl DataOfferHandler for App {
    fn source_actions(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &mut DragOffer,
        _: DndAction,
    ) {
    }
    fn selected_action(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &mut DragOffer,
        _: DndAction,
    ) {
    }
}

impl DataSourceHandler for App {
    fn accept_mime(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlDataSource,
        _: Option<String>,
    ) {
    }

    /// Another app pastes: write the color code into the pipe it gave us.
    fn send_request(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlDataSource,
        _: String,
        mut fd: WritePipe,
    ) {
        let text = self
            .clipboard_text
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        // Errors (e.g. the other app closed the pipe early) only affect that one paste.
        let _ = fd.write_all(text.as_bytes());
    }

    fn cancelled(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource) {
        self.clipboard_source = None;
        self.clipboard_lost = true;
    }

    fn dnd_dropped(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource) {}
    fn dnd_finished(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource) {}
    fn action(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource, _: DndAction) {}
}

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

delegate_registry!(App);
delegate_dispatch2!(App);

// ---------------------------------------------------------------------------
// Objects SCTK doesn't wrap

/// User data for the viewporter and its viewports (they have no events).
struct ViewporterData;

impl Dispatch2<WpViewporter, App> for ViewporterData {
    fn event(
        &self,
        _: &mut App,
        _: &WpViewporter,
        _: wp_viewporter::Event,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
    }
}

impl Dispatch2<WpViewport, App> for ViewporterData {
    fn event(
        &self,
        _: &mut App,
        _: &WpViewport,
        _: wp_viewport::Event,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
    }
}

/// The keyboard, read as raw key codes so no keymap library is needed.
struct KeyboardData;

impl Dispatch2<WlKeyboard, App> for KeyboardData {
    fn event(
        &self,
        app: &mut App,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        if let wl_keyboard::Event::Key {
            key: KEY_ESC,
            state: WEnum::Value(KeyState::Pressed),
            ..
        } = event
        {
            app.finish(Outcome::Cancelled);
        }
    }
}
