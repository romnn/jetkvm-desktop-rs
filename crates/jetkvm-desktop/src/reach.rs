//! Which positions of the device's absolute mouse reach the display on screen.
//!
//! The target spreads the mouse over its whole desktop, while the picture may show one of
//! several displays.
//! OS Services then names the positions that reach the shown display in each access unit, in
//! an SEI message that decoders skip.

use jetkvm_desktop_client::hid::{ABSOLUTE_MAX, AbsoluteCoordinate, MouseButtons};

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

    /// Returns the position of the mouse for a point of the picture, given as fractions of its width
    /// and height; a point outside goes to the nearest edge.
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

/// The reach a drag began with.
///
/// The picture can change to another display while a button is held, and the drag must still
/// end where it is, not at the same point of the other display.
#[derive(Debug, Default)]
pub struct Drag(Option<Reach>);

impl Drag {
    /// Returns the reach for a report with `buttons` while the picture has the reach `shown`.
    pub fn reach(&mut self, buttons: MouseButtons, shown: Reach) -> Reach {
        let reach = self.0.unwrap_or(shown);
        self.0 = (buttons != MouseButtons::default()).then_some(reach);
        reach
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use jetkvm_desktop_video::{FrameSize, Viewport};

    /// The left and the right one of two equal displays, as OS Services names them.
    const LEFT: [u8; 8] = [0x80, 0x00, 0xbf, 0xff, 0x80, 0x00, 0xff, 0xff];
    const RIGHT: [u8; 8] = [0xc0, 0x00, 0xff, 0xff, 0x80, 0x00, 0xff, 0xff];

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

    /// With the left display on screen, the middle of the picture is a quarter of the desktop,
    /// and its right edge, also from beyond it, stays on that display.
    #[gtest]
    fn the_pointer_stays_on_the_shown_display() {
        let left = Reach::of(&unit(LEFT));
        expect_that!(sent(left, 0.0, 0.0), eq((0, 0)));
        expect_that!(sent(left, 0.5, 1.0), eq((8192, 32767)));
        expect_that!(sent(left, 1.0, 1.0), eq((16383, 32767)));
        expect_that!(sent(left, 1.7, -0.2), eq((16383, 0)));
        expect_that!(sent(Reach::of(&unit(RIGHT)), 0.0, 0.5), eq((16384, 16384)));
    }

    /// In a picture shown at its own size, the pointer reaches the very pixel it is on, from the first
    /// to the last, wherever the display is among others of any width: a target that spreads the mouse
    /// over all of them rounds down to a pixel, and OS Services with X11 rounds to the nearest one.
    ///
    /// That holds for a desktop of up to 16384 pixels, where each has two positions of the mouse.
    #[gtest]
    fn every_pixel_can_be_reached() -> googletest::Result<()> {
        for (before, width, after) in [
            (0, 800, 0),
            (0, 1920, 0),
            (0, 3840, 0),
            (0, 3840, 1920),
            (3840, 1920, 0),
            (1366, 2560, 1080),
            (7680, 1024, 7680),
        ] {
            let desktop = before + width + after;
            // As OS Services names the display
            let first = |pixel: u32| (pixel * 32768).div_ceil(desktop);
            let [start, end] = [first(before), first(before + width) - 1];
            let [start, end] = [u16::try_from(start)?, u16::try_from(end)?];
            let reach = Reach {
                horizontal: Span::new(start.to_be_bytes(), end.to_be_bytes()).or_fail()?,
                vertical: Span::ALL,
            };
            let frame = FrameSize {
                width,
                height: width,
            };
            let length = f32::from(u16::try_from(width)?);
            let viewport = Viewport::fit(frame, length, length);
            for pixel in 0..width {
                let (x, y) = viewport.fraction_at(pixel.into(), pixel.into());
                let (x, y) = sent(reach, x, y);
                let place = format!("{pixel} of {before}+{width}+{after}");
                expect_that!(
                    u32::from(x) * desktop / 32768,
                    eq(before + pixel),
                    "{place}"
                );
                let nearest = (u32::from(y) * (width - 1) + 16383) / 32767;
                expect_that!(nearest, eq(pixel), "{place}");
            }
        }
        Ok(())
    }

    /// Without a message, and with one that makes no sense, the picture is the whole desktop.
    #[gtest]
    fn a_picture_without_a_message_is_the_whole_desktop() {
        expect_that!(Reach::of(&[0, 0, 0, 1, 0x26, 0x01, 0xaf]), eq(Reach::ALL));
        expect_that!(Reach::of(&MESSAGE), eq(Reach::ALL));
        let backwards = unit([0xff, 0xff, 0x80, 0x00, 0x80, 0x00, 0xff, 0xff]);
        expect_that!(Reach::of(&backwards), eq(Reach::ALL));
        expect_that!(sent(Reach::ALL, 0.5, 1.0), eq((16384, 32767)));
    }

    /// The picture changes from the left to the right display while a button is held: moves and
    /// the release stay on the left one, and only then the pointer goes over to the right one.
    #[gtest]
    fn a_drag_ends_on_the_display_it_began_on() {
        let [left, right] = [LEFT, RIGHT].map(|positions| Reach::of(&unit(positions)));
        let (held, none) = (MouseButtons::PRIMARY, MouseButtons::default());
        let mut drag = Drag::default();
        expect_that!(drag.reach(none, left), eq(left));
        expect_that!(drag.reach(held, left), eq(left));
        expect_that!(drag.reach(held, right), eq(left));
        expect_that!(drag.reach(none, right), eq(left));
        expect_that!(drag.reach(none, right), eq(right));
    }
}
