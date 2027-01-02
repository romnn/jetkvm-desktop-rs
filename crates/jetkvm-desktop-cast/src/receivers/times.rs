//! The times of the pictures and the sound of a stream, as tvpipe takes them.
//!
//! tvpipe takes them for a steady clock, and what strays from it can delay all that follows for
//! good:
//!
//! - After anything more than 100 ms late, it plays everything later by as much.
//!   It looks behind its queues, and behind its encoder for Google Cast, which holds the sound for
//!   up to 63 ms.
//! - Sound no more than 50 ms off the end of the sound before follows on that, whatever its time.
//!   Any other begins anew at its time, and where that is earlier, a TV that only keeps to the
//!   order of the samples plays all later sound late.

use std::time::{Duration, Instant};

use jetkvm_desktop_cast_calibration::SoundLag;

/// How long before it is handed over a picture may have arrived, for its time to be that.
const LATE_PICTURE: Duration = Duration::from_millis(50);

/// How far the sound may fall behind the time it is handed over before it begins anew.
const SOUND_LAG: Duration = Duration::from_millis(20);

/// The least that tvpipe takes for a new beginning of the sound, which is also how late sound may
/// play.
const SOUND_STEP: Duration = Duration::from_millis(51);

/// The times of one stream, counted from its start.
#[derive(Debug)]
pub(super) struct Times {
    started: Instant,
    /// How far the TV puts its sound behind its picture, which the times make up for.
    sound_lag: SoundLag,
    /// Whether there was a picture yet.
    begun: bool,
    /// Where the sound handed over last ends.
    sound_end: Option<Duration>,
}

impl Times {
    pub(super) fn new(started: Instant, sound_lag: SoundLag) -> Self {
        Self {
            started,
            sound_lag,
            begun: false,
            sound_end: None,
        }
    }

    /// Returns the time of a picture that arrived at `received` and is handed over `now`.
    pub(super) fn picture(&mut self, received: Instant, now: Instant) -> Duration {
        let latest = self.since_start(now).saturating_sub(LATE_PICTURE);
        let time = self.since_start(received).max(latest);
        // tvpipe's clock begins with the first picture, so with a later time for that one it would take
        // all the sound for late.
        if std::mem::replace(&mut self.begun, true) {
            time + self.sound_lag.of_picture()
        } else {
            time
        }
    }

    /// Returns the time of sound of this `length` that is handed over `now`, or `None` when it is
    /// to be left out, as it would play too late.
    pub(super) fn sound(&mut self, length: Duration, now: Instant) -> Option<Duration> {
        let now = self.since_start(now);
        let time = match self.sound_end {
            Some(end) if end > now + SOUND_STEP => return None,
            Some(end) if end + SOUND_LAG >= now => end,
            Some(end) => now.max(end + SOUND_STEP),
            None => now,
        };
        self.sound_end = Some(time + length);
        Some(time + self.sound_lag.of_sound())
    }

