//! Turns local scroll input into whole wheel notches.

/// Wayland and Windows report wheel movement in parts of a notch, 120 to each.
const UNITS_PER_NOTCH: f64 = 120.0;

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
/// A trackpad reports many small deltas per gesture.
/// Keep fractions of a wheel unit for those so a slow swipe travels as far as a fast one.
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
        let units = UNITS_PER_NOTCH / PIXELS_PER_NOTCH;
        self.add(-x * units, y * units)
    }

    /// Keeps the full precision of line deltas from X11 and macOS.
    pub fn add_lines(&mut self, x: f32, y: f32) -> Notches {
        self.add(
            -f64::from(x) * UNITS_PER_NOTCH,
            f64::from(y) * UNITS_PER_NOTCH,
        )
    }

    /// Recovers the integer wheel units before the rounding errors in winit's lines can add up.
    pub fn add_wheel(&mut self, x: f32, y: f32) -> Notches {
        let units = |lines| (f64::from(lines) * UNITS_PER_NOTCH).round();
        self.add(-units(x), units(y))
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

/// Adds wheel units and takes out as many whole notches as fit in a report.
fn take_whole(pending: &mut f64, delta: f64) -> i8 {
    // A reversal starts counting afresh instead of first paying back the other direction.
    if pending.signum() != delta.signum() && delta != 0.0 {
        *pending = 0.0;
    }
    *pending += delta;
    let whole = (*pending / UNITS_PER_NOTCH)
        .trunc()
        .clamp(f64::from(i8::MIN), f64::from(i8::MAX));
    *pending -= whole * UNITS_PER_NOTCH;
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

    #[test]
    fn unequal_wheel_steps_complete_a_notch_before_reversing() {
        let mut scroll = ScrollAccumulator::default();
        let small = 20.0 / 120.0;
        let large = 100.0 / 120.0;
        assert_that!(scroll.add_wheel(small, large), eq(Notches::default()));
        assert_that!(
            scroll.add_wheel(large, small),
            eq(Notches {
                vertical: 1,
                horizontal: -1
            })
        );
        assert_that!(scroll.add_wheel(-large, -small), eq(Notches::default()));
        assert_that!(
            scroll.add_wheel(-small, -large),
            eq(Notches {
                vertical: -1,
                horizontal: 1
            })
        );
    }

    /// Even movements smaller than one wheel unit count on a continuous axis.
    #[test]
    fn continuous_lines_keep_fractions_of_a_wheel_unit() {
        let mut scroll = ScrollAccumulator::default();
        let sent: i32 = (0..256)
            .map(|_| i32::from(scroll.add_lines(0.0, 1.0 / 256.0).vertical))
            .sum();
        assert_that!(sent, eq(1));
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
