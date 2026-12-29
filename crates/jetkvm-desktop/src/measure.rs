//! What the window measures of the pictures of one source, once with every report of the session's
//! statistics.

use std::time::{Duration, Instant};

use cpu_time::ProcessTime;
use jetkvm_desktop_client::session::{FrameStats, Statistics, SubmittedFrames, VideoStatistics};
use jetkvm_desktop_client::state::VideoState;

/// How long a frame took on its way, from the first packet of its access unit.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// When that packet was read, which says whether the frame is of what a [`Meter`] measures.
    pub received: Instant,
    /// The wrapping RTP timestamp of the submitted picture.
    pub rtp_time: u32,
    /// Before it, from the target's screen to the target sending the picture, where that is known.
    pub encode: Option<Duration>,
    /// To its access unit being complete.
    pub complete: Duration,
    /// To the decoder handing the picture out, complete on the GPU.
    pub handed_out: Duration,
    /// To the renderer submitting the frame for presentation, which excludes scanout.
    pub submitted: Duration,
}

impl Timing {
    fn work(self) -> Duration {
        self.submitted.saturating_sub(self.complete)
    }
}

const REPORT_INTERVAL: Duration = Duration::from_millis(100);

/// Collects observations for the direct sender independently of the displayed metrics.
#[derive(Default)]
pub struct FrameReports {
    interval: Option<ReportInterval>,
}

struct ReportInterval {
    hz: u32,
    due: Instant,
    pictures: Option<Submissions>,
}

struct Submissions {
    first_rtp: u32,
    last_rtp: u32,
    frames: u32,
    work: Duration,
}

impl FrameReports {
    pub fn due(&self) -> Option<Instant> {
        self.interval.as_ref().map(|interval| interval.due)
    }

    /// Discards evidence of a capture that ended and makes its withdrawal due.
    pub fn end_capture(&mut self, now: Instant) {
        if let Some(interval) = &mut self.interval {
            interval.pictures = None;
            interval.due = now;
        }
    }

    pub fn record(&mut self, timing: Timing) {
        if let Some(interval) = self.interval.as_mut().filter(|interval| interval.hz > 60) {
            let pictures = interval.pictures.get_or_insert(Submissions {
                first_rtp: timing.rtp_time,
                last_rtp: timing.rtp_time,
                frames: 0,
                work: Duration::ZERO,
            });
            pictures.last_rtp = timing.rtp_time;
            pictures.frames += 1;
            pictures.work += timing.work();
        }
    }

    /// Reports at the end of an interval or as soon as either display stops supporting it.
    pub fn sample(
        &mut self,
        now: Instant,
        source_fast: bool,
        hz: u32,
        misses: u64,
    ) -> Option<FrameStats> {
        let before = self.interval.as_ref().map(|interval| interval.hz);
        let current = source_fast.then_some(hz);
        let changed = before != current;
        if !changed && self.due().is_none_or(|due| now < due) {
            return None;
        }
        let previous = self.interval.take();
        self.interval = current.map(|hz| ReportInterval {
            hz,
            due: now + REPORT_INTERVAL,
            pictures: None,
        });
        if ![before, current].into_iter().flatten().any(|hz| hz > 60) {
            return None;
        }
        let submitted = previous
            .filter(|_| !changed)
            .and_then(|interval| interval.pictures)
            .map(|pictures| SubmittedFrames {
                first_rtp: pictures.first_rtp,
                last_rtp: pictures.last_rtp,
                frames: pictures.frames,
                work_us: u64::try_from(pictures.work.as_micros()).unwrap_or(u64::MAX),
            });
        Some(FrameStats {
            hz,
            submitted,
            misses,
        })
    }
}

/// The counts the window keeps itself, as of one measurement.
#[derive(Debug, Clone, Copy, Default)]
pub struct Counts {
    /// Frames whose picture the renderer installed and presented.
    pub shown: u64,
    /// Pictures a newer one replaced before the renderer took them.
    pub replaced: u64,
    /// Access units the decoder thread took that gave no picture to show.
    pub skipped: u64,
    /// Pictures the hardware decoded.
    pub decoded: u64,
}

/// One measurement of what a [`Meter`] measures.
#[derive(Debug, Clone, Copy)]
pub struct Measurement {
    pub taken: Instant,
    pub statistics: Statistics,
    pub rates: Rates,
    /// How long the frames shown since the measurement before took, or the last ones before them
    /// while a still screen sends none.
    pub latency: Option<Latency>,
    /// The timing of the newest frame that it counted.
    pub newest: Option<Timing>,
    /// The share of the computer's processor time this process took since then, from 0 to 1.
    pub cpu: Option<f64>,
}

