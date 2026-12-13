//! Takes a screenshot of every monitor with `ext-image-copy-capture-v1`.
//!
//! All captures run at the same time on their own event queue, before any
//! overlay exists, so the overlay never ends up in a screenshot.

use anyhow::{Context, Result, anyhow};
use smithay_client_toolkit::shm::{
    Shm,
    slot::{Buffer, SlotPool},
};
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, WEnum,
    globals::GlobalList,
    protocol::{
        wl_output::{Transform, WlOutput},
        wl_pointer::WlPointer,
        wl_shm::Format,
    },
};
use wayland_protocols::ext::{
    image_capture_source::v1::client::{
        ext_image_capture_source_v1::ExtImageCaptureSourceV1,
        ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
    },
    image_copy_capture::v1::client::{
        ext_image_copy_capture_cursor_session_v1::{self, ExtImageCopyCaptureCursorSessionV1},
        ext_image_copy_capture_frame_v1::{self, ExtImageCopyCaptureFrameV1},
        ext_image_copy_capture_manager_v1::{ExtImageCopyCaptureManagerV1, Options},
        ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
    },
};

use crate::screens::Screenshot;

/// Pixel formats we can read, best first.
const SUPPORTED_FORMATS: [Format; 8] = [
    Format::Xrgb8888,
    Format::Argb8888,
    Format::Xbgr8888,
    Format::Abgr8888,
    Format::Xrgb2101010,
    Format::Argb2101010,
    Format::Xbgr2101010,
    Format::Abgr2101010,
];

/// The result of [`capture_outputs`].
pub struct Capture {
    /// One screenshot per output, in the order the outputs were given.
    pub shots: Vec<Screenshot>,
    /// Where the pointer is right now, if the compositor told us.
    pub cursor: Option<CursorPosition>,
}

/// The pointer position at capture time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorPosition {
    /// Index of the output the pointer is on.
    pub output: usize,
    /// Pixel position in that output's screenshot.
    pub x: i32,
    pub y: i32,
}

/// Captures every output in `outputs`, in the same order.
///
/// With a `pointer`, it also asks where the pointer is. The overlay needs
/// this to show the magnifier right away: the compositor only tells a new
/// surface where the pointer is once the pointer moves.
pub fn capture_outputs(
    conn: &Connection,
    globals: &GlobalList,
    shm: &Shm,
    outputs: &[WlOutput],
    pointer: Option<&WlPointer>,
) -> Result<Capture> {
    let mut queue: EventQueue<CaptureState> = conn.new_event_queue();
    let qh = queue.handle();

    let source_manager: ExtOutputImageCaptureSourceManagerV1 = globals
        .bind(&qh, 1..=1, ())
        .context("the compositor doesn't offer screen capture (ext_output_image_capture_source_manager_v1)")?;
    let capture_manager: ExtImageCopyCaptureManagerV1 = globals.bind(&qh, 1..=1, ()).context(
        "the compositor doesn't offer screen capture (ext_image_copy_capture_manager_v1)",
    )?;

    let mut state = CaptureState { jobs: Vec::new() };
    for (index, output) in outputs.iter().enumerate() {
        let source = source_manager.create_source(output, &qh, ());
        // Options are empty: the cursor is not painted into the screenshot.
        let session = capture_manager.create_session(&source, Options::empty(), &qh, index);
        let mut job = Job::new(source, session);
        job.cursor_session = pointer
            .map(|p| capture_manager.create_pointer_cursor_session(&job.source, p, &qh, index));
        state.jobs.push(job);
    }

    while state.jobs.iter().any(|job| job.result.is_none()) {
        queue.blocking_dispatch(&mut state)?;
        for (index, job) in state.jobs.iter_mut().enumerate() {
            job.advance(index, shm, &qh);
        }
    }
    // Collect cursor events that are still on their way.
    queue.roundtrip(&mut state)?;

    let cursor = state.jobs.iter().enumerate().find_map(|(output, job)| {
        let (x, y) = job.cursor_position?;
        Some(CursorPosition { output, x, y })
    });

    let mut shots = Vec::with_capacity(outputs.len());
    for (index, job) in state.jobs.into_iter().enumerate() {
        job.destroy();
        let shot = job.result.expect("loop ends when every job has a result");
        shots.push(shot.map_err(|e| anyhow!("capturing monitor {}: {e}", index + 1))?);
    }
    capture_manager.destroy();
    source_manager.destroy();
    Ok(Capture { shots, cursor })
}

struct CaptureState {
    jobs: Vec<Job>,
}

