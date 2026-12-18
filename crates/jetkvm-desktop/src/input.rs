//! Turns local scroll input into whole wheel notches.

/// The trackpad distance, in logical pixels, that equals one wheel notch.
///
/// A wheel notch scrolls about three lines on a typical desktop, which is roughly this far
/// on a trackpad.
const PIXELS_PER_NOTCH: f64 = 40.0;

/// Wheel notches to send, as signed HID values: positive scrolls up and right.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Notches {
    pub vertical: i8,
    pub horizontal: i8,
}

/// Collects scroll input until it adds up to whole notches.
///
/// A trackpad reports many small deltas per gesture. Sending a notch for each of them, as
/// the web UI does, makes a short swipe scroll pages; summing them keeps the distance.
#[derive(Debug, Default)]
pub struct ScrollAccumulator {
    vertical: f64,
    horizontal: f64,
}

impl ScrollAccumulator {
    /// Adds a precise scroll of `x` by `y` logical pixels and returns the whole notches it
    /// completes.
    ///
    /// The signs follow winit: positive `y` moves the content down, which is scrolling up.
    pub fn add_pixels(&mut self, x: f64, y: f64) -> Notches {
        self.add(-x / PIXELS_PER_NOTCH, y / PIXELS_PER_NOTCH)
    }

    /// Adds a scroll of `x` by `y` wheel lines and returns the whole notches it completes.
    pub fn add_lines(&mut self, x: f64, y: f64) -> Notches {
        self.add(-x, y)
    }

    /// Forgets partial notches, for example when the pointer leaves the picture.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    fn add(&mut self, horizontal: f64, vertical: f64) -> Notches {
        Notches {
            vertical: take_whole(&mut self.vertical, vertical),
            horizontal: take_whole(&mut self.horizontal, horizontal),
        }
    }
}

/// Adds `delta` to `pending` and removes and returns its whole part, within `i8`.
fn take_whole(pending: &mut f64, delta: f64) -> i8 {
    // A reversal starts counting afresh instead of first paying back the other direction.
    if pending.signum() != delta.signum() && delta != 0.0 {
        *pending = 0.0;
    }
    *pending += delta;
    let whole = pending
        .trunc()
        .clamp(f64::from(i8::MIN), f64::from(i8::MAX));
    *pending -= whole;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "the value is a whole number clamped to the i8 range"
    )]
    let notches = whole as i8;
    notches
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// Many small trackpad deltas add up to the notches their total distance is worth.
    #[test]
    fn small_deltas_accumulate_into_notches() {
        let mut scroll = ScrollAccumulator::default();
        let sent: i32 = (0..20)
            .map(|_| i32::from(scroll.add_pixels(0.0, 6.0).vertical))
            .sum();
        // 20 deltas of 6 pixels are 120 pixels, three notches up.
        assert_that!(sent, eq(3));
    }

    /// Turning back discards the partial notch of the old direction.
    #[test]
    fn a_reversal_starts_afresh() {
        let mut scroll = ScrollAccumulator::default();
        assert_that!(scroll.add_pixels(0.0, 30.0).vertical, eq(0));
        assert_that!(scroll.add_pixels(0.0, -40.0).vertical, eq(-1));
    }

    /// Wheel lines pass through one to one, and horizontal scrolling flips to HID's sign.
    #[test]
    fn lines_map_one_to_one() {
        let mut scroll = ScrollAccumulator::default();
        assert_that!(
            scroll.add_lines(1.0, -2.0),
            eq(Notches {
                vertical: -2,
                horizontal: -1
            })
        );
    }
}
