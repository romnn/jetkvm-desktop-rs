//! Converts the codec's rate to the output's, and the microphone's to its codec's, with rubato's
//! windowed sinc resampler, at a ratio the playback buffer trims to follow the output's clock.
//!
//! The filter is short, so it delays the audio by 2 ms for G.722 and 4 ms for PCMU, while it
//! keeps the codec's band flat and removes the images that raising the rate leaves above it.

use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{
    Adjustable as _, Async, FixedAsync, Resampler as _, ResamplerConstructionError,
    SincInterpolationParameters, WindowFunction,
};

/// The length of the sinc filter, in samples of the lower rate, which sets the delay.
const SINC_LENGTH: usize = 64;

/// The filter's cutoff, relative to the Nyquist frequency of the lower rate, which is the codec's.
///
/// rubato's automatic cutoff for this length, about 0.79, loses 29 dB at 7 kHz, the top of
/// G.722's band.
/// At 0.94 the band loses less than 1 dB, and the nearest image still lies about 100 dB down;
/// higher cutoffs buy a few tenths of a decibel at the cost of 10 dB of image rejection each.
const CUTOFF: f32 = 0.94;

/// How far the resampling ratio may stray from the nominal one to follow another clock.
const MAX_ADJUSTMENT: f64 = 0.001;

/// How strongly the ratio follows the distance from that clock: 10 ms reach the largest adjustment.
const ADJUSTMENT_PER_SECOND: f64 = MAX_ADJUSTMENT / 0.010;

/// How far the ratio may be trimmed either way, just beyond [`MAX_ADJUSTMENT`].
const MAX_RELATIVE_RATIO: f64 = 1.002;

/// How often a second the resampler takes samples: once for every 10 ms, the shortest packet.
const CHUNKS_PER_SECOND: u32 = 100;

/// A resampler for this many `CHANNELS`, with its buffers.
pub struct Resampler<const CHANNELS: usize = 2> {
    sinc: Async<f32>,
    /// Frames that wait for a whole chunk.
    pending: Vec<[f32; CHANNELS]>,
    /// How many output frames the filter still holds of the chunks it took.
    held: f64,
    /// One chunk's output.
    output: Vec<[f32; CHANNELS]>,
}

impl<const CHANNELS: usize> Resampler<CHANNELS> {
    /// Starts a resampler from `input_rate` to `output_rate`, as if silence came before.
    pub fn new(input_rate: u32, output_rate: u32) -> Result<Self, ResamplerConstructionError> {
        let chunk = usize::try_from(input_rate / CHUNKS_PER_SECOND).unwrap_or(usize::MAX);
        Self::with_chunk(input_rate, output_rate, chunk, FixedAsync::Input)
    }

    /// The same, for packets of this many output `frames`: each comes as soon as there is input for
    /// all of it.
    pub fn for_packets(
        input_rate: u32,
        output_rate: u32,
        frames: usize,
    ) -> Result<Self, ResamplerConstructionError> {
        Self::with_chunk(input_rate, output_rate, frames, FixedAsync::Output)
    }

    /// Takes or gives `chunk` frames at a time, depending on which side is `fixed`.
    fn with_chunk(
        input_rate: u32,
        output_rate: u32,
        chunk: usize,
        fixed: FixedAsync,
    ) -> Result<Self, ResamplerConstructionError> {
        if output_rate == 0 {
            return Err(ResamplerConstructionError::InvalidRatio(0.0));
        }
        // The filter covers a span of the input, which has more samples in the same time at a
        // higher rate.
        let lowered = input_rate.div_ceil(output_rate).max(1);
        let length = SINC_LENGTH * usize::try_from(lowered).unwrap_or(1);
        let parameters = SincInterpolationParameters::new(length, WindowFunction::BlackmanHarris2)
            .f_cutoff(CUTOFF);
        let sinc = Async::new_sinc(
            f64::from(output_rate) / f64::from(input_rate),
            MAX_RELATIVE_RATIO,
            &parameters,
            chunk,
            CHANNELS,
            fixed,
        )?;
        let output = vec![[0.0; CHANNELS]; sinc.output_frames_max()];
        let pending = Vec::with_capacity(sinc.input_frames_max() * 2);
        let mut resampler = Self {
            sinc,
            pending,
            held: 0.0,
            output,
        };
        resampler.reset();
        Ok(resampler)
    }

