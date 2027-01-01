//! The last [`SPAN`] of every metric, and the averages and curves the side window shows of it.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::measure::{Latency, Part};
use crate::verdict::{self, Live, Verdict};

/// The time every graph and the bar cover.
pub const SPAN: Duration = Duration::from_secs(30);

/// How far behind the newest measurement the right edge of the graphs is.
///
/// A curve is settled only once two measurements after it are known, of which one arrives
/// about every second.
pub const LAG: Duration = Duration::from_millis(2300);

/// Other metrics average this long and wait as long before a small correction.
pub const CALM: Duration = Duration::from_secs(4);

/// Something the side window measures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Metric {
    /// A part of the latency, in ms.
    Part(Part),
    /// The video's bitrate, in Mbit/s.
    Bitrate,
    /// The network's round trip, in ms.
    RoundTrip,
    /// The variation of the packets' arrival, in ms.
    Jitter,
    /// The packets lost, in %.
    Loss,
    /// The JetKVM's load over the last minute, in % of its one core.
    Load,
    /// The JetKVM's temperature, in °C.
    Temperature,
    /// The JetKVM's memory in use, in %.
    Memory,
    /// This process's share of the computer's processor time, in %.
    Cpu,
    /// The share of all processor cores of the target in use, in %.
    TargetLoad,
    /// The frames received and never shown, per second.
    Dropped,
    /// The frames shown per second.
    Shown,
}

impl Metric {
    /// Only what makes the picture stutter or stop has a limit of its own.
    pub fn limit(self) -> f64 {
        match self {
            Self::Jitter => 5.0,
            Self::Loss | Self::Dropped => 1.0,
            Self::Temperature => 78.0,
            Self::Load => 100.0,
            Self::Memory | Self::TargetLoad => 90.0,
            Self::Cpu => 50.0,
            Self::Part(_) | Self::Bitrate | Self::RoundTrip | Self::Shown => f64::INFINITY,
        }
    }
}

/// One measurement of every metric, `None` where there was nothing to measure.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Values {
    /// The parts of the latency, which are known together.
    ///
    /// It has none where the pictures begin to come from another source, so a gap parts those of
    /// one source from those of the next.
    pub latency: Option<Latency>,
    /// Whether the latency is that of the measurement before, as nothing changed on the screen since.
    ///
    /// The graph goes on with it, and no average or warning counts it again.
    pub repeats: bool,
    pub bitrate: Option<f64>,
    pub round_trip: Option<f64>,
    pub jitter: Option<f64>,
    pub loss: Option<f64>,
    pub load: Option<f64>,
    pub temperature: Option<f64>,
    pub memory: Option<f64>,
    pub cpu: Option<f64>,
    pub target_load: Option<f64>,
    pub dropped: Option<f64>,
    pub shown: Option<f64>,
}