/// Where a set of frames spent their time on average, in ms.
///
/// Its parts are of the same frames, so they add up to the latency of these.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Latency {
    /// From the target's screen to the target sending a frame, if each of the frames says so.
    pub encode: Option<f64>,
    /// From there to the whole frame being here: half a round trip, as no clock that both sides
    /// share says how long exactly, and the time from its first packet to the last one it needed.
    pub network: f64,
    /// From there to the submission for presentation: queueing, decoding and drawing.
    pub decode: f64,
}

/// A part of the latency, in the order a frame goes through them; they add up to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, strum::VariantArray)]
pub enum Part {
    Encode,
    Network,
    Decode,
}

impl Part {
    pub fn name(self) -> &'static str {
        match self {
            Self::Encode => "Encode",
            Self::Network => "Network",
            Self::Decode => "Decode",
        }
    }
}

impl Latency {
    /// Returns the average latency, or `None` without any measurements.
    ///
    /// Only parts known for every measurement contribute to the average.
    pub fn average(mut latencies: impl Iterator<Item = Self>) -> Option<Self> {
        let mut total = latencies.next()?;
        let mut count = 1.0;
        for latency in latencies {
            total.encode = total
                .encode
                .zip(latency.encode)
                .map(|(sum, time)| sum + time);
            total.network += latency.network;
            total.decode += latency.decode;
            count += 1.0;
        }
        Some(Self {
            encode: total.encode.map(|sum| sum / count),
            network: total.network / count,
            decode: total.decode / count,
        })
    }

    /// Returns how long this `part` took, if that is known.
    pub fn of(&self, part: Part) -> Option<f64> {
        match part {
            Part::Encode => self.encode,
            Part::Network => Some(self.network),
            Part::Decode => Some(self.decode),
        }
    }

    /// Returns the parts that are known, added up.
    pub fn sum(&self) -> f64 {
        self.encode.unwrap_or_default() + self.network + self.decode
    }
}

/// What a set of frames took, added up.
#[derive(Debug, Clone, Copy)]
struct Sum {
    frames: u32,
    /// The times to encode, unless a frame did not say its own.
    encode: Option<Duration>,
    /// The times from the first packet to the last.
    arrival: Duration,
    /// The times from there to the submission.
    display: Duration,
}

impl Sum {
    /// Returns `sum` with one more frame.
    fn with(sum: Option<Self>, timing: &Timing) -> Self {
        let sum = sum.unwrap_or(Self {
            frames: 0,
            encode: Some(Duration::ZERO),
            arrival: Duration::ZERO,
            display: Duration::ZERO,
        });
        let encode = sum.encode.zip(timing.encode);
        Self {
            frames: sum.frames + 1,
            encode: encode.map(|(sum, encode)| sum + encode),
            arrival: sum.arrival + timing.complete,
            display: sum.display + timing.work(),
        }
    }

    /// Returns the averages, with half of `round_trip` as the way to here.
    fn latency(&self, round_trip: Duration) -> Option<Latency> {
        let average = |sum: Duration| sum.checked_div(self.frames).map(milliseconds);
        Some(Latency {
            encode: self.encode.and_then(average),
            network: milliseconds(round_trip) / 2.0 + average(self.arrival)?,
            decode: average(self.display)?,
        })
    }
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

/// Measures the pictures that come from one source, in one session and without a pause.
///
/// All that is known of them is in here.
/// So a new one, which takes its place when the session ends or [`ends`] says that other
/// pictures follow, knows nothing of them.
#[derive(Debug)]
pub struct Meter {
    /// When the window learned of these pictures.
    began: Instant,
    /// The frames shown since the measurement before.
    shown: Option<Sum>,
    /// Those of the last measurement that had any.
    last: Option<Sum>,
    newest: Option<Timing>,
    /// The counts of the measurement before, from which the next one computes its rates.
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
    /// Returns one for the pictures whose first packet is read from `now` on.
    pub fn begin(now: Instant) -> Self {
        Self {
            began: now,
            shown: None,
            last: None,
            newest: None,
            before: None,
        }
    }

    /// Counts a frame that was shown, unless its first packet was read before these pictures began.
    ///
    /// Such a one is of the pictures before, and was still on its way to the screen.
    pub fn record(&mut self, timing: Timing) -> bool {
        if timing.received < self.began {
            return false;
        }
        self.shown = Some(Sum::with(self.shown, &timing));
        self.newest = Some(timing);
        true
    }

