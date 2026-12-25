//! Which positions of the device's absolute mouse reach the display on screen.
//!
//! The target spreads the mouse over its whole desktop, while the picture may show one of
//! several displays.
//! OS Services then names the positions that reach the shown display in each access unit, in
//! an SEI message that decoders skip.

use jetkvm_desktop_client::hid::{ABSOLUTE_MAX, AbsoluteCoordinate};

/// The UUID of the message, which `src/video/pointer.rs` of the OS Services fork sends.
const MESSAGE: [u8; 16] = [
    0x6b, 0x1e, 0x0f, 0x5d, 0x52, 0xa7, 0x4c, 0x39, 0x9d, 0x84, 0x2f, 0xc6, 0x71, 0xe8, 0x3a, 0x95,
];

/// The positions of the mouse that reach the display a picture shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reach {
    horizontal: Span,
    vertical: Span,
}

/// The first and the last position on one axis, from 0 to [`ABSOLUTE_MAX`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Span {
    first: u16,
    last: u16,
}

impl Reach {
    /// Every position, for a display that is the whole desktop.
    pub const ALL: Self = Self {
        horizontal: Span::ALL,
        vertical: Span::ALL,
    };

    /// Returns what `access_unit` says about the picture it holds, which is [`Self::ALL`]
    /// without a message, as for the HDMI input.
    pub fn of(access_unit: &[u8]) -> Self {
        Self::named(access_unit).unwrap_or(Self::ALL)
    }

    fn named(access_unit: &[u8]) -> Option<Self> {
        let start = memchr::memmem::find(access_unit, &MESSAGE)? + MESSAGE.len();
        let positions = access_unit.get(start..)?.first_chunk::<8>()?;
        let [x0, x1, x2, x3, y0, y1, y2, y3] = *positions;
        Some(Self {
            horizontal: Span::new([x0, x1], [x2, x3])?,
            vertical: Span::new([y0, y1], [y2, y3])?,
        })
    }

    /// Returns the position of the mouse for a point of the picture, given as fractions of
    /// its width and height; a point outside goes to the nearest edge.
    pub fn position(self, x: f64, y: f64) -> (AbsoluteCoordinate, AbsoluteCoordinate) {
        (self.horizontal.at(x), self.vertical.at(y))
    }
}

impl Span {
    const ALL: Self = Self {
        first: 0,
        last: ABSOLUTE_MAX,
    };

    /// Reads two positions, or returns `None` when they are out of order.
    ///
    /// The highest bit of each is only set to keep zero bytes out of the video stream.
    fn new(first: [u8; 2], last: [u8; 2]) -> Option<Self> {
        let [first, last] = [first, last].map(|bytes| u16::from_be_bytes(bytes) & ABSOLUTE_MAX);
        (first <= last).then_some(Self { first, last })
    }

    fn at(self, fraction: f64) -> AbsoluteCoordinate {
        let first = f64::from(self.first);
        let length = f64::from(self.last) - first;
        let position = first + fraction.clamp(0.0, 1.0) * length;
        AbsoluteCoordinate::from_fraction(position / f64::from(ABSOLUTE_MAX))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// An H.265 access unit whose message names `positions`, before its first slice.
    fn unit(positions: [u8; 8]) -> Vec<u8> {
        [
            &[0, 0, 0, 1, 0x4e, 0x01, 5, 24][..],
            &MESSAGE,
            &positions,
            &[0x80, 0, 0, 0, 1, 0x26, 0x01, 0xaf],
        ]
        .concat()
    }

    fn sent(reach: Reach, x: f64, y: f64) -> (u16, u16) {
        let (x, y) = reach.position(x, y);
        (x.value(), y.value())
    }

    /// With the left of two equal displays on screen, the middle of the picture is a quarter
    /// of the desktop, and the right edge stays on that display.
    #[gtest]
    fn the_pointer_stays_on_the_shown_display() {
        let left = Reach::of(&unit([0x80, 0x00, 0xbf, 0xfb, 0x80, 0x00, 0xff, 0xff]));
        expect_that!(sent(left, 0.0, 0.0), eq((0, 0)));
        expect_that!(sent(left, 0.5, 1.0), eq((8190, 32767)));
        expect_that!(sent(left, 1.0, 1.0), eq((16379, 32767)));
        // A button released outside the picture is let go at its edge.
        expect_that!(sent(left, 1.7, -0.2), eq((16379, 0)));

        let right = Reach::of(&unit([0xc0, 0x04, 0xff, 0xff, 0x80, 0x00, 0xff, 0xff]));
        expect_that!(sent(right, 0.0, 0.5), eq((16388, 16384)));
    }

    /// Without a message, and with one that makes no sense, the picture is the whole desktop.
    #[gtest]
    fn a_picture_without_a_message_is_the_whole_desktop() {
        expect_that!(Reach::of(&[0, 0, 0, 1, 0x26, 0x01, 0xaf]), eq(Reach::ALL));
        expect_that!(Reach::of(&MESSAGE), eq(Reach::ALL));
        let backwards = unit([0xff, 0xff, 0x80, 0x00, 0x80, 0x00, 0xff, 0xff]);
        expect_that!(Reach::of(&backwards), eq(Reach::ALL));
        expect_that!(sent(Reach::ALL, 0.5, 1.0), eq((16384, 32767)));
        expect_that!(sent(Reach::ALL, f64::NAN, 0.0), eq((0, 0)));
    }
}