    /// Starts over, as if silence came before.
    pub fn reset(&mut self) {
        self.sinc.reset();
        self.pending.clear();
        self.held = count(self.delay());
    }

    /// Returns how many output frames it still holds, those of the silence before the input included.
    pub fn held(&self) -> f64 {
        self.held + count(self.pending.len()) * self.sinc.resample_ratio()
    }

    /// Hands all that it still holds to `emit`, as if silence came after, and starts over.
    ///
    /// Together with [`process`](Self::process), that is as many frames as the input lasts, behind the
    /// [`delay`](Self::delay).
    pub fn finish(&mut self, mut emit: impl FnMut([f32; CHANNELS])) {
        let held = self.held().round();
        // One chunk fills up the one that waits, and the other one is longer than half of the filter.
        let silence = vec![[0.0; CHANNELS]; self.sinc.input_frames_max() * 2];
        let mut frame = 0;
        self.process(&silence, |samples| {
            frame += 1;
            if count(frame) <= held {
                emit(samples);
            }
        });
        self.reset();
    }

    /// Plays the input a little faster where the output is so many `seconds` behind the clock that it is to
    /// follow, and slower where it is ahead.
    pub fn catch_up(&mut self, seconds: f64) {
        let adjustment = (seconds * ADJUSTMENT_PER_SECOND).clamp(-MAX_ADJUSTMENT, MAX_ADJUSTMENT);
        if let Err(err) = self
            .sinc
            .set_resample_ratio_relative(1.0 / (1.0 + adjustment), true)
        {
            tracing::debug!(%err, adjustment, "the resampler refused an adjustment");
        }
    }

