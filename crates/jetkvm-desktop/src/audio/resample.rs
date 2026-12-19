//! Converts the codec's rate to the output's by linear interpolation, with a ratio the
//! playback buffer trims to follow the output's clock.
//!
//! The device's codecs carry speech-grade audio up to 7 kHz, far below the output's Nyquist
//! frequency, so interpolating between neighbors is enough when raising the rate.

/// One input sample in the fixed-point phase, which adds steps without rounding drift.
const ONE: u64 = 1 << 32;

/// A linear resampler whose phase carries over from one block to the next.
#[derive(Debug)]
pub struct Resampler {
    /// Input samples per output sample, in units of [`ONE`].
    step: u64,
    /// Where the next output sample lies, in units of [`ONE`] after `last`.
    phase: u64,
    /// The last input sample of the previous block.
    last: f32,
}

impl Resampler {
    /// Starts a resampler from `input_rate` to `output_rate`, as if silence came before.
    pub fn new(input_rate: u32, output_rate: u32) -> Self {
        let mut resampler = Self {
            step: ONE,
            phase: 0,
            last: 0.0,
        };
        resampler.set_step(f64::from(input_rate) / f64::from(output_rate));
        resampler
    }

    /// Sets how many input samples make one output sample.
    ///
    /// The step is rounded up, so whole ratios such as a third land on every input sample
    /// exactly instead of just short of it.
    pub fn set_step(&mut self, step: f64) {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss,
            reason = "steps are small positive ratios, far within the fixed point's range"
        )]
        let fixed = (step * ONE as f64).ceil() as u64;
        self.step = fixed.max(1);
    }

    /// Resamples `input`, handing each output sample to `emit` in order.
    pub fn process(&mut self, input: &[f32], mut emit: impl FnMut(f32)) {
        // The input is a sequence `last, input[0], input[1], …`, and `phase` counts from
        // `last`, so the sample at `phase` lies between the sequence's elements `index` and
        // `index + 1`.
        let mut phase = self.phase;
        loop {
            let index = usize::try_from(phase / ONE).unwrap_or(usize::MAX);
            let Some(&next) = input.get(index) else {
                break;
            };
            let previous = match index.checked_sub(1) {
                Some(before) => input.get(before).copied().unwrap_or(self.last),
                None => self.last,
            };
            #[expect(
                clippy::cast_precision_loss,
                reason = "the fraction between neighbors needs no more than f32's precision"
            )]
            let fraction = (phase % ONE) as f32 / ONE as f32;
            emit(previous + (next - previous) * fraction);
            phase += self.step;
        }
        self.phase = phase.saturating_sub(input.len() as u64 * ONE);
        if let Some(&last) = input.last() {
            self.last = last;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// Tripling the rate interpolates between neighbors and gives three outputs per input,
    /// across block boundaries.
    #[test]
    fn tripling_interpolates_across_blocks() {
        let mut resampler = Resampler::new(16_000, 48_000);
        let mut output = Vec::new();
        resampler.process(&[0.3, 0.6], |sample| output.push(sample));
        resampler.process(&[0.9], |sample| output.push(sample));

        // Each input sample is reached at its third output, after two interpolated ones
        // from the one before.
        let expected = [0.0, 0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8];
        assert_that!(output, len(eq(expected.len())));
        for (sample, expected) in output.iter().zip(expected) {
            assert_that!(*sample, near(expected, 1e-6));
        }
    }

    /// Over many blocks the output count follows the ratio exactly, so a step trimmed by a
    /// thousandth makes a thousandth fewer samples.
    #[test]
    fn the_output_count_follows_the_step() {
        let block = [0.0_f32; 320];
        let mut plain = Resampler::new(16_000, 48_000);
        let mut trimmed = Resampler::new(16_000, 48_000);
        trimmed.set_step(16_000.0 / 48_000.0 * 1.001);
        let (mut plain_count, mut trimmed_count) = (0_u32, 0_u32);
        for _ in 0..1_000 {
            plain.process(&block, |_| plain_count += 1);
            trimmed.process(&block, |_| trimmed_count += 1);
        }
        assert_that!(plain_count, eq(960_000));
        assert_that!(f64::from(trimmed_count), near(960_000.0 / 1.001, 1.0));
    }
}
