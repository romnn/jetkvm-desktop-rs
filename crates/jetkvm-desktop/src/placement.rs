//! How large the windows open, and where.
//!
//! See [ADR 89](../../../adr/0089-the-windows-open-in-the-middle.md).

use winit::dpi::{LogicalPosition, LogicalSize};
use winit::event_loop::ActiveEventLoop;
use winit::monitor::MonitorHandle;
use winit::window::{Window, WindowAttributes};

use crate::{graphics, side};

const VIEWER: LogicalSize<f64> = LogicalSize::new(1600.0, 900.0);

/// The size of the viewer where nothing is known of the screen.
const VIEWER_ANYWHERE: LogicalSize<f64> = LogicalSize::new(1280.0, 720.0);

/// How much of the screen's width and height the windows take at most.
const SHARE: f64 = 0.8;

/// A screen, in points, as monitors can differ in how many pixels one has.
#[derive(Debug, Clone, Copy)]
pub struct Screen {
    position: LogicalPosition<f64>,
    size: LogicalSize<f64>,
}

impl From<MonitorHandle> for Screen {
    fn from(monitor: MonitorHandle) -> Self {
        let scale = monitor.scale_factor();
        Self {
            position: monitor.position().to_logical(scale),
            size: monitor.size().to_logical(scale),
        }
    }
}

impl Screen {
    /// Returns the main screen, which Wayland does not tell.
    fn main(event_loop: &ActiveEventLoop) -> Option<Self> {
        let main = event_loop.primary_monitor()?;
        let mut screens = event_loop.available_monitors();
        // Under X11, winit makes one up where none is the main one.
        let is_real = screens.any(|screen| screen == main);
        let screen = if is_real {
            main
        } else {
            event_loop.available_monitors().next()?
        };
        Some(screen.into())
    }

    /// Returns the size that the viewer opens with, and that of the side window beside it.
    fn windows(self) -> [LogicalSize<f64>; 2] {
        let room = LogicalSize::new(self.size.width * SHARE, self.size.height * SHARE);
        let beside = room.width - side::GAP - side::SIZE.width;
        // On a narrow screen, the viewer matters more than what is beside it.
        let width = if beside < side::SIZE.width {
            room.width
        } else {
            beside
        };
        let part = (width / VIEWER.width).min(room.height / VIEWER.height);
        let part = part.min(1.0);
        [
            LogicalSize::new(VIEWER.width * part, VIEWER.height * part),
            LogicalSize::new(side::SIZE.width, side::SIZE.height.min(room.height)),
        ]
    }

    /// Returns where the viewer is when it and the side window are in the middle as a pair.
    fn place_of_viewer(self) -> LogicalPosition<f64> {
        let [viewer, side] = self.windows();
        let both = viewer.width + side::GAP + side.width;
        self.middle(LogicalSize::new(
            if both > self.size.width {
                viewer.width
            } else {
                both
            },
            viewer.height.max(side.height),
        ))
    }

    fn middle(self, window: LogicalSize<f64>) -> LogicalPosition<f64> {
        LogicalPosition::new(
            self.position.x + (self.size.width - window.width) / 2.0,
            self.position.y + (self.size.height - window.height) / 2.0,
        )
    }
}

/// Puts a `window` of this size in the middle of the main screen.
pub fn center(
    event_loop: &ActiveEventLoop,
    window: WindowAttributes,
    size: LogicalSize<f64>,
) -> WindowAttributes {
    let window = window.with_inner_size(size);
    match Screen::main(event_loop) {
        Some(screen) => window.with_position(screen.middle(size)),
        None => window,
    }
}

/// Gives the viewer its size and place, with the side window beside it in mind.
pub fn viewer(event_loop: &ActiveEventLoop, window: WindowAttributes) -> WindowAttributes {
    let Some(screen) = Screen::main(event_loop) else {
        return window.with_inner_size(VIEWER_ANYWHERE);
    };
    let [size, _] = screen.windows();
    window
        .with_inner_size(size)
        .with_position(screen.place_of_viewer())
}

/// Returns the size that the side window of this `viewer` opens with.
pub fn side_window(viewer: &Window) -> LogicalSize<f64> {
    // Wayland rounds the scale up, which makes the screen look smaller than it is.
    let screen = (!graphics::is_on_wayland(viewer))
        .then(|| viewer.current_monitor())
        .flatten();
    screen.map_or(side::SIZE, |screen| {
        let [_, size] = Screen::from(screen).windows();
        size
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    fn screen(width: f64, height: f64) -> Screen {
        Screen {
            position: LogicalPosition::new(100.0, 0.0),
            size: LogicalSize::new(width, height),
        }
    }

    #[gtest]
    fn the_viewer_is_as_large_as_the_screen_allows() {
        for (screen, width, height) in [
            (screen(3072.0, 1728.0), 1600, 900),
            (screen(1920.0, 1080.0), 1212, 682),
            (screen(1366.0, 768.0), 769, 432),
            // Beside the side window it would be tiny here.
            (screen(540.0, 960.0), 432, 243),
        ] {
            let [viewer, _] = screen.windows();
            expect_that!(viewer.cast::<u32>(), eq(LogicalSize::new(width, height)));
        }
    }

    #[gtest]
    fn both_windows_are_in_the_middle_as_a_pair() {
        let place = screen(1920.0, 1080.0).place_of_viewer();
        expect_that!(place.x, near(100.0 + 192.0, 0.01));
        expect_that!(place.y, near(108.0, 0.01));
    }
}
