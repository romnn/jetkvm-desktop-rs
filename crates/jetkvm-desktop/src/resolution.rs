//! Waits for the pictures to follow the resolution that the user chose.

use std::time::{Duration, Instant};

use jetkvm_desktop_client::video::{DEFAULT_RESOLUTION, Resolution};
use jetkvm_desktop_video::FrameSize;

/// The computer can have a lower limit of its own, which leaves the picture as it is.
const PATIENCE: Duration = Duration::from_secs(5);

/// A change that should give the pictures another size.
pub struct Change {
    before: FrameSize,
    until: Instant,
}

impl Change {
    /// Returns the change from one limit to another, or `None` when a `display` looks the same under both, or
    /// the `picture` has the new size already.
    pub fn new(
        display: Resolution,
        picture: FrameSize,
        (from, to): (Option<Resolution>, Option<Resolution>),
        now: Instant,
    ) -> Option<Self> {
        let size = |limit: Option<Resolution>| display.within(limit.unwrap_or(DEFAULT_RESOLUTION));
        let after = size(to);
        let is_there = (picture.width, picture.height) == (after.width, after.height);
        (size(from) != after && !is_there).then(|| Self {
            before: picture,
            until: now + PATIENCE,
        })
    }

    /// Whether no `picture` of another size has come yet.
    pub fn is_pending(&self, picture: Option<FrameSize>, now: Instant) -> bool {
        now < self.until && picture.is_none_or(|picture| picture == self.before)
    }
}

#[cfg(test)]
mod tests {
    use googletest::prelude::*;

    use super::*;

    #[gtest]
    fn a_change_waits_for_another_size_but_not_forever() {
        let size = |width, height| Resolution { width, height };
        let picture = |width, height| FrameSize { width, height };
        let (small, large) = (size(1920, 1080), size(3840, 2160));
        let (now, full) = (Instant::now(), picture(3840, 2160));
        let change = |display, limits| Change::new(display, full, limits, now);
        // The computer's own limit gave this size before the user asked for it.
        let capped = Change::new(large, picture(1920, 1080), (None, Some(small)), now);
        expect_that!(capped.is_none(), eq(true));

        expect_that!(change(large, (None, Some(large))).is_none(), eq(true));
        expect_that!(change(small, (None, Some(small))).is_none(), eq(true));

        let change = change(large, (None, Some(small))).unwrap();
        expect_that!(change.is_pending(Some(full), now), eq(true));
        expect_that!(change.is_pending(None, now), eq(true));
        // A computer with a lower limit of its own sends less than was asked for.
        for (width, height) in [(1920, 1080), (1280, 720)] {
            let arrived = Some(picture(width, height));
            expect_that!(change.is_pending(arrived, now), eq(false));
        }
        expect_that!(change.is_pending(Some(full), now + PATIENCE), eq(false));
    }
}
