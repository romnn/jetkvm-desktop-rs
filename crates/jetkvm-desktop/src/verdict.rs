//! Whether the latency feels well, and which part of it is slow if not.
//!
//! Everything that shows the latency takes the verdict from here, so that no two places disagree.

use strum::VariantArray as _;

use crate::measure::{Latency, Part};

/// Up to this latency, there is nothing to say, in ms.
const GOOD: f64 = 50.0;

/// Up to this latency, one can work, in ms.
const USABLE: f64 = 100.0;

/// Three consecutive readings keep an isolated spike from raising a warning.
const PATIENCE: usize = 3;

/// How far the latency falls below a limit until it is not over it any more, as a share of the limit.
///
/// It is a share because a long latency varies more than a short one.
/// One of 100 ms still came and went across a margin of 8 ms.
const MARGIN: f64 = 0.15;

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
    /// Takes consecutive measurements from one source, newest first.
    pub fn next(self, latencies: impl Iterator<Item = Latency> + Clone) -> Self {
        let latest = latencies.take(PATIENCE);
        let average = Latency::average(latest.clone());
        let Some(average) = average.filter(|_| latest.clone().count() == PATIENCE) else {
            return Self::Good;
        };
        // Entry, recovery and attribution must all count the same parts.
        let totals = latest.map(|mut latency| {
            if average.encode.is_none() {
                latency.encode = None;
            }
            latency.sum()
        });
        let is_over = |limit, was_over| {
            if was_over {
                average.sum() > limit * (1.0 - MARGIN)
            } else {
                totals.clone().all(|total| total > limit)
            }
        };
        let verdict = if is_over(USABLE, self.bad().is_some()) {
            Self::Bad
        } else if is_over(GOOD, self.slow().is_some()) {
            Self::Slow
        } else {
            return Self::Good;
        };
        slowest(average, self.slow()).map_or(Self::Good, verdict)
    }

    /// The part to name, if the latency is not good.
    pub fn slow(self) -> Option<Part> {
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
fn slowest(average: Latency, named: Option<Part>) -> Option<Part> {
    let mut previous = None;
    let excesses = Part::VARIANTS.iter().filter_map(|&part| {
        let excess = average.of(part)? - usual(part);
        if Some(part) == named {
            previous = Some(excess);
        }
        Some((part, excess))
    });
    let (part, most) = excesses.max_by(|(_, one), (_, other)| one.total_cmp(other))?;
    if previous.is_some_and(|excess| excess >= most * (1.0 - MARGIN)) {
        named
    } else {
        Some(part)
    }
}

/// Returns what `part` takes in a local network with hardware that encodes and decodes, in ms.
fn usual(part: Part) -> f64 {
    match part {
        Part::Encode => 14.0,
        Part::Network => 4.0,
        Part::Decode => 10.0,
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
            .filter_map(|count| latencies.get(..count))
            .map(|latest| {
                verdict = verdict.next(latest.iter().rev().copied());
                verdict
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
        expect_that!(named(Some(25.0), 20.0, 9.0, None), some(eq(Part::Network)));
        expect_that!(named(Some(60.0), 20.0, 9.0, None), some(eq(Part::Encode)));
        expect_that!(named(None, 20.0, 60.0, None), some(eq(Part::Decode)));

        // Two that are about as slow do not take turns.
        let encode = Some(Part::Encode);
        expect_that!(named(Some(50.0), 42.0, 9.0, None), some(eq(Part::Network)));
        expect_that!(named(Some(50.0), 42.0, 9.0, encode), some(eq(Part::Encode)));
        expect_that!(
            named(Some(50.0), 60.0, 9.0, encode),
            some(eq(Part::Network))
        );
        // The time to encode is not known any more.
        expect_that!(named(None, 60.0, 9.0, encode), some(eq(Part::Network)));
    }
}
