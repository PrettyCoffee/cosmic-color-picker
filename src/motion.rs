//! Turns pointer input into magnifier movement and zoom steps.
//!
//! Slow hand movements are damped, so single pixels are easy to hit. Fast ones
//! pass through unchanged, so crossing the screen takes no extra effort.

/// How much of a slow movement is kept at the default zoom.
const SLOW_GAIN: f64 = 0.25;
/// Up to this pointer speed (logical pixels per second), movement is fully damped.
const SLOW_SPEED: f64 = 150.0;
/// From this pointer speed on, movement isn't damped at all.
const FAST_SPEED: f64 = 800.0;
/// How quickly the measured speed follows the real one, in seconds.
const SMOOTHING: f64 = 0.04;

/// Touchpad scroll distance for one zoom level.
const SCROLL_DISTANCE: f64 = 30.0;

/// How much of a slow movement to keep when pixels are drawn `magnification`
/// times as large as by default. Zooming in slows down further; zooming out
/// doesn't speed up.
pub fn slow_gain(magnification: f64) -> f64 {
    SLOW_GAIN / magnification.max(1.0)
}

/// Damps slow pointer movement.
#[derive(Debug, Default)]
pub struct Slowdown {
    /// Smoothed pointer speed in logical pixels per second.
    speed: f64,
    /// Time of the previous movement in microseconds.
    last_time: Option<u64>,
}

impl Slowdown {
    /// Returns how far the magnifier moves when the pointer moves by `delta`
    /// at `time` (microseconds).
    pub fn apply(&mut self, delta: (f64, f64), time: u64, slow_gain: f64) -> (f64, f64) {
        // The first movement has no speed yet and counts as slow.
        if let Some(last) = self.last_time {
            // At least 1 µs, because events can share a timestamp.
            let dt = time.saturating_sub(last).max(1) as f64 / 1e6;
            let current = delta.0.hypot(delta.1) / dt;
            // The longer the gap, the less the old speed counts. After a pause
            // it is forgotten.
            let weight = 1.0 - (-dt / SMOOTHING).exp();
            self.speed += (current - self.speed) * weight;
        }
        self.last_time = Some(time);

        let t = ((self.speed - SLOW_SPEED) / (FAST_SPEED - SLOW_SPEED)).clamp(0.0, 1.0);
        let smooth = t * t * (3.0 - 2.0 * t);
        let gain = slow_gain + (1.0 - slow_gain) * smooth;
        (delta.0 * gain, delta.1 * gain)
    }
}

/// Adds up scroll events until they make a whole zoom level.
#[derive(Debug, Default)]
pub struct ScrollSteps {
    pending: f64,
}

impl ScrollSteps {
    /// Returns how many levels to zoom in (positive) or out (negative).
    ///
    /// Takes the three ways Wayland describes vertical scrolling, best first:
    /// `value120` (120 per wheel notch), `discrete` (notches, older
    /// compositors) and `absolute` (distance, touchpads). Scrolling up is
    /// negative there and zooms in.
    pub fn add(&mut self, value120: i32, discrete: i32, absolute: f64) -> i32 {
        let levels = if value120 != 0 {
            -value120 as f64 / 120.0
        } else if discrete != 0 {
            -discrete as f64
        } else {
            -absolute / SCROLL_DISTANCE
        };
        // Changing direction takes effect at once.
        if levels * self.pending < 0.0 {
            self.pending = 0.0;
        }
        self.pending += levels;
        let whole = self.pending.trunc();
        self.pending -= whole;
        whole as i32
    }

    /// Forgets a partial level, e.g. when the fingers left the touchpad.
    pub fn reset(&mut self) {
        self.pending = 0.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Moves right by `step` every `interval` µs and returns the last movement.
    fn steady(slowdown: &mut Slowdown, start: u64, step: f64, interval: u64) -> f64 {
        let mut moved = 0.0;
        for i in 0..100 {
            moved = slowdown.apply((step, 0.0), start + i * interval, 0.25).0;
        }
        moved
    }

    #[test]
    fn slow_movement_is_damped() {
        // 1 px every 10 ms = 100 px/s.
        assert_eq!(steady(&mut Slowdown::default(), 0, 1.0, 10_000), 0.25);
    }

    #[test]
    fn fast_movement_is_unchanged() {
        // 10 px every 5 ms = 2000 px/s.
        assert_eq!(steady(&mut Slowdown::default(), 0, 10.0, 5_000), 10.0);
    }

    #[test]
    fn medium_movement_is_in_between() {
        // 4 px every 10 ms = 400 px/s.
        let moved = steady(&mut Slowdown::default(), 0, 4.0, 10_000);
        assert!(moved > 1.0 && moved < 4.0, "moved {moved}");
    }

    #[test]
    fn a_pause_resets_to_slow() {
        let mut slowdown = Slowdown::default();
        steady(&mut slowdown, 0, 10.0, 5_000);
        let after_pause = slowdown.apply((1.0, 0.0), 1_500_000, 0.25);
        assert_eq!(after_pause, (0.25, 0.0));
    }

    #[test]
    fn small_movements_add_up() {
        let mut slowdown = Slowdown::default();
        let total: f64 = (0..40)
            .map(|i| slowdown.apply((0.0, -0.5), i * 10_000, 0.25).1)
            .sum();
        assert!((total + 5.0).abs() < 1e-9, "total {total}");
    }

    #[test]
    fn odd_timestamps_are_harmless() {
        let mut slowdown = Slowdown::default();
        for time in [1000, 1000, 1000, 500] {
            let (x, y) = slowdown.apply((1.0, 1.0), time, 0.25);
            assert!((0.25..=1.0).contains(&x) && x == y, "moved {x}, {y}");
        }
        assert!(slowdown.speed.is_finite());
    }

    #[test]
    fn zooming_in_slows_down_further() {
        assert_eq!(slow_gain(1.0), 0.25);
        assert_eq!(slow_gain(2.0), 0.125);
        assert_eq!(slow_gain(0.7), 0.25);
    }

    #[test]
    fn wheel_notches_are_single_levels() {
        let mut scroll = ScrollSteps::default();
        assert_eq!(scroll.add(-120, 0, -15.0), 1);
        assert_eq!(scroll.add(240, 0, 30.0), -2);
        assert_eq!(scroll.add(0, -1, -15.0), 1);
        // High-resolution wheels send parts of a notch.
        assert_eq!(scroll.add(-60, 0, -7.5), 0);
        assert_eq!(scroll.add(-60, 0, -7.5), 1);
    }

    #[test]
    fn touchpad_scrolling_adds_up() {
        let mut scroll = ScrollSteps::default();
        assert_eq!(scroll.add(0, 0, -20.0), 0);
        assert_eq!(scroll.add(0, 0, -20.0), 1);
        // The rest is dropped when the direction changes or scrolling stops.
        assert_eq!(scroll.add(0, 0, 29.0), 0);
        scroll.reset();
        assert_eq!(scroll.add(0, 0, 29.0), 0);
    }
}
