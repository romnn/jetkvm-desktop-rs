//! Encodes the user's voice, which is mono.

use std::sync::Arc;

use nanoaudio_g722::G722Encoder;
use opus_rs::{Application, OpusEncoder};

use super::VoiceCodec;

/// The bitrate in Opus, at which a voice in packets this short sounds like the recording.
const OPUS_BITS_PER_SECOND: i32 = 96_000;

/// The most bytes an Opus packet has.
const MOST_OPUS_BYTES: usize = 1_276;

/// Keeps state from packet to packet, which the decoder at the other end has to follow.
pub(crate) enum VoiceEncoder {
    /// G.722 at 64 kbit/s.
    G722(Box<G722Encoder>),
    /// Opus in its mode with the least delay.
    Opus(Box<OpusEncoder>),
}

impl VoiceEncoder {
    /// # Errors
    ///
    /// Returns why the Opus encoder did not start.
    pub(crate) fn new(codec: VoiceCodec) -> Result<Self, &'static str> {
        Ok(match codec {
            VoiceCodec::G722 => Self::G722(Box::default()),
            VoiceCodec::Opus => {
                let mut encoder = OpusEncoder::new(48_000, 1, Application::RestrictedLowDelay)?;
                encoder.bitrate_bps = OPUS_BITS_PER_SECOND;
                Self::Opus(Box::new(encoder))
            }
        })
    }

    /// Encodes the samples of one packet.
    ///
    /// # Errors
    ///
    /// Returns why Opus refused them.
    pub(crate) fn encode(&mut self, samples: &[f32]) -> Result<Arc<[u8]>, &'static str> {
        match self {
            Self::G722(encoder) => {
                let (pairs, _) = samples.as_chunks();
                let encode = |&[first, second]: &[f32; 2]| {
                    encoder.encode_pair(to_pcm(first), to_pcm(second))
                };
                Ok(pairs.iter().map(encode).collect())
            }
            Self::Opus(encoder) => {
                let mut packet = [0; MOST_OPUS_BYTES];
                let length = encoder.encode(samples, samples.len(), &mut packet)?;
                Ok(packet.get(..length).unwrap_or_default().into())
            }
        }
    }
}

/// Converts a sample in `-1.0..1.0` to 16 bits.
fn to_pcm(sample: f32) -> i16 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "the cast keeps to i16's range, which a loud recording may leave"
    )]
    let pcm = (sample * 32_768.0).round() as i16;
    pcm
}

#[cfg(test)]
mod tests {
    use googletest::prelude::*;
    use nanoaudio_g722::G722Decoder;
    use opus_rs::OpusDecoder;

    use super::*;

    /// A tone comes out of each codec as loud as it went in, and one that is too loud is only cut.
    #[gtest]
    fn a_voice_survives_both_codecs() -> googletest::Result<()> {
        let mut g722 = G722Decoder::default();
        let mut opus = OpusDecoder::new(48_000, 1).map_err(std::io::Error::other)?;
        for codec in [VoiceCodec::G722, VoiceCodec::Opus] {
            let mut encoder = VoiceEncoder::new(codec).map_err(std::io::Error::other)?;
            let mut heard = Vec::new();
            // Every packet has ten or twenty whole periods of 1 kHz.
            let period = f32::from(u16::try_from(codec.sample_rate() / 1_000)?);
            let samples = u16::try_from(codec.samples(codec.packet_time()))?;
            let tone: Vec<f32> = (0..samples)
                .map(|index| 0.5 * (std::f32::consts::TAU * f32::from(index) / period).sin())
                .collect();
            for _ in 0..20 {
                let packet = encoder.encode(&tone).map_err(std::io::Error::other)?;
                match codec {
                    VoiceCodec::G722 => {
                        let samples = packet.iter().flat_map(|&byte| g722.decode_byte(byte));
                        heard.extend(samples.map(|sample| f32::from(sample) / 32_768.0));
                    }
                    VoiceCodec::Opus => {
                        let mut samples = vec![0.0; tone.len()];
                        opus.decode(&packet, tone.len(), &mut samples)
                            .map_err(std::io::Error::other)?;
                        heard.extend(samples);
                    }
                }
            }
            let steady = heard.iter().skip(2_400).copied();
            assert_that!(steady.fold(0.0_f32, f32::max), near(0.5, 0.03), "{codec:?}");
        }
        assert_that!(to_pcm(1.5), eq(i16::MAX));
        assert_that!(to_pcm(-1.5), eq(i16::MIN));
        Ok(())
    }
}
