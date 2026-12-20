//! Pacing of keyframe requests to the time the device takes to answer one.

use std::time::{Duration, Instant};

/// How long a keyframe request waits for its keyframe before another may go out.
///
/// The firmware answers a request by dropping every picture until the next keyframe, and the
/// OS Services encoder holds a keyframe back for up to 700 ms after the last one.
/// A second request while the first is answered therefore freezes the picture for over a
/// second, so the interval covers that wait and a 4K keyframe's transfer over a slow link.
///
/// [`super::Session::request_keyframe`] states this value in its documentation.
pub(super) const KEYFRAME_RETRY_INTERVAL: Duration = Duration::from_secs(2);

/// Lets one keyframe request out per [`KEYFRAME_RETRY_INTERVAL`].
///
/// A request inside the interval is dropped rather than held for its end.
/// The decoder asks again for as long as it waits, so a request whose keyframe was lost is
/// repeated once the interval ends, while one the device has answered never goes out late.
#[derive(Debug, Default)]
pub(super) struct KeyframePacer {
    /// When the last request went out.
    last: Option<Instant>,
}

impl KeyframePacer {
    /// Returns whether a request may go out at `now`, and counts it as gone if so.
    pub(super) fn take(&mut self, now: Instant) -> bool {
        let allowed = self
            .last
            .is_none_or(|last| now.duration_since(last) >= KEYFRAME_RETRY_INTERVAL);
        if allowed {
            self.last = Some(now);
        }
        allowed
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use googletest::prelude::*;

    use super::{KEYFRAME_RETRY_INTERVAL, KeyframePacer};

    /// The first request goes out at once.
    #[test]
    fn a_first_request_goes_at_once() {
        let mut pacer = KeyframePacer::default();

        assert_that!(pacer.take(Instant::now()), eq(true));
    }

    /// The decoder's asks while the keyframe is on its way are dropped, so none goes out
    /// after the keyframe has arrived; an ask after the interval is a retry and goes out.
    #[test]
    fn asks_inside_the_interval_are_dropped() {
        let mut pacer = KeyframePacer::default();
        let start = Instant::now();
        assert_that!(pacer.take(start), eq(true));

        // Asks while the keyframe is on its way
        assert_that!(pacer.take(start + Duration::from_millis(300)), eq(false));
        let just_before = KEYFRAME_RETRY_INTERVAL.saturating_sub(Duration::from_millis(1));
        assert_that!(pacer.take(start + just_before), eq(false));

        // A retry once the interval has passed, which starts the next one
        let retry = start + KEYFRAME_RETRY_INTERVAL;
        assert_that!(pacer.take(retry), eq(true));
        assert_that!(pacer.take(retry + Duration::from_millis(300)), eq(false));
    }
}
