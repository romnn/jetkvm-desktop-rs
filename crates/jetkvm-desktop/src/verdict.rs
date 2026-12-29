//! Whether the latency feels well, and which part of it is slow if not.
//!
//! Everything that shows the latency takes the verdict from here, so that no two places disagree.

use strum::VariantArray as _;

use crate::measure::{Latency, Part};

/// Up to this latency, there is nothing to say, in ms.
const GOOD: f64 = 50.0;

/// Up to this latency, one can work, in ms.
const USABLE: f64 = 100.0;

/// How many measurements in a row decide, of which there is one a second.
///
/// A single late picture is none of the user's business.
pub const PATIENCE: usize = 3;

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
    /// Returns the verdict after this one, by the `latest` measurements of one source, at most
    /// [`PATIENCE`] of them.
    pub fn next(self, latest: &[Latency]) -> Self {
        if latest.len() < PATIENCE {
            return Self::Good;
        }
        let is_over = |limit, was_over| {
            if was_over {
                mean(latest, |latency| Some(latency.sum())) >= limit * (1.0 - MARGIN)
            } else {
                latest.iter().all(|latency| latency.sum() > limit)
            }
        };
        let slowest = slowest(latest, self.slow());
        if is_over(USABLE, self.bad().is_some()) {
            Self::Bad(slowest)
        } else if is_over(GOOD, self.slow().is_some()) {
            Self::Slow(slowest)
        } else {
            Self::Good
        }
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

/// Returns the part that is furthest over what it usually takes, which stays the one `named` before while
/// the two are about as far.
fn slowest(latest: &[Latency], named: Option<Part>) -> Part {
    let excess = |part| mean(latest, |latency| latency.of(part)) - usual(part);
    let most = Part::VARIANTS.iter().fold(Part::Network, |most, &part| {
        if excess(part) > excess(most) {
            part
        } else {
            most
        }
    });
    named
        .filter(|&named| excess(named) >= excess(most) * (1.0 - MARGIN))
        .unwrap_or(most)
}

/// Returns what `part` takes in a local network with hardware that encodes and decodes, in ms.
fn usual(part: Part) -> f64 {
    match part {
        Part::Encode => 14.0,
        Part::Network => 4.0,
        Part::Decode => 10.0,
    }
}

/// Returns the average of `value`, or less than any if it is not known everywhere.
fn mean(latest: &[Latency], value: impl Fn(&Latency) -> Option<f64>) -> f64 {
    let count: f64 = latest.iter().map(|_| 1.0).sum();
    let sum: Option<f64> = latest.iter().map(value).sum();
    sum.map_or(f64::NEG_INFINITY, |sum| sum / count)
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
            .filter_map(|count| latencies.get(count.saturating_sub(PATIENCE)..count))
            .map(|latest| {
                verdict = verdict.next(latest);
                verdict
            })
            .collect()
    }

    /// A limit counts from the third measurement over it in a row, and until the latency is really below it.
    #[gtest]
    fn a_limit_counts_after_three_seconds_and_until_well_below() {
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

    /// A latency that wanders around a limit changes the verdict once.
    #[gtest]
    fn nothing_flickers_near_a_limit() {
        for limit in [GOOD, USABLE] {
            // Two waves of different lengths, which cross the limit about every third measurement
            let latencies: Vec<_> = (0..300_u32)
                .map(|second| {
                    let second = f64::from(second);
                    let wave = 0.07 * (second * 1.9).sin() + 0.06 * (second * 0.13).sin();
                    of_network(limit * (1.0 + wave))
                })
                .collect();
            let crossed = latencies
                .windows(2)
                .filter(|pair| pair.iter().filter(|latency| latency.sum() > limit).count() == 1)
                .count();
            expect_that!(crossed, gt(50), "around {limit}");
            let verdicts = verdicts(&latencies);
            let from_the_first: Vec<_> = verdicts.iter().skip(PATIENCE).collect();
            let changes = from_the_first
                .windows(2)
                .filter(|pair| pair.first() != pair.last())
                .count();
            expect_that!(changes, le(1), "around {limit}");
        }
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
            slowest(&[latency; PATIENCE], before)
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
