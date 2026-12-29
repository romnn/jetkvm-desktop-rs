//! Which positions of the device's absolute mouse reach the display on screen.
//!
//! The target spreads the mouse over its whole desktop, while the picture may show one of
//! several displays.
//! OS Services then names the positions that reach the shown display in each access unit, as
//! [`Message`](crate::message::Message) reads them.
//! On Windows and macOS the mouse of a JetKVM reaches only the main display.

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

    /// Reads the first and last positions on each axis.
    /// If either pair is reversed, the mouse cannot reach the display.
    #[must_use]
    pub fn named(positions: [u8; 8]) -> Self {
        let [x0, x1, x2, x3, y0, y1, y2, y3] = positions;
        Self {
            horizontal: Span::new([x0, x1], [x2, x3]),
            vertical: Span::new([y0, y1], [y2, y3]),
        }
    }

    /// Whether no position reaches the display.
    #[must_use]
    pub fn is_empty(self) -> bool {
        self.horizontal.is_empty() || self.vertical.is_empty()
    }

    /// Maps fractions of the picture's width and height to a mouse position.
    /// A point outside the picture falls on the nearest edge.
    /// Returns `None` if the mouse cannot reach this display.
    #[must_use]
    pub fn position(self, x: f64, y: f64) -> Option<(AbsoluteCoordinate, AbsoluteCoordinate)> {
        (!self.is_empty()).then(|| (self.horizontal.at(x), self.vertical.at(y)))
    }
}

impl Span {
    const ALL: Self = Self {
        first: AbsoluteCoordinate::FIRST,
        last: AbsoluteCoordinate::LAST,
    };

    /// Reads two positions.
    ///
    /// The highest bit of each is only set to keep zero bytes out of the video stream.
    fn new(first: [u8; 2], last: [u8; 2]) -> Self {
        let [first, last] = [first, last].map(|bytes| u16::from_be_bytes(bytes) & ABSOLUTE_MAX);
        Self {
            first: AbsoluteCoordinate::from_value(first),
            last: AbsoluteCoordinate::from_value(last),
        }
    }

    fn is_empty(self) -> bool {
        self.first.value() > self.last.value()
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

    fn sent(reach: Reach, x: f64, y: f64) -> Option<(u16, u16)> {
        let (x, y) = reach.position(x, y)?;
        Some((x.value(), y.value()))
    }

    /// With the left display on screen, the middle of the picture is a quarter of the desktop,
    /// and its right edge, also from beyond it, stays on that display.
    #[gtest]
    fn the_pointer_stays_on_the_shown_display() {
        let left = Reach::named(LEFT);
        expect_that!(sent(left, 0.0, 0.0), some(eq((0, 0))));
        expect_that!(sent(left, 0.5, 1.0), some(eq((8192, 32767))));
        expect_that!(sent(left, 1.0, 1.0), some(eq((16383, 32767))));
        expect_that!(sent(left, 1.7, -0.2), some(eq((16383, 0))));
        let right = Reach::named(RIGHT);
        expect_that!(sent(right, 0.0, 0.5), some(eq((16384, 16384))));
        expect_that!(sent(Reach::ALL, 0.5, 1.0), some(eq((16384, 32767))));
    }

    /// A display that the mouse cannot get to has no position, also not at its edges.
    #[gtest]
    fn a_display_can_be_out_of_reach() {
        let nowhere = Reach::named([0xff, 0xff, 0x80, 0x00, 0xff, 0xff, 0x80, 0x00]);
        expect_that!(nowhere.is_empty(), eq(true));
        expect_that!(sent(nowhere, 0.5, 0.5), none());
        expect_that!(sent(nowhere, 0.0, 1.0), none());
    }
}
