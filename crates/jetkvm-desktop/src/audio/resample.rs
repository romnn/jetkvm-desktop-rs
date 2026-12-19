//! Converts the codec's rate to the output's with rubato's windowed sinc resampler, at a
//! ratio the playback buffer trims to follow the output's clock.
//!
//! The filter is short, so it delays the audio by 2 ms for G.722 and 4 ms for PCMU, while it
//! still removes the images that raising the rate leaves above the codec's band.

use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{
    Adjustable as _, Async, FixedAsync, Resampler as _, ResamplerConstructionError,
    SincInterpolationParameters, WindowFunction,
};

/// The length of the sinc filter, in input samples, which sets the delay.
const SINC_LENGTH: usize = 64;

/// How far the ratio may be trimmed either way, just beyond the playback buffer's ±0.1%.
const MAX_RELATIVE_RATIO: f64 = 1.002;

/// Packets per second, whose samples the resampler takes at once.
const PACKETS_PER_SECOND: u32 = 50;

/// A mono resampler from a codec's rate to the output's, with its buffers.
pub struct Resampler {
    sinc: Async<f32>,
    /// Samples that wait for a whole chunk.
    pending: Vec<f32>,
    /// One chunk's output.
    output: Vec<f32>,
}

impl Resampler {
    /// Starts a resampler from `input_rate` to `output_rate`, as if silence came before.
    pub fn new(input_rate: u32, output_rate: u32) -> Result<Self, ResamplerConstructionError> {
        let chunk = usize::try_from(input_rate / PACKETS_PER_SECOND).unwrap_or(usize::MAX);
        let parameters =
            SincInterpolationParameters::new(SINC_LENGTH, WindowFunction::BlackmanHarris2);
        let sinc = Async::new_sinc(
            f64::from(output_rate) / f64::from(input_rate),
            MAX_RELATIVE_RATIO,
            &parameters,
            chunk,
            1,
            FixedAsync::Input,
        )?;
        let output = vec![0.0; sinc.output_frames_max()];
        Ok(Self {
            sinc,
            pending: Vec::with_capacity(chunk * 2),
            output,
        })
    }

    /// Starts over, as if silence came before.
    pub fn reset(&mut self) {
        self.sinc.reset();
        self.pending.clear();
    }

    /// Plays the input `adjustment` faster than nominal, which drains `adjustment` times
    /// more of it per output frame.
    pub fn set_adjustment(&mut self, adjustment: f64) {
        if let Err(err) = self
            .sinc
            .set_resample_ratio_relative(1.0 / (1.0 + adjustment), true)
        {
            tracing::debug!(%err, adjustment, "the resampler refused an adjustment");
        }
    }

    /// Converts `input`, handing each output sample to `emit`; samples short of a whole
    /// chunk wait for the next call.
    pub fn process(&mut self, input: &[f32], mut emit: impl FnMut(f32)) {
        self.pending.extend_from_slice(input);
        let mut consumed = 0;
        loop {
            let needed = self.sinc.input_frames_next();
            let Some(chunk) = self.pending.get(consumed..consumed + needed) else {
                break;
            };
            let output_length = self.output.len();
            let converted = InterleavedSlice::new(chunk, 1, needed)
                .ok()
                .and_then(|chunk| {
                    let mut output =
                        InterleavedSlice::new_mut(&mut self.output, 1, output_length).ok()?;
                    self.sinc
                        .process_into_buffer(&chunk, &mut output, None)
                        .ok()
                });
            // The buffers are sized for the resampler, so this ends only on a broken one.
            let Some((taken, made)) = converted else {
                consumed = self.pending.len();
                break;
            };
            consumed += taken;
            self.output.iter().take(made).copied().for_each(&mut emit);
        }
        self.pending.drain(..consumed);
    }

    /// How long the filter delays the audio, in output frames.
    #[cfg(test)]
    fn delay(&self) -> usize {
        self.sinc.output_delay()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use std::f64::consts::TAU;

    /// The magnitude of the `frequency` component of `samples` at `rate`.
    fn magnitude(samples: &[f32], frequency: f64, rate: f64) -> f64 {
        let (real, imaginary) =
            samples
                .iter()
                .enumerate()
                .fold((0.0, 0.0), |(real, imaginary), (index, &sample)| {
                    #[expect(
                        clippy::cast_precision_loss,
                        reason = "sample counts are far below f64's exact range"
                    )]
                    let phase = TAU * frequency * index as f64 / rate;
                    (
                        real + f64::from(sample) * phase.cos(),
                        imaginary - f64::from(sample) * phase.sin(),
                    )
                });
        real.hypot(imaginary)
    }

    /// A 1 kHz tone raised from 16 kHz to 48 kHz keeps its images at 15 and 17 kHz more
    /// than 80 dB below it, where interpolating linearly leaves them at about 47 dB.
    #[test]
    fn raising_the_rate_leaves_no_images() -> color_eyre::eyre::Result<()> {
        let mut resampler = Resampler::new(16_000, 48_000)?;
        let mut output = Vec::new();
        for packet in 0..50 {
            let tone: Vec<f32> = (0..320)
                .map(|index| {
                    #[expect(
                        clippy::cast_possible_truncation,
                        reason = "a tone's samples need only f32's precision"
                    )]
                    let sample = (TAU * 1_000.0 * f64::from(packet * 320 + index) / 16_000.0).sin()
                        as f32
                        * 0.5;
                    sample
                })
                .collect();
            resampler.process(&tone, |sample| output.push(sample));
        }
        // A whole number of the tone's periods, past the filter's start
        let steady = output.get(4_800..4_800 + 38_400).unwrap_or_default();
        let tone = magnitude(steady, 1_000.0, 48_000.0);
        assert_that!(tone, gt(0.0));
        for image in [15_000.0, 17_000.0] {
            let decibels = 20.0 * (magnitude(steady, image, 48_000.0) / tone).log10();
            assert_that!(decibels, lt(-80.0), "{image} Hz");
        }
        Ok(())
    }

    /// The filter delays G.722 by 2 ms and PCMU by 4 ms.
    #[test]
    fn the_filter_delays_a_few_milliseconds() -> color_eyre::eyre::Result<()> {
        assert_that!(Resampler::new(16_000, 48_000)?.delay(), eq(96));
        assert_that!(Resampler::new(8_000, 48_000)?.delay(), eq(192));
        Ok(())
    }

    /// Samples short of a chunk wait, and the output follows the input at the ratio.
    #[test]
    fn partial_chunks_wait_for_the_rest() -> color_eyre::eyre::Result<()> {
        let mut resampler = Resampler::new(16_000, 48_000)?;
        let mut made = 0;
        resampler.process(&[0.0; 200], |_| made += 1);
        assert_that!(made, eq(0));
        // Two chunks, of nearly 960 frames each
        resampler.process(&[0.0; 440], |_| made += 1);
        assert_that!(made, ge(1_900));
        assert_that!(made, le(1_920));
        Ok(())
    }
}
