//! What the window measures of the pictures of one source, once with every report of the session's
//! statistics.

use std::time::{Duration, Instant};

use cpu_time::ProcessTime;
use jetkvm_desktop_client::session::{Statistics, VideoStatistics};
use jetkvm_desktop_client::state::VideoState;

use crate::side::history::{History, Values};

/// How long a frame took on its way, from the first packet of its access unit.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// When that packet was read, which says whether the frame is of what a [`Meter`] measures.
    pub received: Instant,
    /// Before it, from the change on the target's screen to the target sending the picture, where that is
    /// known.
    pub encode: Option<Duration>,
    /// From there to the whole access unit being here, without [`Statistics::free_way`].
    pub delay: Duration,
    /// Which change of the target's screen the picture shows, where that is known.
    pub change: Option<u64>,
    /// To its access unit being complete.
    pub complete: Duration,
    /// To the decoder handing the picture out, complete on the GPU.
    pub handed_out: Duration,
    /// To the GPU having finished the frame, which excludes the compositor and the monitor.
    pub drawn: Duration,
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
    /// How long the changes shown since the measurement before took, or the last ones before them
    /// while the screen stands still.
    pub latency: Option<Latency>,
    /// Whether [`Self::latency`] is of changes that an earlier measurement had already.
    pub repeats: bool,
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
    /// From there to the whole frame being here: waiting to be sent, and the way, which is an estimate as
    /// the two sides share no clock.
    pub network: f64,
    /// From there to the GPU having finished the frame: queueing, decoding and drawing.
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
    delay: Duration,
    /// The times from there to the GPU having finished the frame.
    display: Duration,
}

impl Sum {
    /// Returns `sum` with one more frame.
    fn with(sum: Option<Self>, timing: &Timing) -> Self {
        let sum = sum.unwrap_or(Self {
            frames: 0,
            encode: Some(Duration::ZERO),
            delay: Duration::ZERO,
            display: Duration::ZERO,
        });
        let encode = sum.encode.zip(timing.encode);
        Self {
            frames: sum.frames + 1,
            encode: encode.map(|(sum, encode)| sum + encode),
            delay: sum.delay + timing.delay,
            display: sum.display + timing.drawn.saturating_sub(timing.complete),
        }
    }

