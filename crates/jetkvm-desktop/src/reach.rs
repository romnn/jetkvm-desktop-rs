//! Mouse reports stay on the display where the drag began.

use jetkvm_desktop_client::hid::{AbsoluteCoordinate, ClientMessage, MouseButtons};
use jetkvm_desktop_client::reach::Reach;

use crate::displays::Displays;

/// A drag keeps its original display until the last button is released.
#[derive(Debug, Default)]
pub struct Drag(Option<Held>);

#[derive(Debug)]
struct Held {
    reach: Reach,
    buttons: MouseButtons,
    x: AbsoluteCoordinate,
    y: AbsoluteCoordinate,
}

impl Drag {
    pub fn buttons(&self) -> MouseButtons {
        self.0.as_ref().map(|held| held.buttons).unwrap_or_default()
    }

    pub fn is_from_another(&self, shown: Reach) -> bool {
        self.0.as_ref().is_some_and(|held| held.reach != shown)
    }

    /// A discarded press must not turn a later move into a drag.
    pub fn report(
        &mut self,
        displays: &Displays,
        shown: Reach,
        position: (f64, f64),
        buttons: MouseButtons,
    ) -> Option<ClientMessage> {
        if displays.pending() || shown.is_empty() {
            return None;
        }
        let reach = self.0.as_ref().map_or(shown, |held| held.reach);
        let (x, y) = position;
        let (x, y) = reach.position(x, y)?;
        self.0 = (buttons != MouseButtons::default()).then_some(Held {
            reach,
            buttons,
            x,
            y,
        });
        Some(ClientMessage::Pointer { x, y, buttons })
    }

    /// The original viewport may already be gone when a display disappears.
    pub fn release(&mut self) -> Option<ClientMessage> {
        let Held { x, y, .. } = self.0.take()?;
        Some(ClientMessage::Pointer {
            x,
            y,
            buttons: MouseButtons::default(),
        })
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
            let [x0, x1] = start.to_be_bytes();
            let [x2, x3] = end.to_be_bytes();
            let reach = Reach::named([x0, x1, x2, x3, 0, 0, 0x7f, 0xff]);
            let frame = FrameSize {
                width,
                height: width,
            };
            let length = f32::from(u16::try_from(width)?);
            let viewport = Viewport::fit(frame, length, length);
            for pixel in 0..width {
                let (x, y) = viewport.fraction_at(pixel.into(), pixel.into());
                let (x, y) = reach.position(x, y).or_fail()?;
                let (x, y) = (x.value(), y.value());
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

    fn point(reach: Reach, buttons: MouseButtons) -> Option<ClientMessage> {
        let (x, y) = reach.position(0.5, 0.5)?;
        Some(ClientMessage::Pointer { x, y, buttons })
    }

    #[gtest]
    fn a_drag_ends_on_the_display_it_began_on() {
        let displays = Displays::default();
        let left = Reach::named(LEFT);
        let right = Reach::named(RIGHT);
        let (held, none) = (MouseButtons::PRIMARY, MouseButtons::default());
        let mut drag = Drag::default();
        let middle = (0.5, 0.5);
        expect_that!(
            drag.report(&displays, left, middle, held),
            eq(&point(left, held))
        );
        expect_that!(drag.is_from_another(right), eq(true));
        expect_that!(
            drag.report(&displays, right, middle, held),
            eq(&point(left, held))
        );
        expect_that!(
            drag.report(&displays, right, middle, none),
            eq(&point(left, none))
        );
        expect_that!(
            drag.report(&displays, right, middle, none),
            eq(&point(right, none))
        );
    }

    #[gtest]
    fn an_unreachable_display_ends_the_drag() {
        let displays = Displays::default();
        let left = Reach::named(LEFT);
        let beyond = Reach::named([0xff, 0xff, 0x80, 0, 0xff, 0xff, 0x80, 0]);
        let (held, up) = (MouseButtons::PRIMARY, MouseButtons::default());
        let mut drag = Drag::default();
        let middle = (0.5, 0.5);
        expect_that!(
            drag.report(&displays, left, middle, held),
            eq(&point(left, held))
        );
        expect_that!(drag.release(), eq(&point(left, up)));
        expect_that!(drag.report(&displays, beyond, middle, held), none());
        expect_that!(drag.buttons(), eq(up));
        expect_that!(drag.report(&displays, beyond, middle, up), none());
        expect_that!(drag.release(), none());
    }

    #[gtest]
    fn only_a_presented_picture_of_the_last_choice_allows_a_press() {
        use crate::pairing::ChosenDisplay;

        let mut displays = Displays::default();
        let _requests = displays.requests();
        let display = |id: &str| ChosenDisplay {
            id: id.into(),
            name: id.into(),
        };
        let left = Reach::named(LEFT);
        let right = Reach::named(RIGHT);
        let (held, up) = (MouseButtons::PRIMARY, MouseButtons::default());
        let mut drag = Drag::default();
        let middle = (0.5, 0.5);
        expect_that!(
            drag.report(&displays, left, middle, held),
            eq(&point(left, held))
        );
        expect_that!(drag.release(), eq(&point(left, up)));
        displays.choose(display("right"));
        expect_that!(drag.report(&displays, left, middle, held), none());
        displays.choose(display("left"));
        displays.choose(display("right"));
        for choice in [None, Some(1), Some(2)] {
            displays.presented(choice);
            expect_that!(drag.report(&displays, right, middle, held), none());
            expect_that!(drag.buttons(), eq(up));
        }
        displays.presented(Some(3));
        displays.presented(None);
        expect_that!(
            drag.report(&displays, right, middle, up),
            eq(&point(right, up))
        );
        expect_that!(
            drag.report(&displays, right, middle, held),
            eq(&point(right, held))
        );
        expect_that!(drag.release(), eq(&point(right, up)));

        // A failed capture returns to the same display with the new choice number.
        displays.choose(display("left"));
        displays.presented(Some(3));
        expect_that!(drag.report(&displays, right, middle, held), none());
        displays.presented(Some(4));
        expect_that!(
            drag.report(&displays, right, middle, held),
            eq(&point(right, held))
        );
        expect_that!(drag.release(), eq(&point(right, up)));

        // Choosing the fallback itself must also produce a new picture.
        displays.choose(display("right"));
        expect_that!(drag.report(&displays, right, middle, held), none());
        displays.presented(Some(5));
        expect_that!(
            drag.report(&displays, right, middle, held),
            eq(&point(right, held))
        );
    }
}
