//! When a TV may ask for a picture to start at.

use std::time::Duration;

use tokio::time::Instant;

/// How long a TV waits at least between two pictures it asks for to start at, at first and at
/// most.
///
/// Each one makes the JetKVM hold back its pictures until it sent it, which pauses the
/// computer's own view for some 300 ms, so a TV on a bad network may not do that all the time.
/// A TV that starts asks again soon, as it drops what arrives before its decoder is ready, and so
/// does one that has not asked for a while.
const FIRST_PAUSE: Duration = Duration::from_secs(1);
const LAST_PAUSE: Duration = Duration::from_secs(10);

/// How long the keyframe may take that whoever feeds the pictures asked for after a gap in them.
///
/// Asking for another one meanwhile would pause the computer's view a second time.
const SOURCE_REFRESH: Duration = Duration::from_secs(3);

/// What a TV has of the pictures, and when it may ask for one to start at.
#[derive(Debug)]
pub(crate) struct Refresh {
    /// Since when the TV has missed a picture the next one builds on, unless it has every one.
    lost: Option<Instant>,
    /// When it may ask again, and how long it waits after that.
    next: Instant,
    pause: Duration,
}

impl Refresh {
    /// Begins with a TV that has nothing yet and may ask at once.
    pub(crate) fn new() -> Self {
        Self {
            lost: Some(Instant::now()),
            next: Instant::now(),
            pause: FIRST_PAUSE,
        }
    }

    /// Whether the TV has every picture the next one builds on.
    pub(crate) fn is_current(&self) -> bool {
        self.lost.is_none()
    }

    /// Since when the TV has waited for a picture to start at, unless it has every picture the
    /// next one builds on.
    pub(crate) fn lost_since(&self) -> Option<Instant> {
        self.lost
    }

    /// Notes what is missing before the next unit: at its source unless it is `contiguous`, or
    /// `after_drop` because the feed left out the one before.
    pub(crate) fn note_gaps(&mut self, contiguous: bool, after_drop: bool) {
        if !contiguous && self.is_current() {
            self.next = self.next.max(Instant::now() + SOURCE_REFRESH);
        }
        if !contiguous || after_drop {
            self.lose();
        }
    }

    /// Notes that the TV is ready for its first picture, and waits for that from now on.
    pub(crate) fn begin(&mut self) {
        self.lost = Some(Instant::now());
    }

    /// Notes that the TV gets a picture it can start at.
    pub(crate) fn start(&mut self) {
        self.lost = None;
    }

    /// Notes that the TV misses a picture, from now on unless it missed one already.
    pub(crate) fn lose(&mut self) {
        self.lost.get_or_insert_with(Instant::now);
    }

    /// Whether to ask for a picture to start at now: the TV needs one, and did not ask just
    /// before.
    pub(crate) fn is_due(&mut self) -> bool {
        let now = Instant::now();
        let due = self.lost.is_some() && now >= self.next;
        if due {
            // What it missed long ago says nothing about the network now.
            if now - self.next > LAST_PAUSE {
                self.pause = FIRST_PAUSE;
            }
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

        // It has played for a while since, so another loss is not one more on a bad network.
        refresh.lose();
        let at = due(&mut refresh, Duration::from_secs(3)).await;
        assert_that!(at, elements_are![eq(&0), eq(&1000)]);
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

    /// A TV waits from the first picture it misses, however many more it misses, until it gets
    /// one to start at.
    #[tokio::test(start_paused = true)]
    async fn a_wait_lasts_from_the_first_loss_to_the_next_start() {
        let mut refresh = Refresh::new();
        refresh.start();
        assert_that!(refresh.lost_since(), none());

        let lost = Instant::now();
        refresh.lose();
        tokio::time::advance(Duration::from_secs(5)).await;
        refresh.lose();
        refresh.note_gaps(false, true);
        assert_that!(refresh.lost_since(), some(eq(lost)));

        refresh.start();
        assert_that!(refresh.lost_since(), none());
    }
}
