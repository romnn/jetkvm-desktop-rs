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
const VIEWER_ANYWHERE: LogicalSize<f64> = LogicalSize::new(1024.0, 576.0);

/// The least width with which the viewer leaves room for the side window.
const LEAST_WIDTH: f64 = 640.0;

/// How much of the screen's width and height the windows take at most.
const SHARE: f64 = 0.8;

/// A screen, in points, as monitors can differ in how many pixels one has.
#[derive(Debug, Clone, Copy)]
struct Screen {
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
    /// Returns the size and the place of the viewer, which is in the middle together with the side window.
    fn viewer(self) -> (LogicalSize<f64>, LogicalPosition<f64>) {
        let room = self.size.width * SHARE;
        let beside = side::GAP + side::SIZE.width;
        let beside = if room - beside < LEAST_WIDTH {
            0.0
        } else {
            beside
        };
        let part = (room - beside) / VIEWER.width;
        let part = part.min(self.size.height * SHARE / VIEWER.height).min(1.0);
        let size = LogicalSize::new(VIEWER.width * part, VIEWER.height * part);
        let both = LogicalSize::new(size.width + beside, size.height.max(self.side_height()));
        (size, self.middle(both))
    }

    fn side_height(self) -> f64 {
        side::SIZE.height.min(self.size.height * SHARE)
    }

    fn middle(self, window: LogicalSize<f64>) -> LogicalPosition<f64> {
        LogicalPosition::new(
            self.position.x + (self.size.width - window.width) / 2.0,
            self.position.y + (self.size.height - window.height) / 2.0,
        )
    }
}

/// Puts a `window` of this size in the middle of the main screen, which Wayland does not tell.
pub fn center(
    event_loop: &ActiveEventLoop,
    window: WindowAttributes,
    size: LogicalSize<f64>,
) -> WindowAttributes {
    let window = window.with_inner_size(size);
    match event_loop.primary_monitor() {
        Some(screen) => window.with_position(Screen::from(screen).middle(size)),
        None => window,
    }
}

/// Gives the viewer its size and place, with the side window beside it in mind.
pub fn viewer(event_loop: &ActiveEventLoop, window: WindowAttributes) -> WindowAttributes {
    let Some(screen) = event_loop.primary_monitor() else {
        return window.with_inner_size(VIEWER_ANYWHERE);
    };
    let (size, position) = Screen::from(screen).viewer();
    window.with_inner_size(size).with_position(position)
}

/// Returns the size that the side window of this `viewer` opens with.
pub fn side_window(viewer: &Window) -> LogicalSize<f64> {
    // Wayland rounds the scale up, which makes the screen look smaller than it is.
    if graphics::is_on_wayland(viewer) {
        return side::SIZE;
    }
    let height = viewer.current_monitor().map(Screen::from);
    let height = height.map_or(side::SIZE.height, Screen::side_height);
    LogicalSize::new(side::SIZE.width, height)
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    #[gtest]
    fn the_viewer_leaves_room_around_it_and_for_the_side_window() {
        for (width, height, size, place) in [
            (3072.0, 1728.0, (1600, 900), (574, 414)),
            (1920.0, 900.0, (1212, 681), (192, 90)),
            // Beside the side window it would be too narrow here.
            (853.0, 533.0, (682, 384), (85, 53)),
            (540.0, 960.0, (432, 243), (54, 96)),
        ] {
            let screen = Screen {
                position: LogicalPosition::new(0.0, 0.0),
                size: LogicalSize::new(width, height),
            };
            let (viewer, position) = screen.viewer();
            expect_that!(
                viewer.cast::<u32>(),
                eq(LogicalSize::from(size)),
                "{width} x {height}"
            );
            expect_that!(
                position.cast::<i32>(),
                eq(LogicalPosition::from(place)),
                "{width} x {height}"
            );
        }
    }
}
