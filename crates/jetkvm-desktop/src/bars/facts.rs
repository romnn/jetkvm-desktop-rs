//! What the bars say, in numbers that rest until they are really other ones.

use super::table::{LENGTH, LENGTH_SHARE, LOSS, RATE, WHOLE};
use crate::measure::Latency;
use crate::verdict::Verdict;

/// Everything that a theme can say.
#[derive(Debug, Clone, PartialEq)]
pub struct Facts {
    /// What the computer is called.
    pub name: String,
    pub jetkvm: Jetkvm,
    /// The size of its picture, in pixels.
    pub size: [u32; 2],
    pub numbers: Result<Numbers, Stopped>,
    pub verdict: Verdict,
    /// Whether the microphone may record.
    pub microphone: bool,
}

/// What a JetKVM does for the picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Jetkvm {
    /// Nothing, or there is none.
    Aside,
    /// It passes on what the computer encodes.
    Passes,
    /// It captures the picture over HDMI and encodes it.
    Encodes,
}

/// Why there is no new picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stopped {
    /// The connection is there and brings none, for this many seconds.
    Silent(u64),
    Reconnecting,
}

/// The numbers of a picture that goes on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Numbers {
    pub latency: Latency,
    pub frames: f64,
    /// In percent
    pub loss: Option<f64>,
    /// In Mbit/s
    pub rate: Option<f64>,
}

impl Numbers {
    /// Compare the measurement to the displayed number before rounding it.
    pub fn rested(self, before: Option<Self>) -> Self {
        let old = before.map(|numbers| numbers.latency);
        let latency = self.latency;
        let loss = before.and_then(|numbers| numbers.loss);
        Self {
            latency: Latency {
                encode: latency
                    .encode
                    .map(|value| rest(old.and_then(|l| l.encode), value, WHOLE)),
                network: rest(old.map(|l| l.network), latency.network, WHOLE),
                decode: rest(old.map(|l| l.decode), latency.decode, WHOLE),
            },
            frames: rest(before.map(|numbers| numbers.frames), self.frames, WHOLE),
            loss: self.loss.map(|value| {
                loss.filter(|old| (value - old).abs() < LOSS)
                    .unwrap_or(value)
            }),
            rate: self
                .rate
                .map(|value| rest(before.and_then(|numbers| numbers.rate), value, RATE)),
        }
    }
}

/// Keep the previous whole number until the measurement differs by at least `by`.
fn rest(before: Option<f64>, value: f64, by: f64) -> f64 {
    before
        .filter(|before| (value - before).abs() < by)
        .unwrap_or(value.round())
}

/// Returns how long the line of a part is, in milliseconds, after it was as long as `before`.
pub fn length(before: f64, value: f64) -> f64 {
    if (value - before).abs() < LENGTH.max(LENGTH_SHARE * before) {
        before
    } else {
        value
    }
}