    /// Measures as of the session's new `statistics` and the window's `counts`.
    pub fn measure(&mut self, statistics: Statistics, counts: Counts) -> Measurement {
        let current = Baseline {
            statistics,
            taken: Instant::now(),
            counts,
            processor: ProcessTime::try_now().ok(),
        };
        let before = self.before.replace(current);
        self.last = self.shown.take().or(self.last);
        let latency = self.last.zip(statistics.ice_round_trip);
        Measurement {
            taken: current.taken,
            statistics,
            rates: before.map_or_else(Rates::default, |before| Rates::between(&before, &current)),
            latency: latency.and_then(|(sum, round_trip)| sum.latency(round_trip)),
            newest: self.newest,
            cpu: before.and_then(|before| cpu_between(&before, &current)),
        }
    }
}

/// Returns whether the picture stops or changes source or display.
///
/// Measurements reset at the end of the old stream.
/// The first new picture may arrive before its announcement and be the only one on a still screen.
pub fn ends(video: &VideoState, next: &VideoState) -> bool {
    fn display(video: &VideoState) -> Option<&str> {
        let shown = video.guest_displays.iter().find(|display| display.shown);
        shown.map(|display| display.id.as_str())
    }
    let is_another = display(video)
        .zip(display(next))
        .is_some_and(|(before, now)| before != now);
    video.ready && (!next.ready || next.source != video.source || is_another)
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
            shown: local_rate(|counts| counts.shown),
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

    /// Rates divide each count by the time between the moments it was taken: the session's
    /// counts by str0m's clock, the window's by the moments it took the measurements.
    #[test]
    fn rates_divide_by_their_own_clock() {
        let start = Instant::now();
        let before = baseline(
            Statistics {
                remote: None,
                ice_round_trip: None,
                network_hint: None,
                video: Some(video(start, 100, 1_000_000)),
            },
            start,
            Counts {
                shown: 10,
                replaced: 0,
                skipped: 0,
                decoded: 50,
            },
        );
        // str0m reported two seconds later, but the window came to it only after four.
        let now = baseline(
            Statistics {
                remote: None,
                ice_round_trip: None,
                network_hint: None,
                video: Some(video(start + Duration::from_secs(2), 220, 3_000_000)),
            },
            start + Duration::from_secs(4),
            Counts {
                shown: 30,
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
            remote: None,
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
                shown: 60,
                ..Counts::default()
            },
        );
        let rates = Rates::between(&before, &now);
        assert_that!(rates.received, none());
        assert_that!(rates.shown, some(eq(60.0)));
    }

    const STATISTICS: Statistics = Statistics {
        remote: None,
        ice_round_trip: Some(Duration::from_millis(2)),
        network_hint: None,
        video: None,
    };

    /// A frame whose first packet was read at `received`, with its times in ms.
    fn frame(received: Instant, encode: Option<u64>, complete: u64, submitted: u64) -> Timing {
        Timing {
            received,
            rtp_time: 0,
            encode: encode.map(Duration::from_millis),
            complete: Duration::from_millis(complete),
            handed_out: Duration::from_millis(submitted),
            submitted: Duration::from_millis(submitted),
        }
    }

    fn latency(meter: &mut Meter) -> Option<Latency> {
        meter.measure(STATISTICS, Counts::default()).latency
    }

    /// Reports each interval of new submissions, including across RTP wrap.
    #[gtest]
    fn frame_reports_sample_submissions_and_withdraw_when_idle() {
        let start = Instant::now();
        let mut reports = FrameReports::default();
        assert_that!(reports.sample(start, true, 60, 0), none());
        assert_that!(
            reports.sample(start, true, 120, 0),
            some(eq(FrameStats {
                hz: 120,
                ..FrameStats::default()
            }))
        );
        reports.record(Timing {
            rtp_time: u32::MAX,
            ..frame(start, None, 2, 5)
        });
        reports.record(Timing {
            rtp_time: 749,
            ..frame(start, None, 3, 10)
        });
        let due = start + Duration::from_millis(100);
        assert_that!(
            reports.sample(start + Duration::from_millis(99), true, 120, 2),
            none()
        );
        assert_that!(
            reports.sample(due, true, 120, 2),
            some(eq(FrameStats {
                hz: 120,
                submitted: Some(SubmittedFrames {
                    first_rtp: u32::MAX,
                    last_rtp: 749,
                    frames: 2,
                    work_us: 10_000,
                }),
                misses: 2,
            }))
        );
        assert_that!(
            reports.sample(due + REPORT_INTERVAL, true, 120, 2),
            some(eq(FrameStats {
                hz: 120,
                submitted: None,
                misses: 2,
            }))
        );
    }

    /// A monitor change or the end of a capture discards the old submissions immediately.
    #[gtest]
    fn frame_reports_withdraw_between_displays_and_captures() {
        let now = Instant::now();
        let mut reports = FrameReports::default();
        let _ = reports.sample(now, true, 144, 0);
        reports.record(frame(now, None, 2, 10));
        assert_that!(
            reports.sample(now, true, 120, 1),
            some(eq(FrameStats {
                hz: 120,
                submitted: None,
                misses: 1,
            }))
        );
        reports.record(frame(now, None, 2, 10));
        reports.end_capture(now);
        assert_that!(
            reports.sample(now, true, 120, 2),
            some(eq(FrameStats {
                hz: 120,
                submitted: None,
                misses: 2,
            }))
        );
        reports.record(frame(now, None, 2, 10));
        assert_that!(
            reports.sample(now, true, 0, 3),
            some(eq(FrameStats {
                hz: 0,
                submitted: None,
                misses: 3,
            }))
        );
        assert_that!(reports.sample(now, false, 120, 3), none());
        assert_that!(reports.due(), none());
    }

    /// The parts of a latency are averages over the same frames, those since the measurement
    /// before, and the time to encode is unknown as soon as one of them does not say it.
    #[gtest]
    fn the_parts_of_a_latency_are_of_the_same_frames() {
        let start = Instant::now();
        let mut meter = Meter::begin(start);
        expect_that!(latency(&mut meter), none());
        meter.record(frame(start, Some(6), 2, 10));
        meter.record(frame(start, Some(8), 4, 16));
        let all = Latency {
            encode: Some(7.0),
            network: 4.0,
            decode: 10.0,
        };
        expect_that!(latency(&mut meter), some(eq(all)));
        expect_that!(all.sum(), eq(21.0));

        meter.record(frame(start, Some(6), 3, 12));
        meter.record(frame(start, None, 5, 16));
        let without_encode = Latency {
            encode: None,
            network: 5.0,
            decode: 10.0,
        };
        expect_that!(latency(&mut meter), some(eq(without_encode)));
        expect_that!(without_encode.sum(), eq(15.0));
        // A still screen sends no frame, and the last ones stand.
        expect_that!(latency(&mut meter), some(eq(without_encode)));
    }

    /// A frame of the source before, which waited for the decoder or the renderer when the source
    /// changed, is shown after that and counts for nothing.
    #[gtest]
    fn a_frame_of_the_source_before_counts_for_nothing() {
        let start = Instant::now();
        let changed = start + Duration::from_millis(50);
        let mut meter = Meter::begin(changed);
        meter.record(frame(start, Some(300), 500, 900));
        let measurement = meter.measure(STATISTICS, Counts::default());
        expect_that!(measurement.latency, none());
        expect_that!(measurement.newest, none());

        meter.record(frame(changed, None, 2, 10));
        expect_that!(
            latency(&mut meter),
            some(eq(Latency {
                encode: None,
                network: 3.0,
                decode: 8.0,
            }))
        );
    }

    /// The target's screen goes off and on again: what is measured from then on is of new frames
    /// only, with the first one that comes before the device says that the screen is on.
    #[gtest]
    fn the_same_source_starts_anew_after_a_pause() {
        let video = |ready, source: &str| VideoState {
            ready,
            source: source.to_owned(),
            ..VideoState::default()
        };
        let (awake, asleep) = (video(true, "guest"), video(false, "guest"));
        expect_true!(ends(&awake, &video(true, "physical")));

        let start = Instant::now();
        let mut meter = Meter::begin(start);
        meter.record(frame(start, Some(6), 2, 10));
        expect_that!(latency(&mut meter), some(anything()));
        // The window does this with each report of the device.
        expect_false!(ends(&awake, &awake));
        expect_true!(ends(&awake, &asleep));
        let pause = start + Duration::from_secs(1);
        meter = Meter::begin(pause);
        expect_that!(latency(&mut meter), none());

        meter.record(frame(pause + Duration::from_secs(1), Some(8), 2, 10));
        expect_false!(ends(&asleep, &awake));
        let first = latency(&mut meter).and_then(|latency| latency.encode);
        expect_that!(first, some(eq(8.0)));
    }
}
