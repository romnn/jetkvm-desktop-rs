//! How long a picture takes through the network, although the two computers share no clock.
//!
//! OS Services stamps each video packet of a direct connection with its own clock as the packet leaves.
//! How long that is before the picture is here is the time on the way, give or take how far the clocks
//! are apart, which hardly changes.
//! So the picture that took least of late stands for a free way, half of the shortest round trip, and
//! each other took as much longer as its stamp says.
//! See [ADR 39](../../../../adr/0039-the-computer-says-how-long-it-encodes.md).

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use str0m::rtp::{Extension, ExtensionSerializer, ExtensionValues};

/// How long a measurement stands for the free way.
///
/// The clocks drift apart by up to about 1.5 ms in this time.
const WINDOW: Duration = Duration::from_secs(30);

/// The number of the extension in the offer, which none of str0m's own has.
pub(super) const SENT_AT_ID: u8 = 9;

/// Returns the extension with the clock of OS Services, which `PROTOCOL.md` there describes.
pub(super) fn sent_at() -> Extension {
    Extension::with_serializer("https://github.com/romnn/os-services#sent-at", SentAt)
}

/// What the clock said, in microseconds.
#[derive(Debug, Clone, Copy)]
struct Stamp(u64);

#[derive(Debug)]
struct SentAt;

impl ExtensionSerializer for SentAt {
    /// Writes nothing, as only OS Services sends it.
    fn write_to(&self, _: &mut [u8], _: &ExtensionValues) -> usize {
        0
    }

    fn parse_value(&self, buf: &[u8], values: &mut ExtensionValues) -> bool {
        let is_whole = buf.len() == 6;
        if is_whole {
            let micros = buf
                .iter()
                .fold(0, |micros, byte| (micros << 8) | u64::from(*byte));
            values.user_values.set(Stamp(micros));
        }
        is_whole
    }

    fn is_video(&self) -> bool {
        true
    }

    fn is_audio(&self) -> bool {
        false
    }
}

/// Returns what the clock said when the last packet of a picture left, in microseconds, if `values`
/// have it.
pub(super) fn left_at(values: &ExtensionValues) -> Option<u64> {
    values
        .user_values
        .get::<Stamp>()
        .map(|Stamp(micros)| *micros)
}

/// The least of the values of the last [`WINDOW`].
#[derive(Debug)]
struct Least<T> {
    /// Those that are the least from some moment on, the oldest and least first.
    values: VecDeque<(Instant, T)>,
}

impl<T: Copy + Ord> Least<T> {
    fn new() -> Self {
        Self {
            values: VecDeque::new(),
        }
    }

    /// Adds `value`, and returns the least as of `now`.
    fn with(&mut self, now: Instant, value: T) -> T {
        while self
            .values
            .pop_back_if(|(_, last)| *last >= value)
            .is_some()
        {}
        self.values.push_back((now, value));
        while self
            .values
            .pop_front_if(|(at, _)| now.saturating_duration_since(*at) > WINDOW)
            .is_some()
        {}
        self.values.front().map_or(value, |(_, least)| *least)
    }
}

/// The way through the network to one address.
#[derive(Debug)]
pub(super) struct Way {
    /// What the arrivals count from, as the stamps count from a moment of their own.
    start: Instant,
    /// From a stamp to the arrival, in microseconds, with the distance of the clocks in it.
    arrivals: Least<i128>,
    round_trips: Least<Duration>,
    /// The newest round trip, and the shortest of late.
    round_trip: Option<(Duration, Duration)>,
}

impl Way {
    pub(super) fn new() -> Self {
        Self {
            start: Instant::now(),
            arrivals: Least::new(),
            round_trips: Least::new(),
            round_trip: None,
        }
    }

    /// Takes a round trip measured by `now`.
    pub(super) fn measured(&mut self, now: Instant, round_trip: Duration) {
        self.round_trip = Some((round_trip, self.round_trips.with(now, round_trip)));
    }

    /// Returns how long the way takes at least, once a round trip is known.
    pub(super) fn free(&self) -> Option<Duration> {
        let (newest, least) = self.round_trip?;
        // Without a stamp, nothing but the round trip itself tells of a queue.
        let is_stamped = !self.arrivals.values.is_empty();
        Some(if is_stamped { least } else { newest } / 2)
    }

    /// Returns how much longer than [`Self::free`] a picture took that was whole here at `arrived`.
    ///
    /// It counts from when its last packet left, if that has the stamp `left_at`, and otherwise from
    /// when its first one did, which was read at `first_read`.
    pub(super) fn delay(
        &mut self,
        first_read: Instant,
        arrived: Instant,
        left_at: Option<u64>,
    ) -> Duration {
        let Some(stamp) = left_at else {
            return arrived.saturating_duration_since(first_read);
        };
        let since_start = arrived.saturating_duration_since(self.start).as_micros();
        let arrival = i128::try_from(since_start).unwrap_or(i128::MAX) - i128::from(stamp);
        let longer = arrival - self.arrivals.with(arrived, arrival);
        Duration::from_micros(u64::try_from(longer).unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use googletest::prelude::*;

    use super::*;

    const fn ms(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    /// Returns how long a picture took that is on the way for `took` from `after` on, with a clock there
    /// that is ahead, and as much faster as `drift`, in millionths.
    fn through(way: &mut Way, after: Duration, took: Duration, drift: u64) -> Option<Duration> {
        const AHEAD: u64 = 7_000_000_000;
        let micros = u64::try_from(after.as_micros()).unwrap_or_default();
        let stamp = AHEAD + micros + micros * drift / 1_000_000;
        let arrived = way.start + after + took;
        let delay = way.delay(arrived, arrived, Some(stamp));
        Some(way.free()? + delay)
    }

    /// A queue on the way shows in the very picture that waited in it, however far the clocks are apart,
    /// also while the round trip was measured without it.
    #[gtest]
    fn a_picture_that_waits_on_the_way_took_longer() {
        let mut way = Way::new();
        expect_that!(through(&mut way, ms(0), ms(5), 0), none());
        way.measured(way.start, ms(10));
        for (after, took) in [(100, 5), (200, 45), (300, 6), (400, 5)] {
            expect_that!(
                through(&mut way, ms(after), ms(took), 0),
                some(eq(ms(took)))
            );
        }
    }

    /// Clocks that drift apart make the way no more than a few ms longer, as an old picture stands for the
    /// free way no more.
    #[gtest]
    fn drifting_clocks_count_little() {
        let mut way = Way::new();
        way.measured(way.start, ms(10));
        for second in 0..600 {
            // A faster clock there makes each next picture seem quicker, a slower one slower.
            let took = through(&mut way, ms(second * 1000), ms(5), 100).unwrap_or_default();
            expect_that!(took, eq(ms(5)));
        }
        let mut way = Way::new();
        way.measured(way.start, ms(10));
        for second in 0..600_u64 {
            let after = ms(second * 1000);
            let late = Duration::from_micros(second * 100);
            let took = through(&mut way, after, ms(5) + late, 0).unwrap_or_default();
            expect_that!(took, le(ms(5) + Duration::from_micros(3_100)));
        }
    }

    /// Without a stamp, the newest round trip and the arrival of the packets have to do.
    #[gtest]
    fn a_picture_without_a_stamp_counts_from_its_first_packet() {
        let mut way = Way::new();
        way.measured(way.start, ms(4));
        way.measured(way.start, ms(20));
        let first = way.start + ms(50);
        expect_that!(way.delay(first, first + ms(3), None), eq(ms(3)));
        expect_that!(way.free(), some(eq(ms(10))));
    }
}
