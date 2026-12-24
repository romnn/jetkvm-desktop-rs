//! When a TV may ask for a picture to start at.

use std::time::Duration;

use tokio::time::Instant;

/// How long a TV waits at least between two pictures it asks for to start at, at first and at
/// most.
///
/// Each one makes the JetKVM hold back its pictures until it sent it, which pauses the
/// computer's own view for some 300 ms, so a TV on a bad network may not do that all the time.
/// A TV that starts asks again soon, as it drops what arrives before its decoder is ready.
const FIRST_PAUSE: Duration = Duration::from_secs(1);
const LAST_PAUSE: Duration = Duration::from_secs(10);

/// How long the keyframe may take that whoever feeds the pictures asked for after a gap in them.
///
/// Asking for another one meanwhile would pause the computer's view a second time.
const SOURCE_REFRESH: Duration = Duration::from_secs(3);

/// What a TV has of the pictures, and when it may ask for one to start at.
#[derive(Debug)]
pub(crate) struct Refresh {
    /// Whether the TV has every picture the next one builds on.
    current: bool,
    /// When it may ask again, and how long it waits after that.
    next: Instant,
    pause: Duration,
}

impl Refresh {
    /// Begins with a TV that has nothing yet and may ask at once.
    pub(crate) fn new() -> Self {
        Self {
            current: false,
            next: Instant::now(),
            pause: FIRST_PAUSE,
        }
    }

    /// Whether the TV has every picture the next one builds on.
    pub(crate) fn is_current(&self) -> bool {
        self.current
    }

    /// Notes what is missing before the next unit: at its source unless it is `contiguous`, or
    /// `after_drop` because the feed left out the one before.
    pub(crate) fn note_gaps(&mut self, contiguous: bool, after_drop: bool) {
        if !contiguous && self.current {
            self.next = self.next.max(Instant::now() + SOURCE_REFRESH);
        }
        self.current &= contiguous && !after_drop;
    }

    /// Notes that the TV gets a picture it can start at.
    pub(crate) fn start(&mut self) {
        self.current = true;
    }

    /// Notes that the TV misses a picture.
    pub(crate) fn lose(&mut self) {
        self.current = false;
    }

    /// Whether to ask for a picture to start at now: the TV needs one, and did not ask just
    /// before.
    pub(crate) fn is_due(&mut self) -> bool {
        let now = Instant::now();
        let due = !self.current && now >= self.next;
        if due {
            self.next = now + self.pause;
            self.pause = (self.pause * 2).min(LAST_PAUSE);
        }
        due
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// Asks every tenth of a second for `duration`, and returns after how many milliseconds
    /// that was due.
    async fn due(refresh: &mut Refresh, duration: Duration) -> Vec<u128> {
        let start = Instant::now();
        let mut at = Vec::new();
        while start.elapsed() < duration {
            if refresh.is_due() {
                at.push(start.elapsed().as_millis());
            }
            tokio::time::advance(Duration::from_millis(100)).await;
        }
        at
    }

    /// A TV that never gets what it needs asks less and less often, and one that has it not at
    /// all.
    #[tokio::test(start_paused = true)]
    async fn a_tv_asks_less_and_less_often() {
        let mut refresh = Refresh::new();
        let at = due(&mut refresh, Duration::from_secs(36)).await;
        assert_that!(
            at,
            elements_are![
                eq(&0),
                eq(&1000),
                eq(&3000),
                eq(&7000),
                eq(&15000),
                eq(&25000),
                eq(&35000)
            ]
        );
        refresh.start();
        assert_that!(due(&mut refresh, Duration::from_secs(20)).await, is_empty());
    }

    /// Whoever feeds the pictures asks for a keyframe after a gap at the source, so the TV gives
    /// it time; a gap that only the TV has is its own to ask for.
    #[tokio::test(start_paused = true)]
    async fn a_gap_at_the_source_is_not_the_tvs() {
        let mut refresh = Refresh::new();
        refresh.start();
        refresh.note_gaps(false, false);
        assert_that!(refresh.is_current(), eq(false));
        let at = due(&mut refresh, Duration::from_secs(4)).await;
        assert_that!(at, elements_are![eq(&3000)]);

        let mut refresh = Refresh::new();
        refresh.start();
        refresh.note_gaps(true, true);
        assert_that!(refresh.is_due(), eq(true));
    }
}
