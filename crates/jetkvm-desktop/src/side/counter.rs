//! Numbers that count: each passes every whole number between the one it shows and its goal.

use std::time::{Duration, Instant};

use super::history::CALM;

/// The shortest time a number stays before the next, a little less than one frame at 60 Hz.
const FASTEST_STEP: Duration = Duration::from_millis(14);

/// How long the last step before the goal takes, which the ones before it share.
const LAST_STEP: Duration = Duration::from_millis(120);

/// A number on its way to the latest measurement.
///
/// So that it does not go back and forth, only a large change sets a new goal before the
/// number has rested for [`CALM`].
#[derive(Debug, Default)]
pub struct Counter {
    goal: Option<Goal>,
    shown: i64,
    moved: Option<Instant>,
}

#[derive(Debug, Clone, Copy)]
struct Goal {
    value: f64,
    set: Instant,
}

impl Counter {
    /// Heads for `value`, or shows at once that there is none.
    pub fn aim(&mut self, value: Option<f64>, now: Instant) {
        let Some(value) = value else {
            self.goal = None;
            return;
        };
        let Some(goal) = self.goal else {
            // There is nothing to count from.
            self.shown = whole(value);
            self.goal = Some(Goal { value, set: now });
            return;
        };
        let large = (value - goal.value).abs() > (goal.value * 0.4).max(1.0);
        if large || now.saturating_duration_since(goal.set) >= CALM {
            self.goal = Some(Goal { value, set: now });
        }
    }

    /// Heads for `value` without resting, for one that is calm already.
    pub fn follow(&mut self, value: Option<f64>, now: Instant) {
        if let (Some(goal), Some(value)) = (&mut self.goal, value) {
            goal.value = value;
        } else {
            self.aim(value, now);
        }
    }

    /// Goes at most one step towards the goal, and slows down as it arrives; returns how long the
    /// next step waits, or `None` at the goal.
    pub fn step(&mut self, now: Instant) -> Option<Duration> {
        if self.wait(now)?.is_zero() {
            self.shown += self.left().signum();
            self.moved = Some(now);
        }
        self.wait(now)
    }

    fn wait(&self, now: Instant) -> Option<Duration> {
        let steps = u32::try_from(self.left().unsigned_abs()).unwrap_or(u32::MAX);
        let pause = LAST_STEP.checked_div(steps)?.max(FASTEST_STEP);
        let moved = self.moved.map(|moved| now.saturating_duration_since(moved));
        Some(moved.map_or(Duration::ZERO, |moved| pause.saturating_sub(moved)))
    }

    /// How far it is from the goal.
    fn left(&self) -> i64 {
        self.goal.map_or(0, |goal| whole(goal.value) - self.shown)
    }

    /// The value it heads for, which decides whether it is in trouble.
    pub fn goal(&self) -> Option<f64> {
        self.goal.map(|goal| goal.value)
    }

    /// The number as text, `<1` for a little that is not nothing, or `None` without a value.
    pub fn text(&self) -> Option<String> {
        let Goal { value, .. } = self.goal?;
        Some(if self.shown == 0 && value > 0.0 && whole(value) == 0 {
            "<1".to_owned()
        } else {
            self.shown.to_string()
        })
    }
}

fn whole(value: f64) -> i64 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "every metric is far below i64's range, and a cast from a float saturates"
    )]
    let whole = value.round() as i64;
    whole
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    const FRAME: Duration = Duration::from_micros(16_667);

    /// From 60 to 85, the number shows each whole number in between, within a second.
    #[gtest]
    fn a_number_passes_every_step() {
        let start = Instant::now();
        let mut counter = Counter::default();
        counter.aim(Some(60.0), start);
        expect_that!(counter.text(), some(eq("60")));
        counter.aim(Some(85.4), start + CALM);
        let mut shown = vec![counter.shown];
        for frame in 0..60 {
            counter.step(start + CALM + frame * FRAME);
            if shown.last() != Some(&counter.shown) {
                shown.push(counter.shown);
            }
        }
        expect_that!(shown, eq(&(60..=85).collect::<Vec<_>>()));
    }

    /// A small change waits until the number has rested, a large one does not, and either
    /// way no value is kept forever.
    #[gtest]
    fn small_changes_wait() {
        let start = Instant::now();
        let mut counter = Counter::default();
        counter.aim(Some(20.0), start);
        counter.aim(Some(24.0), start + CALM / 2);
        expect_that!(counter.goal(), some(eq(20.0)));
        counter.aim(Some(24.0), start + CALM);
        expect_that!(counter.goal(), some(eq(24.0)));
        counter.aim(Some(60.0), start + CALM + FRAME);
        expect_that!(counter.goal(), some(eq(60.0)));
    }

    /// Without a value the number is gone at once, and the next one needs no counting.
    #[gtest]
    fn a_missing_value_shows_at_once() {
        let start = Instant::now();
        let mut counter = Counter::default();
        expect_that!(counter.text(), none());
        counter.aim(Some(0.3), start);
        expect_that!(counter.text(), some(eq("<1")));
        counter.aim(None, start + FRAME);
        expect_that!(counter.text(), none());
        counter.aim(Some(48.0), start + 2 * FRAME);
        expect_that!(counter.text(), some(eq("48")));
    }
}
