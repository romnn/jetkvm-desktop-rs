//! Numbers that glide to new ones, such as places, lengths and colors.

use std::time::{Duration, Instant};

/// When something moves within a change: how long it waits, and how long it takes, in milliseconds.
#[derive(Debug, Clone, Copy)]
pub struct Timing(pub u64, pub u64);

/// For what does not move.
pub const AT_ONCE: Timing = Timing(0, 0);

/// Numbers on their way to others, which start from where they are when these change.
#[derive(Debug, Clone, Copy)]
pub struct Motion<const N: usize> {
    from: [f32; N],
    to: [f32; N],
    since: Option<Instant>,
    timing: Timing,
}

impl<const N: usize> Default for Motion<N> {
    fn default() -> Self {
        Self {
            from: [0.0; N],
            to: [0.0; N],
            since: None,
            timing: AT_ONCE,
        }
    }
}

impl<const N: usize> Motion<N> {
    /// Returns where they go.
    pub fn goal(&self) -> [f32; N] {
        self.to
    }

    /// Heads for `to` from `now` on, unless it does already.
    pub fn aim(&mut self, to: [f32; N], now: Instant, timing: Timing) {
        if to.map(f32::to_bits) != self.to.map(f32::to_bits) {
            *self = Self {
                from: self.at(now),
                to,
                since: Some(now),
                timing,
            };
        }
    }

    /// Returns the numbers as of `now`.
    pub fn at(&self, now: Instant) -> [f32; N] {
        let share = self.share(now);
        let eased = if share < 0.5 {
            4.0 * share.powi(3)
        } else {
            1.0 - (2.0 - 2.0 * share).powi(3) / 2.0
        };
        let mut between = self.to;
        for (between, from) in between.iter_mut().zip(self.from) {
            *between = egui::lerp(from..=*between, eased);
        }
        between
    }

    /// How much of its time has passed, from 0 to 1.
    fn share(&self, now: Instant) -> f32 {
        let Timing(wait, length) = self.timing;
        let Some(since) = self.since.filter(|_| length > 0) else {
            return 1.0;
        };
        let moving = now
            .saturating_duration_since(since)
            .saturating_sub(Duration::from_millis(wait));
        (moving.as_secs_f32() / Duration::from_millis(length).as_secs_f32()).min(1.0)
    }

    pub fn moves(&self, now: Instant) -> bool {
        self.share(now) < 1.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// A change starts from what is on the screen, also in the middle of another one, and comes to rest.
    #[gtest]
    fn a_change_never_jumps() {
        let start = Instant::now();
        let after = |milliseconds| start + Duration::from_millis(milliseconds);
        let mut motion = Motion::default();
        motion.aim([10.0], start, AT_ONCE);
        expect_that!(motion.at(start), eq([10.0]));
        expect_that!(motion.moves(start), eq(false));

        motion.aim([20.0], start, Timing(100, 200));
        expect_that!(motion.at(after(100)), eq([10.0]));
        expect_that!(motion.at(after(200)), eq([15.0]));
        motion.aim([0.0], after(200), Timing(0, 320));
        expect_that!(motion.at(after(200)), eq([15.0]));
        expect_that!(motion.moves(after(519)), eq(true));
        expect_that!(motion.at(after(520)), eq([0.0]));
        expect_that!(motion.moves(after(520)), eq(false));
    }
}
