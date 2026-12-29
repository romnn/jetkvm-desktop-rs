//! When to warn about a measurement and which part of a slow connection to blame.
//!
//! Everything that shows the latency takes the verdict from here, so that no two places disagree.

use crate::measure::{Latency, Part};

/// Up to this latency, there is nothing to say, in ms.
const GOOD: f64 = 50.0;

/// Up to this latency, one can work, in ms.
const USABLE: f64 = 100.0;

/// Three consecutive readings keep an isolated spike from raising a warning.
const PATIENCE: u16 = 3;

/// How far the average must fall below a limit to clear a warning.
///
/// It is a share because a long latency varies more than a short one.
/// One of 100 ms still came and went across a margin of 8 ms.
const MARGIN: f64 = 0.15;

/// Uses the same 15% margin for all units so small swings near a limit keep the color steady.
///
/// Readings run newest first and stop at the first gap.
pub fn over(limit: f64, was_over: bool, mut newest: impl Iterator<Item = f64>) -> bool {
    let mut sum = 0.0;
    for _ in 0..PATIENCE {
        let Some(value) = newest.next() else {
            return false;
        };
        if !was_over && value <= limit {
            return false;
        }
        sum += value;
    }
    sum / f64::from(PATIENCE) > limit * (1.0 - MARGIN)
}

/// The large number and the verdict drawn from the same readings.
#[derive(Debug, Clone, Copy)]
pub struct Live {
    pub latency: Latency,
    pub verdict: Verdict,
}

/// How the latency feels.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Verdict {
    /// Also while nothing is known.
    #[default]
    Good,
    /// One can work, and this part is the slowest.
    Slow(Part),
    /// It gets in the way, and this part is the slowest.
    Bad(Part),
}

impl Verdict {
    /// The words shown with a latency reading.
    pub fn label(self) -> &'static str {
        match self {
            Self::Good => "Normal",
            Self::Slow(part) | Self::Bad(part) => words(part),
        }
    }

    /// Takes consecutive measurements from one source, newest first.
    pub fn judge(self, latencies: impl Iterator<Item = Latency> + Clone) -> Option<Live> {
        let latest = latencies.take(usize::from(PATIENCE));
        let latency = Latency::average(latest.clone())?;
        let verdict = self.next(latency, latest);
        Some(Live { latency, verdict })
    }

    fn next(self, average: Latency, latest: impl Iterator<Item = Latency> + Clone) -> Self {
        // Entry, recovery and attribution must all count the same parts.
        let totals = latest.map(|mut latency| {
            if average.encode.is_none() {
                latency.encode = None;
            }
            latency.sum()
        });
        let verdict = if over(USABLE, self.bad().is_some(), totals.clone()) {
            Self::Bad
        } else if over(GOOD, self.slow().is_some(), totals) {
            Self::Slow
        } else {
            return Self::Good;
        };
        verdict(slowest(average, self.slow()))
    }

    /// The part to name, if the latency is not good.
    fn slow(self) -> Option<Part> {
        match self {
            Self::Good => None,
            Self::Slow(part) | Self::Bad(part) => Some(part),
        }
    }

    /// The part that is red, if the latency is bad.
    pub fn bad(self) -> Option<Part> {
        match self {
            Self::Good | Self::Slow(_) => None,
            Self::Bad(part) => Some(part),
        }
    }
}

/// Returns what the viewer says of a slow `part`.
pub fn words(part: Part) -> &'static str {
    match part {
        Part::Encode => "Slow encoder",
        Part::Network => "Slow network",
        Part::Decode => "Slow decoder",
    }
}