impl Values {
    pub fn get(&self, metric: Metric) -> Option<f64> {
        match metric {
            Metric::Part(part) => self.latency?.of(part),
            Metric::Bitrate => self.bitrate,
            Metric::RoundTrip => self.round_trip,
            Metric::Jitter => self.jitter,
            Metric::Loss => self.loss,
            Metric::Load => self.load,
            Metric::Temperature => self.temperature,
            Metric::Memory => self.memory,
            Metric::Cpu => self.cpu,
            Metric::TargetLoad => self.target_load,
            Metric::Dropped => self.dropped,
            Metric::Shown => self.shown,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Sample {
    taken: Instant,
    values: Values,
}

/// A point of a curve: its age at the moment it is drawn, in seconds, and its value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point {
    pub age: f64,
    pub value: f64,
}

/// The measurements of the last [`SPAN`], oldest first.
#[derive(Debug, Clone, Default)]
pub struct History {
    samples: VecDeque<Sample>,
    live: Option<Live>,
    pub(super) high_jitter: bool,
    pub(super) high_loss: bool,
    pub(super) hot: bool,
}

impl History {
    /// Adds what was measured at `taken`, and drops what no graph reaches any more.
    pub fn push(&mut self, taken: Instant, values: Values) {
        self.samples.push_back(Sample { taken, values });
        // A graph starts a moment before its left edge, so the curve enters it whole.
        while self
            .samples
            .front()
            .is_some_and(|sample| taken.duration_since(sample.taken) > SPAN + CALM)
        {
            self.samples.pop_front();
        }
        if values.latency.is_none() {
            self.live = None;
        } else if !values.repeats {
            self.live = self.verdict().judge(measured(self.of_source()));
        }

        let warn = |metric: Metric, was_over| {
            let newest = self
                .samples
                .iter()
                .rev()
                .map_while(|sample| sample.values.get(metric));
            verdict::over(metric.limit(), was_over, newest)
        };
        self.high_jitter = warn(Metric::Jitter, self.high_jitter);
        self.high_loss = warn(Metric::Loss, self.high_loss);
        self.hot = warn(Metric::Temperature, self.hot);
    }

    pub fn latest(&self) -> Option<Values> {
        self.samples.back().map(|sample| sample.values)
    }

    /// The average behind the verdict, available from the first reading.
    pub fn live(&self) -> Option<Latency> {
        self.reading().map(|live| live.latency)
    }

    /// The current reading and its verdict together.
    pub fn reading(&self) -> Option<Live> {
        self.live
    }

    /// How the latency of the pictures from the source now feels.
    pub fn verdict(&self) -> Verdict {
        self.live.map_or(Verdict::Good, |live| live.verdict)
    }

    /// The measurements of the current source, newest first, which a gap separates from earlier ones.
    fn of_source(&self) -> impl Iterator<Item = (&Sample, Latency)> + Clone {
        self.samples
            .iter()
            .rev()
            .map_while(|sample| Some((sample, sample.values.latency?)))
    }

    /// The current source's average latency over the time the graphs show, or the one that they show
    /// while nothing changed on the screen in that time.
    pub fn shown(&self, now: Instant) -> Option<Latency> {
        let ages = LAG..=LAG + SPAN;
        let mut shown = self
            .of_source()
            .filter(|(sample, _)| ages.contains(&now.saturating_duration_since(sample.taken)));
        Latency::average(measured(shown.clone())).or_else(|| Some(shown.next()?.1))
    }

    /// What `value` is now: a short average since its last gap, or `None` once the newest
    /// measurement has none.
    pub fn recent(&self, now: Instant, value: impl Fn(&Values) -> Option<f64>) -> Option<f64> {
        mean(
            self.samples
                .iter()
                .rev()
                .take_while(|sample| now.saturating_duration_since(sample.taken) <= CALM)
                .map_while(|sample| value(&sample.values)),
        )
    }

    /// Whether the graphs still show a measurement, and so move.
    pub fn moves(&self, now: Instant) -> bool {
        self.samples.iter().any(|sample| {
            now.saturating_duration_since(sample.taken) <= LAG + SPAN
                && sample.values != Values::default()
        })
    }

    /// The highest value of `metric` that the graphs still show.
    pub fn highest(&self, metric: Metric) -> Option<f64> {
        self.samples
            .iter()
            .filter_map(|sample| sample.values.get(metric))
            .reduce(f64::max)
    }

    /// The smooth curve of `value`, in one run per stretch without a gap, each with `steps`
    /// points between two measurements.
    ///
    /// It is a uniform cubic B-spline over the measurements, so it has no corners and never
    /// leaves the range of its neighbors.
    pub fn curves(
        &self,
        now: Instant,
        steps: u32,
        value: impl Fn(&Values) -> Option<f64>,
    ) -> Vec<Vec<Point>> {
        let mut runs = vec![Vec::new()];
        for sample in &self.samples {
            let Some(value) = value(&sample.values) else {
                runs.push(Vec::new());
                continue;
            };
            let age = now.saturating_duration_since(sample.taken).as_secs_f64();
            if let Some(run) = runs.last_mut() {
                run.push(Point { age, value });
            }
        }
        runs.iter()
            .filter(|run| run.len() > 1)
            .map(|run| smooth(run, steps))
            .collect()
    }
}

/// Returns the uniform cubic B-spline that `measured` controls, from its first to its last
/// point.
fn smooth(measured: &[Point], steps: u32) -> Vec<Point> {
    let (Some(&first), Some(&last)) = (measured.first(), measured.last()) else {
        return Vec::new();
    };
    // A control point that stands three times is one the curve passes.
    let controls = [&[first; 2], measured, &[last; 2]].concat();
    let mut curve = Vec::new();
    for segment in controls.windows(4) {
        let &[before, from, to, after] = segment else {
            continue;
        };
        for step in 0..steps {
            let x = f64::from(step) / f64::from(steps);
            let blend = |part: fn(Point) -> f64| {
                ((1.0 - x).powi(3) * part(before)
                    + (3.0 * x.powi(3) - 6.0 * x.powi(2) + 4.0) * part(from)
                    + (-3.0 * x.powi(3) + 3.0 * x.powi(2) + 3.0 * x + 1.0) * part(to)
                    + x.powi(3) * part(after))
                    / 6.0
            };
            curve.push(Point {
                age: blend(|point| point.age),
                value: blend(|point| point.value),
            });
        }
    }
    curve.push(last);
    curve
}

/// Leaves out the measurements that repeat the one before.
fn measured<'a>(
    measurements: impl Iterator<Item = (&'a Sample, Latency)> + Clone,
) -> impl Iterator<Item = Latency> + Clone {
    measurements
        .filter(|(sample, _)| !sample.values.repeats)
        .map(|(_, latency)| latency)
}

/// The mean of `values`, or `None` of none.
fn mean(values: impl Iterator<Item = f64>) -> Option<f64> {
    let mut sum = 0.0;
    let mut count = 0.0;
    for value in values {
        sum += value;
        count += 1.0;
    }
    (count > 0.0).then_some(sum / count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    fn jitter(value: Option<f64>) -> Values {
        Values {
            jitter: value,
            ..Values::default()
        }
    }

    /// A history with one jitter value every half second, the last one at the returned time.
    fn history(values: &[Option<f64>]) -> (History, Instant) {
        let mut history = History::default();
        let mut taken = Instant::now();
        for value in values {
            taken += Duration::from_millis(500);
            history.push(taken, jitter(*value));
        }
        (history, taken)
    }

    /// A live number averages the last four seconds, and is gone as soon as the newest
    /// measurement has no value, however many came before.
    #[gtest]
    fn a_live_number_is_a_short_average() {
        let mut values = vec![Some(100.0); 20];
        values.extend([Some(10.0); 8]);
        let (mut measured, now) = history(&values);
        // The oldest of the nine samples within four seconds is still a 100.
        expect_that!(
            measured.recent(now, |values| values.jitter),
            some(near(20.0, 0.001))
        );
        measured.push(now + Duration::from_millis(500), jitter(None));
        expect_that!(
            measured.recent(now + Duration::from_millis(500), |values| values.jitter),
            none()
        );
        expect_that!(measured.recent(now, |values| values.loss), none());
    }

    fn latency(encode: Option<f64>, network: f64) -> Values {
        Values {
            latency: Some(Latency {
                encode,
                network,
                decode: 9.0,
            }),
            ..Values::default()
        }
    }

    /// The number and the bar are of the pictures from the source now: nothing from before a gap
    /// counts, the parts are averages over the same measurements, and the time to encode is unknown
    /// as soon as one of them has none.
    #[gtest]
    fn the_latency_is_of_the_source_now() {
        let mut measured = History::default();
        let mut taken = Instant::now();
        expect_that!(measured.live(), none());
        for (values, sum) in [
            (latency(Some(50.0), 40.0), Some(99.0)),
            // The pictures come from another source from here on.
            (Values::default(), None),
            (latency(Some(7.0), 4.0), Some(20.0)),
            (latency(Some(9.0), 6.0), Some(22.0)),
            (latency(None, 8.0), Some(15.0)),
        ] {
            taken += Duration::from_secs(1);
            measured.push(taken, values);
            let latency = measured.live();
            expect_that!(latency.map(|latency| latency.sum()), eq(sum));
        }
        // By now, the graphs show all of them.
        let bar = Latency {
            encode: None,
            network: 6.0,
            decode: 9.0,
        };
        expect_that!(measured.shown(taken + LAG), some(eq(bar)));

        // What is known is gone as soon as the source changes, while the graphs still show it.
        measured.push(taken + LAG, Values::default());
        expect_that!(measured.live(), none());
        expect_that!(measured.shown(taken + LAG), none());
        expect_that!(
            measured.highest(Metric::Part(Part::Network)),
            some(eq(40.0))
        );
    }

    /// What was slow is forgotten with the source that it was slow with.
    #[gtest]
    fn the_verdict_is_of_the_source_now() {
        let mut measured = History::default();
        let start = Instant::now();
        let mut push = |second, values| {
            measured.push(start + Duration::from_secs(second), values);
            measured.verdict()
        };
        let slow = latency(Some(7.0), 200.0);
        expect_that!(push(1, slow), eq(Verdict::Good));
        expect_that!(push(2, slow), eq(Verdict::Good));
        expect_that!(push(3, slow), eq(Verdict::Bad(Part::Network)));
        expect_that!(push(4, Values::default()), eq(Verdict::Good));
        expect_that!(push(5, slow), eq(Verdict::Good));
        expect_that!(push(6, slow), eq(Verdict::Good));
        expect_that!(push(7, slow), eq(Verdict::Bad(Part::Network)));
    }

    /// While the screen stands still, the last change keeps its number and its graph, and one slow
    /// change gives no warning however often it is measured.
    #[gtest]
    fn a_still_screen_keeps_the_last_latency() {
        let mut measured = History::default();
        let start = Instant::now();
        measured.push(start, latency(Some(7.0), 200.0));
        let mut now = start;
        for _ in 0..60 {
            now += Duration::from_secs(1);
            let repeats = Values {
                repeats: true,
                ..latency(Some(7.0), 200.0)
            };
            measured.push(now, repeats);
            expect_that!(measured.verdict(), eq(Verdict::Good));
            expect_that!(measured.live().map(|live| live.sum()), some(eq(216.0)));
            expect_that!(measured.shown(now + LAG), eq(measured.live()));
        }
        expect_that!(
            measured.highest(Metric::Part(Part::Network)),
            some(eq(200.0))
        );

        // A change counts alone, as the one before is too long ago.
        measured.push(now + Duration::from_secs(1), latency(Some(7.0), 4.0));
        expect_that!(measured.live().map(|live| live.sum()), some(eq(20.0)));
    }

    /// Each warning needs three consecutive readings of its own, even without a latency.
    #[gtest]
    fn warnings_hold_near_the_limit_and_start_over_after_a_gap() {
        let mut measured = History::default();
        let mut now = Instant::now();
        let readings = |loss, jitter, temperature| Values {
            loss: Some(loss),
            jitter: Some(jitter),
            temperature: Some(temperature),
            ..Values::default()
        };
        let high = readings(1.1, 5.1, 79.0);
        let limit = readings(1.0, 5.0, 78.0);
        let gap = Values {
            jitter: None,
            ..high
        };
        let none = [false; 3];
        let all = [true; 3];
        for (values, expected) in [
            (high, none),
            (limit, none),
            (high, none),
            (high, none),
            (high, all),
            (limit, all),
            (gap, [true, false, true]),
            (high, [true, false, true]),
            (high, [true, false, true]),
            (high, all),
            // The average reaches the recovery limit on the third reading.
            (readings(1.1, 4.5, 66.55), all),
            (readings(0.85, 4.25, 66.3), all),
            (readings(0.6, 4.0, 66.05), none),
        ] {
            now += Duration::from_secs(1);
            measured.push(now, values);
            let warnings = [measured.high_loss, measured.high_jitter, measured.hot];
            expect_that!(warnings, eq(expected), "{values:?}");
        }
    }

    /// After a gap, a live number starts afresh instead of averaging across it.
    #[gtest]
    fn a_live_number_does_not_reach_across_a_gap() {
        let (measured, now) = history(&[Some(100.0), Some(100.0), None, Some(10.0)]);
        expect_that!(measured.recent(now, |values| values.jitter), some(eq(10.0)));
    }

    /// The bar covers what the graphs show, not the newest measurements still on their way into
    /// them, and the graphs stand still once nothing is left in them.
    #[gtest]
    fn the_bar_covers_what_the_graphs_show() {
        let mut measured = History::default();
        let mut now = Instant::now();
        for network in [10.0, 10.0, 90.0, 90.0] {
            now += Duration::from_millis(500);
            measured.push(now, latency(None, network));
        }
        let network = |now| {
            let shown = measured.shown(now);
            shown.map(|latency| latency.network)
        };
        expect_that!(network(now), none());
        expect_that!(network(now + Duration::from_millis(1300)), some(eq(10.0)));
        expect_true!(measured.moves(now + SPAN));
        expect_false!(measured.moves(now + SPAN + LAG + Duration::from_millis(1)));
    }

    /// Only what the graphs can still show is kept.
    #[gtest]
    fn old_measurements_are_dropped() {
        let (measured, _) = history(&[Some(1.0); 500]);
        expect_that!(measured.samples.len(), le(70));
        let (mut measured, now) = history(&[Some(90.0)]);
        measured.push(now + 2 * SPAN, jitter(Some(1.0)));
        expect_that!(measured.highest(Metric::Jitter), some(eq(1.0)));
    }

    /// A curve breaks where nothing was measured, runs forward in time, and never overshoots
    /// the measurements it passes.
    #[gtest]
    fn curves_break_at_gaps_and_never_overshoot() {
        let (measured, now) = history(&[
            Some(5.0),
            Some(5.0),
            Some(50.0),
            Some(5.0),
            None,
            Some(7.0),
            Some(9.0),
        ]);
        let curves = measured.curves(now, 8, |values| values.jitter);
        assert_that!(curves, len(eq(2)));
        for curve in &curves {
            for pair in curve.windows(2) {
                if let [earlier, later] = pair {
                    expect_that!(later.age, le(earlier.age));
                }
            }
        }
        for point in curves.iter().flatten() {
            expect_that!(point.value, all![ge(5.0 - 1e-9), le(50.0 + 1e-9)]);
        }
        // Each starts at its first measurement and ends at its last.
        let ends = |curve: &Vec<Point>| Some((curve.first()?.age, curve.last()?.age));
        let ends: Vec<_> = curves.iter().filter_map(ends).collect();
        expect_that!(
            ends,
            elements_are![
                (near(3.0, 1e-9), near(1.5, 1e-9)),
                (near(0.5, 1e-9), near(0.0, 1e-9)),
            ]
        );
    }
}
