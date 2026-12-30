//! How large the windows open, and where.
//!
//! See [ADR 89](../../../adr/0089-the-windows-open-in-the-middle.md).

use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event_loop::ActiveEventLoop;
use winit::monitor::MonitorHandle;
use winit::window::{Window, WindowAttributes};

use crate::side;

const VIEWER: LogicalSize<f64> = LogicalSize::new(1600.0, 900.0);

/// How much of the screen's width and height the windows take at most.
const SHARE: f64 = 0.8;

/// The screen that a window opens on.
#[derive(Debug, Clone, Copy)]
pub struct Screen {
    position: PhysicalPosition<i32>,
    size: PhysicalSize<u32>,
    scale: f64,
}

impl From<MonitorHandle> for Screen {
    fn from(monitor: MonitorHandle) -> Self {
        Self {
            position: monitor.position(),
            size: monitor.size(),
            scale: monitor.scale_factor(),
        }
    }
}

impl Screen {
    pub fn of(window: &Window) -> Option<Self> {
        window.current_monitor().map(Self::from)
    }

    /// Returns the screen of the `last` window, or else the main one.
    pub fn next(event_loop: &ActiveEventLoop, last: Option<Self>) -> Option<Self> {
        last.or_else(|| {
            let main = event_loop.primary_monitor();
            // Wayland does not say which one that is.
            let screen = main.or_else(|| event_loop.available_monitors().next());
            screen.map(Self::from)
        })
    }

    /// Gives the viewer its size and place, with the side window to the right of it in mind.
    pub fn center_viewer(self, window: WindowAttributes) -> WindowAttributes {
        let viewer = self.viewer();
        let both = LogicalSize::new(
            viewer.width + side::GAP + side::SIZE.width,
            viewer.height.max(self.side().height),
        );
        window
            .with_inner_size(viewer)
            .with_position(self.middle(both))
    }

    /// Returns the size that the side window opens with.
    pub fn side(self) -> LogicalSize<f64> {
        let height = side::SIZE.height.min(self.room().height);
        LogicalSize::new(side::SIZE.width, height)
    }

    fn viewer(self) -> LogicalSize<f64> {
        let room = self.room();
        let width = room.width - side::GAP - side::SIZE.width;
        let part = (width / VIEWER.width)
            .min(room.height / VIEWER.height)
            .min(1.0);
        LogicalSize::new(VIEWER.width * part, VIEWER.height * part)
    }

    fn room(self) -> LogicalSize<f64> {
        let size = self.size.to_logical::<f64>(self.scale);
        LogicalSize::new(size.width * SHARE, size.height * SHARE)
    }

    /// Returns where a `window` of this size is in the middle of the screen.
    pub fn middle(self, window: LogicalSize<f64>) -> PhysicalPosition<i32> {
        let window = window.to_physical::<f64>(self.scale);
        let position = self.position.cast::<f64>();
        let size = self.size.cast::<f64>();
        PhysicalPosition::new(
            position.x + (size.width - window.width) / 2.0,
            position.y + (size.height - window.height) / 2.0,
        )
        .cast()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    fn screen(width: u32, height: u32, scale: f64) -> Screen {
        Screen {
            position: PhysicalPosition::new(100, 0),
            size: PhysicalSize::new(width, height),
            scale,
        }
    }

    /// The scale changes no size in points, and both windows leave a tenth of the screen on each side.
    #[gtest]
    fn both_windows_fit_on_the_screen() {
        for (screen, width, height) in [
            (screen(6144, 3456, 2.0), 1600, 900),
            (screen(3840, 2160, 2.0), 1212, 682),
            (screen(1920, 1080, 1.0), 1212, 682),
            (screen(1366, 768, 1.0), 769, 432),
        ] {
            let viewer = screen.viewer();
            expect_that!(viewer.cast::<u32>(), eq(LogicalSize::new(width, height)));
            let room = screen.room();
            expect_that!(
                viewer.width + side::GAP + side::SIZE.width,
                le(room.width + 0.001)
            );
            expect_that!(screen.side().height, le(room.height));
        }
    }

    #[gtest]
    fn a_window_is_in_the_middle_of_its_own_screen() {
        let middle = screen(3840, 2160, 2.0).middle(LogicalSize::new(340.0, 480.0));
        expect_that!(middle, eq(PhysicalPosition::new(1680, 600)));
    }
}