    /// Converts `input`, handing each output frame to `emit`; frames short of a whole chunk
    /// wait for the next call.
    pub fn process(&mut self, input: &[[f32; CHANNELS]], mut emit: impl FnMut([f32; CHANNELS])) {
        self.pending.extend_from_slice(input);
        let mut consumed = 0;
        loop {
            let needed = self.sinc.input_frames_next();
            let Some(chunk) = self.pending.get(consumed..consumed + needed) else {
                break;
            };
            let output_length = self.output.len();
            let converted = InterleavedSlice::new(chunk.as_flattened(), CHANNELS, needed)
                .ok()
                .and_then(|chunk| {
                    let output = self.output.as_flattened_mut();
                    let mut output =
                        InterleavedSlice::new_mut(output, CHANNELS, output_length).ok()?;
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
            self.held += count(taken) * self.sinc.resample_ratio() - count(made);
            self.output.iter().take(made).copied().for_each(&mut emit);
        }
        self.pending.drain(..consumed);
    }

    /// How long the filter delays the audio, in output frames.
    pub fn delay(&self) -> usize {
        self.sinc.output_delay()
    }
}

#[expect(
    clippy::cast_precision_loss,
    reason = "these are the frames of a few packets, far below f64's exact range"
)]
fn count(frames: usize) -> f64 {
    frames as f64
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use std::f64::consts::TAU;

    /// The output rate of the measurements.
    const OUTPUT_RATE: u32 = 48_000;

    /// The amplitude of the `frequency` component of `samples` at [`OUTPUT_RATE`], through a
    /// Hann window, so a tone of amplitude 1 measures 1 wherever it falls between bins.
    fn amplitude(samples: &[f32], frequency: f64) -> f64 {
        #[expect(
            clippy::cast_precision_loss,
            reason = "sample counts are far below f64's exact range"
        )]
        let length = samples.len() as f64;
        let (real, imaginary, weights) = samples.iter().enumerate().fold(
            (0.0, 0.0, 0.0),
            |(real, imaginary, weights), (index, &sample)| {
                #[expect(
                    clippy::cast_precision_loss,
                    reason = "sample counts are far below f64's exact range"
                )]
                let index = index as f64;
                let weight = 0.5 - 0.5 * (TAU * index / length).cos();
                let phase = TAU * frequency * index / f64::from(OUTPUT_RATE);
                let sample = weight * f64::from(sample);
                (
                    real + sample * phase.cos(),
                    imaginary - sample * phase.sin(),
                    weights + weight,
                )
            },
        );
        2.0 * real.hypot(imaginary) / weights
    }

    /// How a tone comes through: its own level, and that of its nearest image.
    struct Response {
        /// The tone's level relative to the input, in decibels.
        tone: f64,
        /// The level of its image at the input rate less its frequency, in decibels.
        image: f64,
    }

    /// Raises a second of a tone at `frequency` from `input_rate` to [`OUTPUT_RATE`] and
    /// measures it.
    fn response(input_rate: u32, frequency: f64) -> color_eyre::eyre::Result<Response> {
        let mut resampler = Resampler::new(input_rate, OUTPUT_RATE)?;
        let mut output = Vec::new();
        let tone: Vec<[f32; 2]> = (0..input_rate)
            .map(|index| {
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "a tone's samples need only f32's precision"
                )]
                let sample =
                    (TAU * frequency * f64::from(index) / f64::from(input_rate)).sin() as f32;
                [sample, 0.0]
            })
            .collect();
        resampler.process(&tone, |[left, right]| {
            assert_that!(right, eq(0.0));
            output.push(left);
        });
        // Past the filter's start
        let steady = output.get(4_800..33_600).unwrap_or_default();
        let level = |frequency| 20.0 * amplitude(steady, frequency).log10();
        Ok(Response {
            tone: level(frequency),
            image: level(f64::from(input_rate) - frequency),
        })
    }

    /// G.722's band comes through within 1 dB up to 6.5 kHz and within 3 dB at 7 kHz, and
    /// PCMU's within 1 dB up to 3.4 kHz.
    #[test]
    fn the_codecs_band_stays_flat() -> color_eyre::eyre::Result<()> {
        for (rate, frequency, bound) in [
            (16_000, 300.0, 1.0),
            (16_000, 1_000.0, 1.0),
            (16_000, 3_000.0, 1.0),
            (16_000, 6_000.0, 1.0),
            (16_000, 6_500.0, 1.0),
            (16_000, 7_000.0, 3.0),
            (8_000, 300.0, 1.0),
            (8_000, 1_000.0, 1.0),
            (8_000, 3_000.0, 1.0),
            (8_000, 3_400.0, 1.0),
        ] {
            let Response { tone, .. } = response(rate, frequency)?;
            assert_that!(tone.abs(), le(bound), "{frequency} Hz from {rate} Hz");
        }
        Ok(())
    }

    /// The images of the band's top, the nearest ones at 9 kHz for G.722 and 4.6 kHz for
    /// PCMU, and those of a 1 kHz tone lie more than 90 dB down, where interpolating
    /// linearly leaves the 1 kHz tone's at about 47 dB.
    #[test]
    fn raising_the_rate_leaves_no_images() -> color_eyre::eyre::Result<()> {
        for (rate, frequency) in [(16_000, 7_000.0), (16_000, 1_000.0), (8_000, 3_400.0)] {
            let Response { image, .. } = response(rate, frequency)?;
            assert_that!(image, lt(-90.0), "{frequency} Hz from {rate} Hz");
        }
        Ok(())
    }

    /// The filter delays G.722 by 2 ms and PCMU by 4 ms.
    #[test]
    fn the_filter_delays_a_few_milliseconds() -> color_eyre::eyre::Result<()> {
        assert_that!(<Resampler>::new(16_000, 48_000)?.delay(), eq(96));
        assert_that!(<Resampler>::new(8_000, 48_000)?.delay(), eq(192));
        Ok(())
    }

    /// Lowering the rate of a microphone keeps what the lower one has room for, and folds nothing
    /// above that back into it.
    #[test]
    fn lowering_the_rate_folds_nothing_back() -> color_eyre::eyre::Result<()> {
        let level = |frequency: f64| -> color_eyre::eyre::Result<f64> {
            let mut resampler = Resampler::for_packets(96_000, 48_000, 480)?;
            #[expect(
                clippy::cast_possible_truncation,
                reason = "a tone's samples need only f32's precision"
            )]
            let tone: Vec<[f32; 1]> = (0..96_000)
                .map(|index| [(TAU * frequency * f64::from(index) / 96_000.0).sin() as f32])
                .collect();
            let (mut loudest, mut made) = (0.0_f32, 0);
            resampler.process(&tone, |[sample]| {
                made += 1;
                // Past the filter's start
                if made > 4_800 {
                    loudest = loudest.max(sample.abs());
                }
            });
            Ok(20.0 * f64::from(loudest).log10())
        };
        for heard in [300.0, 3_000.0, 19_500.0] {
            assert_that!(level(heard)?.abs(), lt(1.0), "{heard} Hz");
        }
        for folded in [27_000.0, 36_000.0, 45_000.0] {
            assert_that!(level(folded)?, lt(-60.0), "{folded} Hz");
        }
        Ok(())
    }

    /// However much was taken in, all of it comes out by the end, and the last sample of it too, where it
    /// belongs; what comes next begins anew.
    #[gtest]
    fn the_end_hands_over_the_rest() -> color_eyre::eyre::Result<()> {
        for rate in [8_000, 16_000, 44_100, 48_000, 96_000] {
            let mut resampler = Resampler::<1>::new(rate, OUTPUT_RATE)?;
            for length in [1, 79, 256, 960, 5_000] {
                let mut input = vec![[0.0]; length];
                input[length - 1] = [1.0];
                let (mut output, delay) = (Vec::new(), resampler.delay());
                // A clock that is followed changes the ratio on the way.
                for (part, input) in input.chunks(100).enumerate() {
                    resampler.catch_up(if part % 2 == 0 { 0.010 } else { -0.010 });
                    resampler.process(input, |[sample]| output.push(sample));
                }
                resampler.finish(|[sample]| output.push(sample));
                let lasts = count(length) * f64::from(OUTPUT_RATE) / f64::from(rate);
                let sound = count(output.len() - delay);
                expect_that!(
                    sound,
                    near(lasts, 2.0 + lasts * 0.001),
                    "{length} at {rate} Hz"
                );
                let loudest = (0..output.len()).max_by(|&a, &b| output[a].total_cmp(&output[b]));
                let loudest = count(loudest.unwrap_or(0)) - count(delay);
                // To a sample or two of the input
                let sample = 2.0 * f64::from(OUTPUT_RATE) / f64::from(rate);
                expect_that!(
                    loudest,
                    near(lasts, sample + 2.0 + lasts * 0.001),
                    "{length} at {rate} Hz"
                );
            }
        }
        Ok(())
    }

    /// Samples short of a chunk wait, and the output follows the input at the ratio.
    #[test]
    fn partial_chunks_wait_for_the_rest() -> color_eyre::eyre::Result<()> {
        let mut resampler = Resampler::new(16_000, 48_000)?;
        let mut made = 0;
        resampler.process(&[[0.0; 2]; 100], |_| made += 1);
        assert_that!(made, eq(0));
        // Four chunks, of nearly 480 frames each
        resampler.process(&[[0.0; 2]; 540], |_| made += 1);
        assert_that!(made, ge(1_900));
        assert_that!(made, le(1_920));
        Ok(())
    }
}
