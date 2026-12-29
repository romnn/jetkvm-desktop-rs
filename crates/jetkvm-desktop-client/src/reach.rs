//! Which positions of the device's absolute mouse reach the display on screen.
//!
//! The target spreads the mouse over its whole desktop, while the picture may show one of
//! several displays.
//! OS Services then names the positions that reach the shown display in each access unit, as
//! [`Message`](crate::message::Message) reads them.

use crate::hid::{ABSOLUTE_MAX, AbsoluteCoordinate};

/// The positions of the mouse that reach the display a picture shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reach {
    horizontal: Span,
    vertical: Span,
}

/// The first and the last position on one axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Span {
    first: AbsoluteCoordinate,
    last: AbsoluteCoordinate,
}

impl Reach {
    /// Every position, for a display that is the whole desktop.
    pub const ALL: Self = Self {
        horizontal: Span::ALL,
        vertical: Span::ALL,
    };

    /// Reads the first and the last position on each axis, or returns `None` when they are out of order.
    #[must_use]
    pub fn named(positions: [u8; 8]) -> Option<Self> {
        let [x0, x1, x2, x3, y0, y1, y2, y3] = positions;
        Some(Self {
            horizontal: Span::new([x0, x1], [x2, x3])?,
            vertical: Span::new([y0, y1], [y2, y3])?,
        })
    }

    /// Returns the position of the mouse for a point of the picture, given as fractions of its width
    /// and height; a point outside goes to the nearest edge.
    #[must_use]
    pub fn position(self, x: f64, y: f64) -> (AbsoluteCoordinate, AbsoluteCoordinate) {
        (self.horizontal.at(x), self.vertical.at(y))
    }
}

impl Span {
    const ALL: Self = Self {
        first: AbsoluteCoordinate::FIRST,
        last: AbsoluteCoordinate::LAST,
    };

    /// Reads two positions, or returns `None` when they are out of order.
    ///
    /// The highest bit of each is only set to keep zero bytes out of the video stream.
    fn new(first: [u8; 2], last: [u8; 2]) -> Option<Self> {
        let [first, last] = [first, last].map(|bytes| u16::from_be_bytes(bytes) & ABSOLUTE_MAX);
        (first <= last).then(|| Self {
            first: AbsoluteCoordinate::from_value(first),
            last: AbsoluteCoordinate::from_value(last),
        })
    }

    fn at(self, fraction: f64) -> AbsoluteCoordinate {
        AbsoluteCoordinate::between(self.first, self.last, fraction)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// The left and the right one of two equal displays, as OS Services names them.
    const LEFT: [u8; 8] = [0x80, 0x00, 0xbf, 0xff, 0x80, 0x00, 0xff, 0xff];
    const RIGHT: [u8; 8] = [0xc0, 0x00, 0xff, 0xff, 0x80, 0x00, 0xff, 0xff];

    fn sent(reach: Reach, x: f64, y: f64) -> (u16, u16) {
        let (x, y) = reach.position(x, y);
        (x.value(), y.value())
    }

    /// With the left display on screen, the middle of the picture is a quarter of the desktop,
    /// and its right edge, also from beyond it, stays on that display.
    #[gtest]
    fn the_pointer_stays_on_the_shown_display() -> googletest::Result<()> {
        let left = Reach::named(LEFT).or_fail()?;
        expect_that!(sent(left, 0.0, 0.0), eq((0, 0)));
        expect_that!(sent(left, 0.5, 1.0), eq((8192, 32767)));
        expect_that!(sent(left, 1.0, 1.0), eq((16383, 32767)));
        expect_that!(sent(left, 1.7, -0.2), eq((16383, 0)));
        let right = Reach::named(RIGHT).or_fail()?;
        expect_that!(sent(right, 0.0, 0.5), eq((16384, 16384)));
        expect_that!(sent(Reach::ALL, 0.5, 1.0), eq((16384, 32767)));
        Ok(())
    }
}
