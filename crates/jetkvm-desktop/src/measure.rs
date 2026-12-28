//! What the window measures of a session, once with every report of the session's statistics.

use std::time::{Duration, Instant};

use cpu_time::ProcessTime;
use jetkvm_desktop_client::session::{Statistics, VideoStatistics};

/// How long a frame took on its way, from the first packet of its access unit.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// Before it, from the target's screen to the target sending the picture, where that is known.
    pub encode: Option<Duration>,
    /// To its access unit being complete.
    pub complete: Duration,
    /// To the decoder handing the picture out, complete on the GPU.
    pub handed_out: Duration,
    /// To the renderer submitting the frame for presentation, which excludes scanout.
    pub submitted: Duration,
}

/// The frames the current session showed, and how long they took.
#[derive(Debug, Clone, Copy, Default)]
pub struct Shown {
    /// Frames whose picture the renderer installed and presented.
    pub frames: u64,
    /// The frames whose picture could be matched to its access unit, and the sum of their
    /// times.
    timed: u32,
    complete: Duration,
    submitted: Duration,
    /// Those of them whose time to encode is known, and the sum of these times.
    encode_timed: u32,
    encode: Duration,
    /// The newest frame's timing, unless its picture could not be matched.
    pub newest: Option<Timing>,
}

impl Shown {
    pub fn record(&mut self, timing: Option<Timing>) {
        self.frames += 1;
        self.newest = timing;
        if let Some(timing) = timing {
            self.timed += 1;
            self.complete += timing.complete;
            self.submitted += timing.submitted;
            if let Some(encode) = timing.encode {
                self.encode_timed += 1;
                self.encode += encode;
            }
        }
    }
}

/// The counts the window keeps itself, as of one measurement.
#[derive(Debug, Clone, Copy, Default)]
pub struct Counts {
    pub shown: Shown,
    /// Pictures a newer one replaced before the renderer took them.
    pub replaced: u64,
    /// Access units the decoder thread took that gave no picture to show.
    pub skipped: u64,
    /// Pictures the hardware decoded.
    pub decoded: u64,
}

/// One measurement of the current session.
#[derive(Debug, Clone, Copy)]
pub struct Measurement {
    pub taken: Instant,
    pub statistics: Statistics,
    pub counts: Counts,
    pub rates: Rates,
    /// The average over the frames shown since the measurement before, if there were any.
    pub latency: Option<Latency>,
    /// The share of the computer's processor time this process took since then, from 0 to 1.
    pub cpu: Option<f64>,
}

/// Where the frames of one measurement spent their time in the target and in this client, on average.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Latency {
    /// From the target's screen to the target sending a frame, where that is known of every one.
    pub encode: Option<Duration>,
    /// From the first packet of a frame to the last one it needed.
    pub arrival: Duration,
    /// From there to the submission for presentation: queueing, decoding and drawing.
    pub display: Duration,
}

/// Events per second between two measurements, each over the time between the moments its
/// counts were taken.
#[derive(Debug, Clone, Copy, Default)]
pub struct Rates {
    pub received: Option<f64>,
    pub decoded: Option<f64>,
    pub shown: Option<f64>,
    pub dropped: Option<f64>,
    pub replaced: Option<f64>,
    pub skipped: Option<f64>,
    pub bits: Option<f64>,
    pub nacks_sent: Option<f64>,
    pub plis_sent: Option<f64>,
}

/// Measures the current session: it keeps the counts of the measurement before, from which
/// the next one computes its rates.
#[derive(Debug, Default)]
pub struct Meter {
    before: Option<Baseline>,
}

/// The counts as of one measurement.
#[derive(Debug, Clone, Copy)]
struct Baseline {
    statistics: Statistics,
    /// When the window took it, the clock of the counts it keeps itself.
    taken: Instant,
    counts: Counts,
    processor: Option<ProcessTime>,
}