/// The capture of one output.
struct Job {
    source: ExtImageCaptureSourceV1,
    session: ExtImageCopyCaptureSessionV1,
    /// Reports where the pointer is on this output, if it is on it.
    cursor_session: Option<ExtImageCopyCaptureCursorSessionV1>,
    cursor_position: Option<(i32, i32)>,
    /// Buffer size from the session, in buffer pixels.
    size: Option<(u32, u32)>,
    formats: Vec<Format>,
    /// The session sent `done`: size and formats are complete.
    constraints_done: bool,
    frame: Option<ExtImageCopyCaptureFrameV1>,
    pool: Option<SlotPool>,
    buffer: Option<(Buffer, Format)>,
    transform: Transform,
    ready: bool,
    result: Option<Result<Screenshot, String>>,
}

impl Job {
    fn new(source: ExtImageCaptureSourceV1, session: ExtImageCopyCaptureSessionV1) -> Job {
        Job {
            source,
            session,
            cursor_session: None,
            cursor_position: None,
            size: None,
            formats: Vec::new(),
            constraints_done: false,
            frame: None,
            pool: None,
            buffer: None,
            transform: Transform::Normal,
            ready: false,
            result: None,
        }
    }

    fn fail(&mut self, message: impl Into<String>) {
        if self.result.is_none() {
            self.result = Some(Err(message.into()));
        }
    }

    /// Moves the capture one step forward after events came in.
    fn advance(&mut self, index: usize, shm: &Shm, qh: &QueueHandle<CaptureState>) {
        if self.result.is_some() {
            return;
        }
        if self.constraints_done && self.frame.is_none() {
            if let Err(e) = self.start_frame(index, shm, qh) {
                self.fail(e.to_string());
            }
        } else if self.ready {
            self.result = Some(self.read_pixels());
        }
    }

    fn start_frame(
        &mut self,
        index: usize,
        shm: &Shm,
        qh: &QueueHandle<CaptureState>,
    ) -> Result<()> {
        let (w, h) = self.size.context("the compositor sent no buffer size")?;
        let format = SUPPORTED_FORMATS
            .into_iter()
            .find(|f| self.formats.contains(f))
            .with_context(|| {
                format!("no supported pixel format offered (got {:?})", self.formats)
            })?;
        let stride = w as i32 * 4;
        let mut pool = SlotPool::new((stride * h as i32) as usize, shm)?;
        let (buffer, _canvas) = pool.create_buffer(w as i32, h as i32, stride, format)?;

        let frame = self.session.create_frame(qh, index);
        frame.attach_buffer(buffer.wl_buffer());
        frame.damage_buffer(0, 0, w as i32, h as i32);
        frame.capture();

        self.frame = Some(frame);
        self.pool = Some(pool);
        self.buffer = Some((buffer, format));
        Ok(())
    }

    fn read_pixels(&mut self) -> Result<Screenshot, String> {
        let (w, h) = self.size.ok_or("no buffer size")?;
        let (buffer, format) = self.buffer.as_ref().ok_or("no buffer")?;
        let pool = self.pool.as_mut().ok_or("no pool")?;
        let canvas = buffer
            .canvas(pool)
            .ok_or("capture buffer is still in use")?;
        Ok(normalize(
            canvas,
            w,
            h,
            w as usize * 4,
            *format,
            self.transform,
        ))
    }

    fn destroy(&self) {
        if let Some(frame) = &self.frame {
            frame.destroy();
        }
        if let Some(cursor_session) = &self.cursor_session {
            cursor_session.destroy();
        }
        self.session.destroy();
        self.source.destroy();
    }
}