    /// Returns the averages, with the `free_way` that each frame took too.
    fn latency(&self, free_way: Duration) -> Option<Latency> {
        let average = |sum: Duration| sum.checked_div(self.frames).map(milliseconds);
        Some(Latency {
            encode: self.encode.and_then(average),
            network: milliseconds(free_way) + average(self.delay)?,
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
    /// The change that the last frame showed.
    change: Option<u64>,
    /// The frames shown since the measurement before, or since the first one while nothing says how long
    /// the way takes.
    shown: Option<Sum>,
    /// The latency of the last measurement that had one.
    last: Option<Latency>,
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
            change: None,
            shown: None,
            last: None,
            newest: None,
            before: None,
        }
    }

    /// Counts a frame that was shown, unless its first packet was read before these pictures began, or
    /// it shows no other change than the one before.
    ///
    /// The former is of the pictures before, and was still on its way to the screen.
    /// The latter repeats a still screen, for which nobody waited.
    /// So does the first one, as far as anyone can tell, since its change can be older than the session.
    pub fn record(&mut self, timing: Timing) {
        if timing.received < self.began {
            return;
        }
        if let Some(change) = timing.change {
            let before = self.change.replace(change);
            if before.is_none_or(|before| before == change) {
                return;
            }
        }
        self.shown = Some(Sum::with(self.shown, &timing));
        self.newest = Some(timing);
    }

    /// Forgets the frames, as the user did not see every picture until `now`, and breaks the `history`
    /// there.
    ///
    /// The next frame can show a change that waited for that and not for the computers.
    pub fn pause(&mut self, now: Instant, history: &mut History) {
        // While nobody sees any picture, one break is enough.
        if self.change.is_some() || self.newest.is_some() {
            history.push(now, Values::default());
        }
        *self = Self {
            before: self.before,
            ..Self::begin(now)
        };
    }

    /// Returns the timing of the newest frame counted.
    pub fn newest(&self) -> Option<Timing> {
        self.newest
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
        let latency = statistics
            .free_way
            .and_then(|free_way| self.shown.take()?.latency(free_way));
        self.last = latency.or(self.last);
        Measurement {
            taken: current.taken,
            statistics,
            rates: before.map_or_else(Rates::default, |before| Rates::between(&before, &current)),
            latency: self.last,
            repeats: latency.is_none(),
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
                free_way: None,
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
                free_way: None,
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
            free_way: None,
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
        free_way: Some(Duration::from_millis(1)),
        network_hint: None,
        video: None,
    };

    /// A frame whose first packet was read at `received`, with its times in ms.
    fn frame(received: Instant, encode: Option<u64>, complete: u64, drawn: u64) -> Timing {
        Timing {
            received,
            encode: encode.map(Duration::from_millis),
            delay: Duration::from_millis(complete),
            change: None,
            complete: Duration::from_millis(complete),
            handed_out: Duration::from_millis(drawn),
            drawn: Duration::from_millis(drawn),
        }
    }

    fn latency(meter: &mut Meter) -> Option<Latency> {
        meter.measure(STATISTICS, Counts::default()).latency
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

    /// A frame of a session with a new OS Services, which shows `change`.
    fn change(received: Instant, change: u64, encode: u64, delay: u64) -> Timing {
        Timing {
            change: Some(change),
            delay: Duration::from_millis(delay),
            ..frame(received, Some(encode), 2, 10)
        }
    }

    /// A still screen that is sent again and again leaves the latency of the last change as it is, and a
    /// change whose first picture was lost counts with the next one, which shows it late.
    #[gtest]
    fn each_change_of_the_screen_counts_once() {
        let start = Instant::now();
        let mut meter = Meter::begin(start);
        let mut show = |timing| {
            meter.record(timing);
            let Measurement {
                latency, repeats, ..
            } = meter.measure(STATISTICS, Counts::default());
            (latency.map(|latency| latency.sum()), repeats)
        };
        // Nobody knows how long the screen has looked like this.
        expect_that!(show(change(start, 1, 900, 2)), eq((None, true)));
        expect_that!(show(change(start, 2, 20, 2)), eq((Some(31.0), false)));
        for _ in 0..60 {
            expect_that!(show(change(start, 2, 1, 2)), eq((Some(31.0), true)));
        }
        expect_that!(show(change(start, 3, 1, 252)), eq((Some(262.0), false)));
    }

    /// A change that came while the window was hidden waited for the user, so the first picture after that
    /// counts for nothing.
    #[gtest]
    fn a_change_behind_the_users_back_has_no_latency() {
        let start = Instant::now();
        let mut meter = Meter::begin(start);
        meter.record(change(start, 1, 20, 2));
        meter.record(change(start, 2, 20, 2));
        expect_that!(latency(&mut meter), some(anything()));
        let back = start + Duration::from_secs(300);
        let mut history = History::default();
        let slow = Values {
            latency: Some(Latency {
                encode: None,
                network: 140.0,
                decode: 0.0,
            }),
            ..Values::default()
        };
        history.push(start + Duration::from_secs(299), slow);
        meter.pause(back, &mut history);
        meter.pause(back, &mut history);
        expect_that!(history.live(), none());
        // One that waited in its slot, and one that repeats it.
        meter.record(change(start + Duration::from_secs(299), 3, 1, 299_000));
        meter.record(change(back, 3, 1, 300_000));
        expect_that!(latency(&mut meter), none());
        meter.record(change(back, 4, 20, 2));
        let latency = latency(&mut meter);
        expect_that!(latency.map(|all| all.sum()), some(eq(31.0)));
        // Nothing from before the pause is in the average, also without a measurement in between.
        let fresh = Values { latency, ..slow };
        history.push(back + Duration::from_secs(1), fresh);
        expect_that!(history.live(), eq(latency));
    }

    /// A change that is here before anything says how long the way takes still counts, once that is known.
    #[gtest]
    fn a_change_before_the_first_round_trip_counts() {
        let start = Instant::now();
        let mut meter = Meter::begin(start);
        meter.record(change(start, 1, 20, 2));
        meter.record(change(start, 2, 20, 2));
        let unknown = Statistics {
            free_way: None,
            ..STATISTICS
        };
        expect_that!(meter.measure(unknown, Counts::default()).latency, none());
        meter.record(change(start, 2, 1, 2));
        expect_that!(latency(&mut meter).map(|all| all.sum()), some(eq(31.0)));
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