    fn since_start(&self, time: Instant) -> Duration {
        time.saturating_duration_since(self.started)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    const fn ms(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    const PACKET: Duration = ms(10);

    /// Sound that was handed over.
    #[derive(Debug)]
    struct Played {
        now: Duration,
        time: Duration,
    }

    /// Hands over `packets` of sound, the one with each number at the time that `handed_over`
    /// says, and returns what was not left out.
    fn play(packets: u32, handed_over: impl Fn(u32) -> Duration) -> Vec<Played> {
        let started = Instant::now();
        let mut times = Times::new(started, SoundLag::default());
        let played = (0..packets).filter_map(|number| {
            let now = handed_over(number);
            let time = times.sound(PACKET, started + now)?;
            Some(Played { now, time })
        });
        played.collect()
    }

    /// What tvpipe needs of the sound: it never goes back, and where it does not follow on the
    /// sound before, it is far enough off for tvpipe to begin anew as well.
    #[track_caller]
    fn assert_steady(played: &[Played]) {
        for (before, after) in played.iter().zip(played.iter().skip(1)) {
            let end = before.time + PACKET;
            assert_that!(
                after.time,
                any![eq(end), ge(end + SOUND_STEP)],
                "{before:?}, {after:?}"
            );
        }
        for Played { now, time } in played {
            assert_that!(*time + SOUND_LAG, ge(*now));
            assert_that!(*time, le(*now + SOUND_STEP));
        }
    }

    /// Half a second of sound that arrives all at once plays only as far as it is still in time,
    /// so what comes after it is late by no more than that.
    #[test]
    fn a_hiccup_hardly_delays_the_sound_after_it() {
        let hiccup = ms(1000)..ms(1500);
        let played = play(300, |number| {
            let now = PACKET * number;
            if hiccup.contains(&now) {
                hiccup.end
            } else {
                now
            }
        });
        assert_steady(&played);
        // Of the 51 packets at the hiccup's end, those up to 50 ms late play, and so do all others.
        let of_hiccup = played.iter().filter(|sound| sound.now == hiccup.end);
        assert_that!(of_hiccup.count(), eq(6));
        assert_that!(played, len(eq(300 - 51 + 6)));
        let last = played.last().map(|sound| sound.time);
        assert_that!(last, some(eq(PACKET * 299 + ms(50))));
    }

    /// Sound that comes a little unevenly plays without a gap, and all of it.
    #[test]
    fn sound_evens_out_the_network() {
        // Of every seven packets, two come only with the one after them.
        let played = play(300, |number| match number % 7 {
            3 => PACKET * (number + 2),
            4 => PACKET * (number + 1),
            _ => PACKET * number,
        });
        assert_steady(&played);
        assert_that!(played, len(eq(300)));
        let last = played.last().map(|sound| sound.time);
        assert_that!(last, some(eq(PACKET * 299)));
    }

    /// The other computer's clock runs a little faster or slower, which adds up over an hour and
    /// costs a moment of sound now and then.
    #[test]
    fn another_clock_never_adds_up() {
        let hour = 360_000;
        let faster = play(hour, |number| Duration::from_micros(9_999) * number);
        assert_steady(&faster);
        let slower = play(hour, |number| Duration::from_micros(10_001) * number);
        assert_steady(&slower);
        // A ten-thousandth of an hour is 360 ms.
        assert_that!(usize::try_from(hour), ok(le(faster.len() + 36)));
        assert_that!(slower, len(eq(360_000)));
    }

    /// A picture held back behind a lost packet is shown late, but never so late that tvpipe would
    /// delay everything after it.
    #[test]
    fn a_picture_is_never_far_in_the_past() {
        let arrived_before = Instant::now();
        let started = arrived_before + ms(5);
        let mut times = Times::new(started, SoundLag::default());
        // One that arrived before the stream began.
        let early = times.picture(arrived_before, started + ms(10));
        assert_that!(early, eq(ms(0)));
        let mut at = |received, now| times.picture(started + received, started + now);
        assert_that!(at(ms(1000), ms(1030)), eq(ms(1000)));
        assert_that!(at(ms(1000), ms(1500)), eq(ms(1450)));
    }

    /// A TV that puts its sound behind its picture gets the picture later by as much, apart from the
    /// first one, and a TV that puts it before gets the sound later.
    #[test]
    fn the_times_make_up_for_what_the_tv_does() -> googletest::Result<()> {
        for (lag, picture, sound) in [(370, ms(370), ms(0)), (-40, ms(0), ms(40))] {
            let started = Instant::now();
            let mut times = Times::new(started, SoundLag::from_millis(lag)?);
            assert_that!(times.picture(started, started), eq(ms(0)));
            for at in [ms(10), ms(20)] {
                let now = started + at;
                assert_that!(times.picture(now, now), eq(at + picture));
                assert_that!(times.sound(PACKET, now), some(eq(at + sound)));
            }
        }
        Ok(())
    }
}