impl Dispatch<ExtImageCopyCaptureSessionV1, usize> for CaptureState {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureSessionV1,
        event: ext_image_copy_capture_session_v1::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use ext_image_copy_capture_session_v1::Event;
        let job = &mut state.jobs[*index];
        match event {
            Event::BufferSize { width, height } => job.size = Some((width, height)),
            Event::ShmFormat {
                format: WEnum::Value(format),
            } => job.formats.push(format),
            Event::Done => job.constraints_done = true,
            Event::Stopped => job.fail("the compositor stopped the capture"),
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, usize> for CaptureState {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureFrameV1,
        event: ext_image_copy_capture_frame_v1::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use ext_image_copy_capture_frame_v1::Event;
        let job = &mut state.jobs[*index];
        match event {
            Event::Transform {
                transform: WEnum::Value(t),
            } => job.transform = t,
            Event::Ready => job.ready = true,
            Event::Failed { reason } => job.fail(format!("capture failed ({reason:?})")),
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureCursorSessionV1, usize> for CaptureState {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureCursorSessionV1,
        event: ext_image_copy_capture_cursor_session_v1::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use ext_image_copy_capture_cursor_session_v1::Event;
        let job = &mut state.jobs[*index];
        match event {
            // The hotspot position, in the output's (transformed) buffer pixels.
            Event::Position { x, y } => job.cursor_position = Some((x, y)),
            Event::Leave => job.cursor_position = None,
            _ => {}
        }
    }
}

wayland_client::delegate_noop!(CaptureState: ExtOutputImageCaptureSourceManagerV1);
wayland_client::delegate_noop!(CaptureState: ExtImageCaptureSourceV1);
wayland_client::delegate_noop!(CaptureState: ExtImageCopyCaptureManagerV1);

/// Turns raw capture bytes into a [`Screenshot`] in display orientation.
///
/// `transform` is the transform the compositor applied to the buffer. For a
/// rotated monitor, the buffer is in the monitor's native orientation, so it
/// is rotated back here.
pub fn normalize(
    raw: &[u8],
    buf_w: u32,
    buf_h: u32,
    stride: usize,
    format: Format,
    transform: Transform,
) -> Screenshot {
    let to_rgb = pixel_converter(format);
    let read = |bx: u32, by: u32| -> u32 {
        let i = by as usize * stride + bx as usize * 4;
        to_rgb(u32::from_le_bytes([
            raw[i],
            raw[i + 1],
            raw[i + 2],
            raw[i + 3],
        ]))
    };

    let swaps_axes = matches!(
        transform,
        Transform::_90 | Transform::_270 | Transform::Flipped90 | Transform::Flipped270
    );
    let (w, h) = if swaps_axes {
        (buf_h, buf_w)
    } else {
        (buf_w, buf_h)
    };

    let mut pixels = Vec::with_capacity(w as usize * h as usize);
    for y in 0..h {
        for x in 0..w {
            let (bx, by) = display_to_buffer(transform, w, h, x, y);
            pixels.push(read(bx, by));
        }
    }
    Screenshot {
        width: w,
        height: h,
        pixels,
    }
}

/// Where display pixel `(x, y)` of a `w × h` display image sits in the buffer.
/// Same mapping as Weston's `weston_transformed_coord`.
fn display_to_buffer(transform: Transform, w: u32, h: u32, x: u32, y: u32) -> (u32, u32) {
    match transform {
        Transform::_90 => (y, w - 1 - x),
        Transform::_180 => (w - 1 - x, h - 1 - y),
        Transform::_270 => (h - 1 - y, x),
        Transform::Flipped => (w - 1 - x, y),
        Transform::Flipped90 => (y, x),
        Transform::Flipped180 => (x, h - 1 - y),
        Transform::Flipped270 => (h - 1 - y, w - 1 - x),
        _ => (x, y),
    }
}

/// Converts one little-endian pixel of `format` to `0x00RRGGBB`.
fn pixel_converter(format: Format) -> fn(u32) -> u32 {
    fn rgb(v: u32) -> u32 {
        v & 0x00ff_ffff
    }
    fn bgr(v: u32) -> u32 {
        ((v & 0xff) << 16) | (v & 0xff00) | ((v >> 16) & 0xff)
    }
    fn rgb10(v: u32) -> u32 {
        let c = |shift: u32| ((v >> shift) & 0x3ff) >> 2;
        (c(20) << 16) | (c(10) << 8) | c(0)
    }
    fn bgr10(v: u32) -> u32 {
        let c = |shift: u32| ((v >> shift) & 0x3ff) >> 2;
        (c(0) << 16) | (c(10) << 8) | c(20)
    }
    match format {
        Format::Xbgr8888 | Format::Abgr8888 => bgr,
        Format::Xrgb2101010 | Format::Argb2101010 => rgb10,
        Format::Xbgr2101010 | Format::Abgr2101010 => bgr10,
        _ => rgb,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 3×2 buffer whose pixels encode their buffer position as 0x00XX00YY.
    fn buffer_3x2() -> Vec<u8> {
        let mut raw = Vec::new();
        for y in 0..2u32 {
            for x in 0..3u32 {
                raw.extend(((x << 16) | y).to_le_bytes());
            }
        }
        raw
    }

    fn at(s: &Screenshot, x: u32, y: u32) -> (u32, u32) {
        let v = s.pixels[(y * s.width + x) as usize];
        (v >> 16, v & 0xff)
    }

    #[test]
    fn normal_keeps_the_layout() {
        let s = normalize(&buffer_3x2(), 3, 2, 12, Format::Xrgb8888, Transform::Normal);
        assert_eq!((s.width, s.height), (3, 2));
        assert_eq!(at(&s, 2, 1), (2, 1));
    }

    #[test]
    fn rotation_swaps_the_size() {
        for t in [
            Transform::_90,
            Transform::_270,
            Transform::Flipped90,
            Transform::Flipped270,
        ] {
            let s = normalize(&buffer_3x2(), 3, 2, 12, Format::Xrgb8888, t);
            assert_eq!((s.width, s.height), (2, 3), "{t:?}");
        }
    }

    #[test]
    fn every_transform_is_a_permutation() {
        let all = [
            Transform::Normal,
            Transform::_90,
            Transform::_180,
            Transform::_270,
            Transform::Flipped,
            Transform::Flipped90,
            Transform::Flipped180,
            Transform::Flipped270,
        ];
        for t in all {
            let s = normalize(&buffer_3x2(), 3, 2, 12, Format::Xrgb8888, t);
            let mut seen: Vec<_> = s.pixels.clone();
            seen.sort();
            seen.dedup();
            assert_eq!(seen.len(), 6, "{t:?} lost or duplicated pixels");
        }
    }

    #[test]
    fn rotations_match_weston() {
        // Display is 2×3 for a 3×2 buffer.
        let s90 = normalize(&buffer_3x2(), 3, 2, 12, Format::Xrgb8888, Transform::_90);
        // display (x, y) → buffer (y, w - 1 - x) with display w = 2
        assert_eq!(at(&s90, 0, 0), (0, 1));
        assert_eq!(at(&s90, 1, 2), (2, 0));
        let s270 = normalize(&buffer_3x2(), 3, 2, 12, Format::Xrgb8888, Transform::_270);
        // display (x, y) → buffer (h - 1 - y, x) with display h = 3
        assert_eq!(at(&s270, 0, 0), (2, 0));
        assert_eq!(at(&s270, 1, 2), (0, 1));
        let s180 = normalize(&buffer_3x2(), 3, 2, 12, Format::Xrgb8888, Transform::_180);
        assert_eq!(at(&s180, 0, 0), (2, 1));
    }

    #[test]
    fn stride_padding_is_skipped() {
        // 2×1 image with 4 bytes of padding at the end of the row.
        let mut raw = Vec::new();
        raw.extend(0x0011_2233u32.to_le_bytes());
        raw.extend(0x0044_5566u32.to_le_bytes());
        raw.extend([9, 9, 9, 9]);
        let s = normalize(&raw, 2, 1, 12, Format::Argb8888, Transform::Normal);
        assert_eq!(s.pixels, vec![0x0011_2233, 0x0044_5566]);
    }

    #[test]
    fn pixel_formats() {
        // In memory (little-endian): B G R A for ARGB, R G B A for ABGR.
        assert_eq!(pixel_converter(Format::Argb8888)(0xff11_2233), 0x0011_2233);
        assert_eq!(pixel_converter(Format::Xbgr8888)(0x0033_2211), 0x0011_2233);
        // 10-bit: R = 0x3ff (white-ish), G = 0x200, B = 0
        let v = (3 << 30) | (0x3ff << 20) | (0x200 << 10);
        assert_eq!(pixel_converter(Format::Argb2101010)(v), 0x00ff_8000);
        assert_eq!(pixel_converter(Format::Abgr2101010)(v), 0x0000_80ff);
    }

    /// Captures the real monitors and prints sizes and statistics only.
    /// Run with `cargo test -- --ignored live_capture --nocapture`.
    #[test]
    #[ignore]
    fn live_capture() {
        use crate::overlay::App;
        let conn = Connection::connect_to_env().unwrap();
        let (globals, mut queue) =
            wayland_client::globals::registry_queue_init::<App>(&conn).unwrap();
        let qh = queue.handle();
        let mut app = App::new(&globals, &qh).unwrap();
        queue.roundtrip(&mut app).unwrap();
        queue.roundtrip(&mut app).unwrap();
        app.init_clipboard(&qh).expect("clipboard setup");
        queue.roundtrip(&mut app).unwrap();
        let (outputs, layout): (Vec<_>, Vec<_>) = app.outputs().into_iter().unzip();
        assert!(!outputs.is_empty());
        let started = std::time::Instant::now();
        let capture = capture_outputs(&conn, &globals, app.shm(), &outputs, app.pointer()).unwrap();
        println!(
            "pointer object: {}, position: {:?}",
            app.pointer().is_some(),
            capture.cursor
        );
        let shots = capture.shots;
        println!(
            "captured {} monitor(s) in {:?}",
            shots.len(),
            started.elapsed()
        );
        for (shot, rect) in shots.iter().zip(&layout) {
            let mut colors: Vec<u32> = shot.pixels.clone();
            colors.sort_unstable();
            colors.dedup();
            println!(
                "  logical {}x{} at ({}, {}), physical {}x{} (scale {:.3}), {} distinct colors",
                rect.w,
                rect.h,
                rect.x,
                rect.y,
                shot.width,
                shot.height,
                shot.width as f64 / rect.w as f64,
                colors.len()
            );
            assert_eq!(shot.pixels.len(), (shot.width * shot.height) as usize);
            assert!(colors.len() > 1, "screenshot is a single color");
        }
    }
}
