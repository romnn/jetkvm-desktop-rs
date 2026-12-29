//! The viewer adjusts the height once for each new picture shape.

use jetkvm_desktop_video::FrameSize;
use winit::dpi::{PhysicalSize, Pixel as _};
use winit::window::Window;

#[cfg(any(windows, test))]
mod geometry;

cfg_select! {
    target_os = "linux" => {
        mod linux;
        use linux::constrain;
    }
    target_os = "macos" => {
        mod macos;
        use macos::constrain;
    }
    windows => {
        #[expect(unsafe_code, reason = "Windows sends the proposed rectangle to a window procedure")]
        mod windows;
        use windows::constrain;
    }
}

/// The opening size or the last picture's ratio stays with the window across computers.
#[derive(Debug, PartialEq, Eq)]
pub enum Shape {
    Opening(PhysicalSize<u32>),
    Picture(FrameSize),
}

impl Shape {
    /// Returns the new inner size where the desktop grants it immediately.
    pub fn presented(&mut self, window: &Window, picture: FrameSize) -> Option<PhysicalSize<u32>> {
        let previous = self.change(picture)?;
        if crate::graphics::is_on_wayland(window) {
            return None;
        }

        let inner = window.inner_size();
        let resized = matches!(previous, Self::Opening(size) if size != inner);
        let size = constrain(window, picture, (!resized).then_some(inner))
            .inspect_err(|err| tracing::warn!(%err, "could not set the shape of the viewer"))
            .ok()??;
        window.request_inner_size(size)
    }

    /// Remember the ratio even if the desktop declines the request.
    fn change(&mut self, picture: FrameSize) -> Option<Self> {
        if let Self::Picture(last) = self
            && u64::from(picture.width) * u64::from(last.height)
                == u64::from(picture.height) * u64::from(last.width)
        {
            return None;
        }
        Some(std::mem::replace(self, Self::Picture(picture)))
    }
}

fn picture_height(picture: FrameSize, width: u32) -> u32 {
    u32::from_f64(f64::from(width) * f64::from(picture.height) / f64::from(picture.width))
}

fn fit(picture: FrameSize, inner: PhysicalSize<u32>, room: u32) -> Option<PhysicalSize<u32>> {
    let height = picture_height(picture, inner.width).min(room);
    (height > 0 && height != inner.height).then_some(PhysicalSize::new(inner.width, height))
}

#[cfg(not(windows))]
fn room_below(window: &Window, inner: PhysicalSize<u32>) -> Option<u32> {
    let monitor = window.current_monitor()?;
    let top = window
        .outer_position()
        .ok()?
        .y
        .saturating_sub(monitor.position().y);
    let frame = window.outer_size().height.saturating_sub(inner.height);
    monitor
        .size()
        .height
        .checked_sub(u32::try_from(top).unwrap_or(0))?
        .checked_sub(frame)
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    pub(super) const WIDE: FrameSize = FrameSize {
        width: 1920,
        height: 1080,
    };
    pub(super) const TALL: FrameSize = FrameSize {
        width: 1080,
        height: 1920,
    };

    #[gtest]
    fn only_a_change_of_ratio_prompts_another_request() {
        let opening = PhysicalSize::new(800, 600);
        let mut shape = Shape::Opening(opening);
        expect_that!(shape.change(WIDE), some(eq(&Shape::Opening(opening))));
        expect_that!(
            shape.change(FrameSize {
                width: 1280,
                height: 720
            }),
            none()
        );
        expect_that!(shape.change(TALL), some(eq(&Shape::Picture(WIDE))));
        expect_that!(shape.change(TALL), none());
        expect_that!(shape.change(WIDE), some(eq(&Shape::Picture(TALL))));
    }

    #[gtest]
    fn the_height_follows_the_picture_until_the_screen_ends() {
        let inner = PhysicalSize::new(801, 600);
        expect_that!(fit(WIDE, inner, 800), some(eq(PhysicalSize::new(801, 451))));
        expect_that!(fit(TALL, inner, 800), some(eq(PhysicalSize::new(801, 800))));
        expect_that!(fit(TALL, inner, 600), none());
        expect_that!(fit(WIDE, PhysicalSize::new(800, 450), 800), none());
    }
}