impl Meter {
    /// Measures the session as of its new `statistics` and the window's `counts`.
    pub fn measure(&mut self, statistics: Statistics, counts: Counts) -> Measurement {
        let current = Baseline {
            statistics,
            taken: Instant::now(),
            counts,
            processor: ProcessTime::try_now().ok(),
        };
        let before = self.before.replace(current);
        Measurement {
            taken: current.taken,
            statistics,
            counts,
            rates: before.map_or_else(Rates::default, |before| Rates::between(&before, &current)),
            // A session starts with no frames, so its first measurement has a latency already.
            latency: Latency::between(
                &before.map_or_else(Counts::default, |before| before.counts),
                &counts,
            ),
            cpu: before.and_then(|before| cpu_between(&before, &current)),
        }
    }
}

impl Latency {
    fn between(before: &Counts, now: &Counts) -> Option<Self> {
        let (before, now) = (&before.shown, &now.shown);
        let frames = now.timed.saturating_sub(before.timed);
        let average =
            |before: Duration, now: Duration| now.saturating_sub(before).checked_div(frames);
        let arrival = average(before.complete, now.complete)?;
        let encode_timed = now.encode_timed.saturating_sub(before.encode_timed);
        let encode = average(before.encode, now.encode);
        Some(Self {
            // The average of some of the frames would pass for that of all.
            encode: encode.filter(|_| encode_timed == frames),
            arrival,
            display: average(before.submitted, now.submitted)?.saturating_sub(arrival),
        })
    }
}

fn cpu_between(before: &Baseline, now: &Baseline) -> Option<f64> {
    let busy = now.processor?.duration_since(before.processor?);
    let elapsed = now.taken.saturating_duration_since(before.taken);
    let processors = u32::try_from(std::thread::available_parallelism().ok()?.get()).ok()?;
    (!elapsed.is_zero()).then(|| busy.as_secs_f64() / elapsed.as_secs_f64() / f64::from(processors))
}

impl Rates {
    fn between(before: &Baseline, now: &Baseline) -> Self {
        let local = now.taken.saturating_duration_since(before.taken);
        let video = before.statistics.video.zip(now.statistics.video);
        // The session's counts change by str0m's clock, between its two reports.
        let video_rate = |count: fn(&VideoStatistics) -> u64| {
            video.and_then(|(before, now)| {
                per_second(
                    count(&now).saturating_sub(count(&before)),
                    now.at.saturating_duration_since(before.at),
                )
            })
        };
        let local_rate = |count: fn(&Counts) -> u64| {
            per_second(
                count(&now.counts).saturating_sub(count(&before.counts)),
                local,
            )
        };
        Self {
            received: video_rate(|video| video.received),
            decoded: local_rate(|counts| counts.decoded),
            shown: local_rate(|counts| counts.shown.frames),
            dropped: video_rate(|video| video.dropped),
            replaced: local_rate(|counts| counts.replaced),
            skipped: local_rate(|counts| counts.skipped),
            bits: video_rate(|video| video.bytes).map(|bytes| bytes * 8.0),
            nacks_sent: video_rate(|video| video.nacks_sent),
            plis_sent: video_rate(|video| video.plis_sent),
        }
    }
}

/// Returns `count` events over `elapsed` as a rate per second, or `None` over no time.
fn per_second(count: u64, elapsed: Duration) -> Option<f64> {
    #[expect(
        clippy::cast_precision_loss,
        reason = "counts between two measurements are far below f64's exact integer range"
    )]
    let count = count as f64;
    (!elapsed.is_zero()).then_some(count / elapsed.as_secs_f64())
}