/// Names the part furthest above its usual time, keeping the previous name in a near tie.
fn slowest(average: Latency, named: Option<Part>) -> Part {
    // Milliseconds above the usual times on a local network with hardware encoding and decoding.
    let network = average.network - 4.0;
    let decode = average.decode - 10.0;
    let encode = average.encode.map(|time| time - 14.0);
    let (part, most) = if let Some(extra) = encode.filter(|&extra| extra > network.max(decode)) {
        (Part::Encode, extra)
    } else if network > decode {
        (Part::Network, network)
    } else {
        (Part::Decode, decode)
    };
    let keep = most * (1.0 - MARGIN);
    match named {
        Some(Part::Encode) if encode.is_some_and(|extra| extra >= keep) => Part::Encode,
        Some(Part::Network) if network >= keep => Part::Network,
        Some(Part::Decode) if decode >= keep => Part::Decode,
        _ => part,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// Returns a latency of `sum`, all but 17 ms of it in the network.
    fn of_network(sum: f64) -> Latency {
        Latency {
            encode: Some(8.0),
            network: sum - 17.0,
            decode: 9.0,
        }
    }

    /// Returns the verdict after each of the `latencies`, measured one after the other.
    fn verdicts(latencies: &[Latency]) -> Vec<Verdict> {
        let mut verdict = Verdict::default();
        (1..=latencies.len())
            .filter_map(|count| {
                let latest = latencies.get(..count)?;
                verdict = verdict.judge(latest.iter().rev().copied())?.verdict;
                Some(verdict)
            })
            .collect()
    }

    /// An isolated spike has no effect, and a bad connection can recover in stages.
    #[gtest]
    fn a_bad_connection_recovers_in_stages() {
        use Verdict::{Bad, Good, Slow};
        let slow = Slow(Part::Network);
        let bad = Bad(Part::Network);
        for (sums, expected) in [
            // From far away, all is well.
            (vec![48.0; 4], vec![Good; 4]),
            (vec![60.0; 4], vec![Good, Good, slow, slow]),
            (vec![130.0; 4], vec![Good, Good, bad, bad]),
            // A picture that is late once
            (vec![20.0, 900.0, 20.0, 20.0, 20.0], vec![Good; 5]),
            // Near a limit, which it was over
            (
                vec![130.0, 130.0, 130.0, 90.0, 90.0, 90.0],
                vec![Good, Good, bad, bad, bad, bad],
            ),
            // Back to well, over the middle
            (
                vec![130.0, 130.0, 130.0, 60.0, 60.0, 60.0, 20.0, 20.0, 20.0],
                vec![Good, Good, bad, bad, slow, slow, slow, Good, Good],
            ),
        ] {
            let latencies: Vec<_> = sums.iter().copied().map(of_network).collect();
            expect_that!(verdicts(&latencies), eq(&expected), "{sums:?}");
        }
    }

    /// Recovery at exactly 15% below the limit starts a fresh count of readings above it.
    #[gtest]
    fn each_limit_requires_three_readings_and_clears_on_the_average() {
        use Verdict::{Bad, Good, Slow};
        let slow = Slow(Part::Network);
        for (limit, clear, warning, recovered) in [
            (50.0, 42.5, slow, Good),
            (100.0, 85.0, Bad(Part::Network), slow),
        ] {
            let high = limit + 1.0;
            let latencies = [
                high,
                high,
                high,
                limit - 1.0,
                high,
                clear + 1.0,
                clear,
                clear - 1.0,
                limit,
                high,
                high,
                high,
            ];
            let expected = [
                Good, Good, warning, warning, warning, warning, warning, recovered, recovered,
                recovered, recovered, warning,
            ];
            expect_that!(
                verdicts(&latencies.map(of_network)),
                eq(&expected),
                "{limit}"
            );
        }
    }

    /// A missing encode time excludes encoding from all three totals and from the verdict.
    #[gtest]
    fn a_missing_time_to_encode_blames_nobody_else() {
        use Verdict::{Bad, Good};
        let latency = |encode| Latency {
            encode,
            network: 5.0,
            decode: 10.0,
        };
        let (known, unknown) = (latency(Some(120.0)), latency(None));
        let bad = Bad(Part::Encode);
        expect_that!(
            verdicts(&[known, known, known, unknown, known, known, known]),
            eq(&[Good, Good, bad, Good, Good, Good, bad])
        );

        // Two slow encodes and one slow transfer do not make three slow transfers.
        let late = Latency {
            network: 120.0,
            ..unknown
        };
        expect_that!(verdicts(&[known, known, late]), eq(&[Good; 3]));
    }

    /// The part that is named is the furthest over what is usual for it, and not the longest one.
    #[gtest]
    fn the_part_that_is_out_of_the_usual_is_named() {
        let named = |encode, network, decode, before| {
            let latency = Latency {
                encode,
                network,
                decode,
            };
            slowest(latency, before)
        };
        expect_that!(named(Some(25.0), 20.0, 9.0, None), eq(Part::Network));
        expect_that!(named(Some(60.0), 20.0, 9.0, None), eq(Part::Encode));
        expect_that!(named(None, 20.0, 60.0, None), eq(Part::Decode));

        // Two that are about as slow do not take turns.
        let encode = Some(Part::Encode);
        expect_that!(named(Some(50.0), 42.0, 9.0, None), eq(Part::Network));
        expect_that!(named(Some(50.0), 42.0, 9.0, encode), eq(Part::Encode));
        expect_that!(named(Some(50.0), 60.0, 9.0, encode), eq(Part::Network));
        // The time to encode is not known any more.
        expect_that!(named(None, 60.0, 9.0, encode), eq(Part::Network));
    }
}
