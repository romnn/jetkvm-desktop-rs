//! Pacing of keyframe requests to the rate the firmware takes.

use std::time::{Duration, Instant};

/// The shortest interval between keyframe requests, the firmware's own cooldown between
/// the keyframes it asks its encoder for.
///
/// [`super::Session::request_keyframe`] states this value in its documentation.
pub(super) const KEYFRAME_REQUEST_INTERVAL: Duration = Duration::from_millis(300);

/// Paces keyframe requests to one per [`KEYFRAME_REQUEST_INTERVAL`].
///
/// A request that comes sooner waits and goes when the interval ends, merged with any
/// that come meanwhile, so the limit delays a request but never drops it.
#[derive(Debug, Default)]
pub(super) struct KeyframePacer {
    /// When the last request went out.
    last: Option<Instant>,
    /// Whether a request waits to go out.
    waiting: bool,
}

impl KeyframePacer {
    /// Notes that a keyframe is wanted.
    pub(super) fn ask(&mut self) {
        self.waiting = true;
    }

    /// Returns whether a waiting request may go out at `now`, and counts it as gone if so.
    pub(super) fn take(&mut self, now: Instant) -> bool {
        let allowed = self
            .last
            .is_none_or(|last| now.duration_since(last) >= KEYFRAME_REQUEST_INTERVAL);
        if !self.waiting || !allowed {
            return false;
        }
        self.waiting = false;
        self.last = Some(now);
        true
    }

    /// When the waiting request may go out, if one waits for the interval to end.
    pub(super) fn due(&self) -> Option<Instant> {
        if self.waiting {
            self.last.map(|last| last + KEYFRAME_REQUEST_INTERVAL)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use googletest::prelude::*;

    use super::{KEYFRAME_REQUEST_INTERVAL, KeyframePacer};

    /// The first request goes out at once, and nothing waits after it.
    #[test]
    fn a_first_request_goes_at_once() {
        let mut pacer = KeyframePacer::default();
        let now = Instant::now();

        pacer.ask();

        assert_that!(pacer.take(now), eq(true));
        assert_that!(pacer.due(), none());
    }

    /// A request inside the interval waits for it to end instead of being dropped, and the
    /// requests that come meanwhile go out as that one.
    #[test]
    fn a_request_inside_the_interval_goes_when_it_ends() {
        let mut pacer = KeyframePacer::default();
        let start = Instant::now();
        pacer.ask();
        assert_that!(pacer.take(start), eq(true));

        // Two requests inside the interval
        let soon = start + Duration::from_millis(100);
        pacer.ask();
        assert_that!(pacer.take(soon), eq(false));
        pacer.ask();
        assert_that!(pacer.take(soon + Duration::from_millis(50)), eq(false));

        // They wait for the end of the interval, then go out once.
        let end = start + KEYFRAME_REQUEST_INTERVAL;
        assert_that!(pacer.due(), some(eq(end)));
        assert_that!(pacer.take(end), eq(true));
        assert_that!(pacer.take(end + KEYFRAME_REQUEST_INTERVAL), eq(false));
        assert_that!(pacer.due(), none());
    }

    /// Without a request, the pacer sends nothing and wakes nobody.
    #[test]
    fn nothing_goes_without_a_request() {
        let mut pacer = KeyframePacer::default();

        assert_that!(pacer.take(Instant::now()), eq(false));
        assert_that!(pacer.due(), none());
    }
}