pub fn milliseconds(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    fn video(at: Instant, received: u64, bytes: u64) -> VideoStatistics {
        VideoStatistics {
            at,
            bytes,
            received,
            dropped: 0,
            nacks_sent: 0,
            plis_sent: 0,
            receiver_report: None,
        }
    }

    fn baseline(statistics: Statistics, taken: Instant, counts: Counts) -> Baseline {
        Baseline {
            statistics,
            taken,
            counts,
            processor: None,
        }
    }

    fn shown(frames: u64) -> Shown {
        Shown {
            frames,
            ..Shown::default()
        }
    }

    /// Rates divide each count by the time between the moments it was taken: the session's
    /// counts by str0m's clock, the window's by the moments it took the measurements.
    #[test]
    fn rates_divide_by_their_own_clock() {
        let start = Instant::now();
        let before = baseline(
            Statistics {
                ice_round_trip: None,
                network_hint: None,
                video: Some(video(start, 100, 1_000_000)),
            },
            start,
            Counts {
                shown: shown(10),
                replaced: 0,
                skipped: 0,
                decoded: 50,
            },
        );
        // str0m reported two seconds later, but the window came to it only after four.
        let now = baseline(
            Statistics {
                ice_round_trip: None,
                network_hint: None,
                video: Some(video(start + Duration::from_secs(2), 220, 3_000_000)),
            },
            start + Duration::from_secs(4),
            Counts {
                shown: shown(30),
                replaced: 4,
                skipped: 8,
                decoded: 90,
            },
        );
        let rates = Rates::between(&before, &now);
        assert_that!(rates.received, some(eq(60.0)));
        assert_that!(rates.bits, some(eq(8_000_000.0)));
        assert_that!(rates.shown, some(eq(5.0)));
        assert_that!(rates.replaced, some(eq(1.0)));
        assert_that!(rates.skipped, some(eq(2.0)));
        assert_that!(rates.decoded, some(eq(10.0)));
    }

    /// The session's rates need a video report on both sides; the window's do not.
    #[test]
    fn video_rates_need_two_video_reports() {
        let start = Instant::now();
        let peer_only = Statistics {
            ice_round_trip: Some(Duration::from_millis(2)),
            network_hint: None,
            video: None,
        };
        let before = baseline(peer_only, start, Counts::default());
        let now = baseline(
            Statistics {
                video: Some(video(start, 60, 0)),
                ..peer_only
            },
            start + Duration::from_secs(1),
            Counts {
                shown: shown(60),
                ..Counts::default()
            },
        );
        let rates = Rates::between(&before, &now);
        assert_that!(rates.received, none());
        assert_that!(rates.shown, some(eq(60.0)));
    }

    /// The latency averages the frames since the measurement before, leaves out those whose
    /// access unit is unknown, and is unknown itself when none was shown.
    #[test]
    fn latency_averages_the_frames_in_between() {
        let timing = |encode: Option<u64>, complete, submitted| {
            Some(Timing {
                encode: encode.map(Duration::from_millis),
                complete: Duration::from_millis(complete),
                handed_out: Duration::from_millis(submitted),
                submitted: Duration::from_millis(submitted),
            })
        };
        let mut shown = Shown::default();
        shown.record(timing(Some(300), 500, 900));
        let before = Counts {
            shown,
            ..Counts::default()
        };
        assert_that!(Latency::between(&before, &before), none());
        shown.record(timing(Some(6), 2, 10));
        shown.record(None);
        shown.record(timing(Some(8), 4, 16));
        let now = Counts {
            shown,
            ..Counts::default()
        };
        assert_that!(
            Latency::between(&before, &now),
            some(eq(Latency {
                encode: Some(Duration::from_millis(7)),
                arrival: Duration::from_millis(3),
                display: Duration::from_millis(10),
            }))
        );

        // The picture comes from elsewhere from the second frame on, where nobody says how long
        // encoding takes
        shown.record(timing(Some(6), 3, 12));
        shown.record(timing(None, 5, 16));
        let later = Counts {
            shown,
            ..Counts::default()
        };
        assert_that!(
            Latency::between(&now, &later),
            some(eq(Latency {
                encode: None,
                arrival: Duration::from_millis(4),
                display: Duration::from_millis(10),
            }))
        );
    }
}
