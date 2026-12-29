use std::ops::Range;

use winit::dpi::PhysicalSize;
use winit::window::ResizeDirection;
use winit::window::ResizeDirection::{East, North, NorthEast, NorthWest, South, SouthWest, West};

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Rect {
    pub x: Range<i32>,
    pub y: Range<i32>,
}

impl Rect {
    /// A taskbar or screen edge can stop the client from growing but cannot make it shrink.
    pub fn room_below(&self, work: impl Iterator<Item = Self>, bottom_border: i32) -> Option<u32> {
        let bottom = work
            .filter(|area| {
                self.x.start < area.x.end
                    && area.x.start < self.x.end
                    && self.y.start < area.y.end
                    && area.y.start < self.y.end
            })
            .map(|area| area.y.end)
            .min()?;
        let client_bottom = (bottom - bottom_border).max(self.y.end);
        u32::try_from(client_bottom - self.y.start).ok()
    }

    pub fn resize(mut self, edge: ResizeDirection, ratio: f64, frame: PhysicalSize<i32>) -> Self {
        let width = f64::from(self.x.end - self.x.start - frame.width);
        let height = f64::from(self.y.end - self.y.start - frame.height);
        let height = match edge {
            North | South => height,
            West | East => width / ratio,
            // The nearest corner on the diagonal follows a drag in either direction.
            _ => (width * ratio + height) / (ratio * ratio + 1.0),
        };
        let size = PhysicalSize::new((height * ratio).max(1.0), height.max(1.0)).cast::<i32>();
        if matches!(edge, West | NorthWest | SouthWest) {
            self.x.start = self.x.end - frame.width - size.width;
        } else {
            self.x.end = self.x.start + frame.width + size.width;
        }
        if matches!(edge, North | NorthWest | NorthEast) {
            self.y.start = self.y.end - frame.height - size.height;
        } else {
            self.y.end = self.y.start + frame.height + size.height;
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use jetkvm_desktop_video::FrameSize;
    use winit::window::ResizeDirection::SouthEast;

    const FRAME: PhysicalSize<i32> = PhysicalSize::new(20, 40);
    const FOUR_BY_THREE: FrameSize = FrameSize {
        width: 4,
        height: 3,
    };

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            x: left..right,
            y: top..bottom,
        }
    }

    #[gtest]
    fn a_taller_picture_stays_visible_on_the_shorter_monitor() {
        let work = [rect(0, 0, 1920, 1040), rect(1920, 0, 4480, 1400)];
        // The 960 by 540 picture has a 30-pixel title bar and 10-pixel borders.
        let client = rect(1530, 470, 2490, 1010);
        let inner = PhysicalSize::new(960, 540);
        let fitted = client
            .room_below(work.into_iter(), 10)
            .and_then(|room| super::super::fit(FOUR_BY_THREE, inner, room));
        expect_that!(fitted, some(eq(PhysicalSize::new(960, 560))));
    }

    #[gtest]
    fn only_a_shorter_picture_shrinks_a_window_across_stacked_monitors() {
        let work = [rect(0, -1080, 1920, 0), rect(0, 0, 1920, 1040)];
        let client = rect(200, -130, 1160, 410);
        let inner = PhysicalSize::new(960, 540);
        let room = client.room_below(work.into_iter(), 10);
        expect_that!(room, some(eq(540)));
        let fit = |picture| room.and_then(|room| super::super::fit(picture, inner, room));
        expect_that!(fit(FOUR_BY_THREE), none());
        let cinema = FrameSize {
            width: 12,
            height: 5,
        };
        expect_that!(fit(cinema), some(eq(PhysicalSize::new(960, 400))));
    }

    #[gtest]
    fn only_screens_showing_the_picture_limit_its_height() {
        let work = [
            rect(0, 0, 1920, 1040),
            rect(1920, -900, 4480, -40),
            rect(1920, 0, 4480, 1400),
        ];
        let client = rect(1920, 470, 2880, 1010);
        expect_that!(client.room_below(work.into_iter(), 10), some(eq(920)));
    }

    #[gtest]
    fn only_the_content_keeps_its_shape_and_the_opposite_corner_stays_put() {
        let drag = |edge| rect(-900, 100, -80, 740).resize(edge, 2.0, FRAME);
        expect_that!(drag(West), eq(&rect(-900, 100, -80, 540)));
        expect_that!(drag(North), eq(&rect(-900, 100, 320, 740)));

        // The point on the diagonal nearest to 800 by 600 is 880 by 440.
        expect_that!(drag(NorthWest), eq(&rect(-980, 260, -80, 740)));
        expect_that!(drag(SouthEast), eq(&rect(-900, 100, 0, 580)));
    }

    #[gtest]
    fn a_window_can_grow_back_with_its_left_edge_off_screen() {
        let drag = |right| rect(-5, 500, right, 990).resize(East, 16.0 / 9.0, FRAME);
        expect_that!(drag(655), eq(&rect(-5, 500, 655, 900)));
        expect_that!(drag(815), eq(&rect(-5, 500, 815, 990)));
        expect_that!(drag(1135), eq(&rect(-5, 500, 1135, 1170)));
    }
}
