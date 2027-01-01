//! Places a stream of sound on the clock of the recording, without a jump in it.

use std::time::Duration;

use rubato::ResamplerConstructionError;

use crate::audio::resample::Resampler;

/// The rate of the sound in the file.
pub const RATE: u32 = 48_000;

/// The weight of each new measurement in the smoothed distance from the clock.
///
/// The network delivers the packets unevenly.
const SMOOTHING: f64 = 1.0 / 16.0;

/// The distance in seconds that counts as much as any larger one.
///
/// A packet that the network held for long says little about the clock.
const FAR: f64 = 0.020;

/// Returns how many frames of the recording last so long.
pub fn frames(time: Duration) -> u64 {
    let frames = time.as_micros() * u128::from(RATE) / 1_000_000;
    u64::try_from(frames).unwrap_or(u64::MAX)
}

/// A stream whose samples follow on each other.
///
/// It is placed by when it began, and from there on by its samples alone, until it is [finished](Self::finish).
/// The clock that took those is not quite the one here, so they are played a little faster or slower.
pub struct Stream<const CHANNELS: usize> {
    resampler: Resampler<CHANNELS>,
    /// The samples per second of what it takes.
    rate: u32,
    /// Where its next frame goes, in frames since the recording began.
    end: u64,
    /// How many frames the filter still gives before the first sample.
    early: usize,
    /// How far ahead of the clock the end is, smoothed, in seconds.
    ahead: f64,
}

/// Sound with its place in the recording.
pub struct Placed<const CHANNELS: usize> {
    /// Where it begins, in frames since the recording began.
    pub at: u64,
    pub frames: Vec<[f32; CHANNELS]>,
}

impl<const CHANNELS: usize> Stream<CHANNELS> {
    /// Begins a stream at `rate` samples per second with what has `arrived` then.
    pub fn new(rate: u32, arrived: u64) -> Result<Self, ResamplerConstructionError> {
        let resampler = Resampler::new(rate, RATE)?;
        Ok(Self {
            early: resampler.delay(),
            resampler,
            rate,
            end: arrived,
            ahead: 0.0,
        })
    }

    /// Returns where its next frame goes, in frames since the recording began.
    pub fn end(&self) -> u64 {
        self.end
    }

    /// Leaves room for so many samples that are `missing`, once what was before them is finished.
    pub fn skip(&mut self, missing: u64) {
        self.end += missing * u64::from(RATE) / u64::from(self.rate);
    }

    /// Takes the next `samples`, which have `arrived` then and cannot go before `floor`.
    pub fn take(
        &mut self,
        samples: &[[f32; CHANNELS]],
        arrived: u64,
        floor: u64,
    ) -> Placed<CHANNELS> {
        self.end = self.end.max(floor);
        #[expect(
            clippy::cast_precision_loss,
            reason = "the distance is a few seconds, far below f64's exact range"
        )]
        let ahead = self.end.cast_signed().wrapping_sub(arrived.cast_signed()) as f64;
        #[expect(clippy::cast_precision_loss, reason = "these are a few hundred frames")]
        let early = self.early as f64;
        // The samples before these go as far as the filter still holds them.
        let ahead = (ahead + self.resampler.held() - early) / f64::from(RATE);
        self.ahead += (ahead.clamp(-FAR, FAR) - self.ahead) * SMOOTHING;
        self.resampler.catch_up(self.ahead);

        let mut frames = Vec::new();
        self.resampler.process(samples, |frame| frames.push(frame));
        self.place(frames)
    }

    /// Returns all that it still has of the samples it took, which cannot go before `floor`.
    ///
    /// What it takes after that does not follow on them.
    pub fn finish(&mut self, floor: u64) -> Placed<CHANNELS> {
        self.end = self.end.max(floor);
        let mut frames = Vec::new();
        self.resampler.finish(|frame| frames.push(frame));
        let placed = self.place(frames);
        self.early = self.resampler.delay();
        placed
    }

    /// Places the next `frames` that the filter gave.
    fn place(&mut self, mut frames: Vec<[f32; CHANNELS]>) -> Placed<CHANNELS> {
        let early = self.early.min(frames.len());
        self.early -= early;
        frames.drain(..early);
        let at = self.end;
        self.end += frames.len() as u64;
        Placed { at, frames }
    }
}
