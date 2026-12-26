//! Decodes the G.722, PCMU and Opus packets to stereo frames of samples in `-1.0..1.0`, and encodes
//! the user's voice, which is mono, for the other way.

use std::sync::{Arc, LazyLock};

use jetkvm_desktop_client::audio::AudioCodec;
use nanoaudio_g722::G722Decoder;
use opus_rs::{Application, OpusDecoder, OpusEncoder};

/// The frames of the longest Opus packet, 120 ms.
const MOST_OPUS_FRAMES: usize = 5_760;

/// The bitrate of the user's voice in Opus, at which a voice in packets this short sounds like the
/// recording.
const VOICE_BITS_PER_SECOND: i32 = 96_000;

/// The most bytes an Opus packet of the voice has.
const MOST_OPUS_BYTES: usize = 1_276;

/// The decoder of one stream; G.722 and Opus keep state from packet to packet.
pub enum Decoder {
    /// G.722 at 64 kbit/s, the device's only rate.
    G722(Box<G722Decoder>),
    /// G.711 μ-law, which has no state.
    Pcmu,
    /// Opus, missing when its decoder did not start.
    Opus(Option<Box<OpusDecoder>>),
}

impl Decoder {
    pub fn new(codec: AudioCodec) -> Self {
        match codec {
            AudioCodec::G722 => Self::G722(Box::default()),
            AudioCodec::Pcmu => Self::Pcmu,
            AudioCodec::Opus => {
                let decoder = OpusDecoder::new(48_000, 2)
                    .inspect_err(|err| tracing::error!(%err, "the Opus decoder failed to start"));
                Self::Opus(decoder.ok().map(Box::new))
            }
        }
    }

    pub fn codec(&self) -> AudioCodec {
        match self {
            Self::G722(_) => AudioCodec::G722,
            Self::Pcmu => AudioCodec::Pcmu,
            Self::Opus(_) => AudioCodec::Opus,
        }
    }

    /// Decodes `payload` and appends its frames to `frames`, mono sound the same on both sides.
    pub fn decode(&mut self, payload: &[u8], frames: &mut Vec<[f32; 2]>) {
        let both = |sample: i16| [pcm(sample); 2];
        match self {
            Self::G722(decoder) => {
                for &byte in payload {
                    let [first, second] = decoder.decode_byte(byte);
                    frames.extend([both(first), both(second)]);
                }
            }
            Self::Pcmu => frames.extend(payload.iter().map(|&byte| both(ulaw(byte)))),
            // The decoder would make up 120 ms for an empty payload.
            Self::Opus(Some(opus)) if !payload.is_empty() => {
                let start = frames.len();
                frames.resize(start + MOST_OPUS_FRAMES, [0.0; 2]);
                let output = frames.get_mut(start..).unwrap_or_default();
                let decoded = opus
                    .decode(payload, MOST_OPUS_FRAMES, output.as_flattened_mut())
                    .inspect_err(|err| tracing::debug!(%err, "ignored a broken Opus packet"));
                frames.truncate(start + decoded.unwrap_or(0));
            }
            Self::Opus(_) => {}
        }
    }
}

/// The encoder of the user's voice: Opus in its mode with the least delay, in packets of 10 ms.
pub struct VoiceEncoder(OpusEncoder);

impl VoiceEncoder {
    /// The samples of one packet, at 48 kHz.
    pub const PACKET_SAMPLES: usize = 480;

    /// # Errors
    ///
    /// Returns why the encoder did not start.
    pub fn new() -> Result<Self, &'static str> {
        let mut encoder = OpusEncoder::new(48_000, 1, Application::RestrictedLowDelay)?;
        encoder.bitrate_bps = VOICE_BITS_PER_SECOND;
        Ok(Self(encoder))
    }

    /// Encodes the samples of one packet.
    ///
    /// # Errors
    ///
    /// Returns why the encoder refused them.
    pub fn encode(
        &mut self,
        samples: &[f32; Self::PACKET_SAMPLES],
    ) -> Result<Arc<[u8]>, &'static str> {
        let mut packet = [0; MOST_OPUS_BYTES];
        let length = self.0.encode(samples, samples.len(), &mut packet)?;
        Ok(packet.get(..length).unwrap_or_default().into())
    }
}

/// Converts a 16-bit sample to `-1.0..1.0`.
fn pcm(sample: i16) -> f32 {
    f32::from(sample) / 32_768.0
}

/// Expands one μ-law byte to a 16-bit sample, as G.711 defines it.
fn ulaw(byte: u8) -> i16 {
    ULAW.get(usize::from(byte)).copied().unwrap_or(0)
}

/// The 256 μ-law expansions, computed once.
static ULAW: LazyLock<[i16; 256]> = LazyLock::new(|| {
    std::array::from_fn(|index| {
        // μ-law stores the complement: a sign bit, three exponent bits and four mantissa
        // bits, with a bias of 0x84 (132) added before encoding.
        let code = !u8::try_from(index).unwrap_or(u8::MAX);
        let exponent = (code >> 4) & 0x07;
        let mantissa = i32::from(code & 0x0f);
        let magnitude = (((mantissa << 3) + 0x84) << exponent) - 0x84;
        // The largest magnitude, 32124, fits.
        let magnitude = i16::try_from(magnitude).unwrap_or(i16::MAX);
        if code & 0x80 == 0 {
            magnitude
        } else {
            -magnitude
        }
    })
});

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// The μ-law table matches G.711's reference values at its ends and its zero.
    #[test]
    fn ulaw_expands_like_g711() {
        // The loudest codes, positive and negative
        assert_that!(ulaw(0x80), eq(32_124));
        assert_that!(ulaw(0x00), eq(-32_124));
        // The codes for zero
        assert_that!(ulaw(0xff), eq(0));
        assert_that!(ulaw(0x7f), eq(0));
        // A code in the middle of the range
        assert_that!(ulaw(0xa5), eq(6_652));
    }

    /// The first G.722 packet FFmpeg encodes from a 1 kHz tone decodes to the samples FFmpeg
    /// decodes it to, exactly.
    #[test]
    fn g722_decodes_like_ffmpeg() {
        let mut g722 = Decoder::new(AudioCodec::G722);
        let mut samples = Vec::new();
        g722.decode(&G722_TONE, &mut samples);
        let decoded: Vec<i16> = samples
            .iter()
            .map(|[sample, _]| {
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "the samples came from i16 values, scaled exactly"
                )]
                let sample = (sample * 32_768.0) as i16;
                sample
            })
            .collect();
        assert_that!(decoded, eq(&G722_TONE_DECODED));
    }

    /// A packet of a tone on the left alone decodes to 10 ms of it there,
    /// and one that is broken or empty to nothing.
    #[test]
    fn opus_keeps_left_and_right_apart() -> color_eyre::eyre::Result<()> {
        let mut encoder =
            opus_rs::OpusEncoder::new(48_000, 2, opus_rs::Application::RestrictedLowDelay)
                .map_err(|err| color_eyre::eyre::eyre!(err))?;
        encoder.bitrate_bps = 160_000;
        let mut opus = Decoder::new(AudioCodec::Opus);
        let mut frames = Vec::new();
        for packet in 0..20_u16 {
            let tone: Vec<[f32; 2]> = (0..480)
                .map(|index| f32::from(packet * 480 + index) / 48_000.0)
                .map(|time| [0.5 * (std::f32::consts::TAU * 1_000.0 * time).sin(), 0.0])
                .collect();
            let mut data = [0; 1_275];
            let length = encoder
                .encode(tone.as_flattened(), 480, &mut data)
                .map_err(|err| color_eyre::eyre::eyre!(err))?;
            opus.decode(data.get(..length).unwrap_or_default(), &mut frames);
        }
        assert_that!(frames, len(eq(20 * 480)));
        let level = |side: fn(&[f32; 2]) -> f32| {
            let steady = frames.iter().skip(4_800).map(side);
            steady.map(|sample| sample * sample).sum::<f32>() / 4_800.0
        };
        assert_that!(level(|[left, _]| *left), near(0.125, 0.01));
        assert_that!(level(|[_, right]| *right), lt(0.000_01));

        opus.decode(&[0xff; 3], &mut frames);
        opus.decode(&[], &mut frames);
        assert_that!(frames, len(eq(20 * 480)));
        Ok(())
    }

    /// A voice comes out of the codec as loud as it went in.
    #[test]
    fn a_voice_survives_the_codec() -> color_eyre::eyre::Result<()> {
        let mut encoder = VoiceEncoder::new().map_err(color_eyre::eyre::Report::msg)?;
        let mut decoder = Decoder::new(AudioCodec::Opus);
        let mut heard = Vec::new();
        // 48 samples are one period of 1 kHz, so every packet has the same ones.
        let voice = std::array::from_fn(|index| {
            let index = u8::try_from(index % 48).unwrap_or(0);
            0.5 * (std::f32::consts::TAU * f32::from(index) / 48.0).sin()
        });
        for _ in 0..20 {
            let packet = encoder
                .encode(&voice)
                .map_err(color_eyre::eyre::Report::msg)?;
            decoder.decode(&packet, &mut heard);
        }
        assert_that!(heard, len(eq(20 * VoiceEncoder::PACKET_SAMPLES)));
        let steady = heard.iter().skip(2_400).map(|[left, _]| *left);
        assert_that!(steady.fold(0.0_f32, f32::max), near(0.5, 0.03));
        Ok(())
    }

    /// The first 160 bytes, one packet, that FFmpeg 8 encodes from a 1 kHz sine at 16 kHz
    /// with an amplitude of 8192, with
    /// `ffmpeg -f s16le -ar 16000 -ac 1 -i tone.pcm -c:a g722 -f g722 tone.g722`.
    const G722_TONE: [u8; 160] = [
        250, 148, 37, 136, 33, 144, 160, 160, 96, 174, 200, 198, 209, 222, 240, 234, 238, 123, 212,
        207, 211, 190, 176, 236, 240, 252, 85, 208, 148, 254, 241, 173, 241, 252, 213, 82, 214,
        191, 242, 239, 243, 255, 214, 212, 150, 253, 242, 239, 116, 253, 151, 212, 150, 253, 242,
        176, 242, 126, 214, 148, 215, 251, 179, 240, 242, 255, 87, 212, 151, 251, 244, 175, 244,
        253, 215, 84, 150, 253, 243, 177, 243, 95, 88, 211, 153, 255, 180, 239, 246, 127, 86, 149,
        215, 252, 243, 241, 115, 222, 153, 212, 214, 187, 244, 238, 245, 124, 216, 211, 154, 255,
        179, 241, 114, 189, 88, 211, 154, 253, 244, 239, 117, 251, 214, 213, 151, 252, 180, 240,
        114, 222, 217, 146, 88, 221, 180, 239, 119, 253, 153, 211, 217, 220, 245, 239, 118, 251,
        215, 215, 151, 223, 181, 241, 243, 222, 219, 212, 147, 253, 248, 240,
    ];

    /// What `ffmpeg -f g722 -i tone.g722 -f s16le -` decodes [`G722_TONE`] to.
    const G722_TONE_DECODED: [i16; 320] = [
        0, -1, -1, 0, 0, -1, -1, 0, 0, -3, 0, 8, -2, -21, -3, 40, 11, -78, -26, 107, 77, -127, -69,
        248, 460, 689, 1235, 2099, 2832, 2517, 425, -2906, -5999, -7821, -8230, -7408, -5496,
        -2892, -35, 2860, 5680, 7819, 8469, 7507, 5528, 2983, 66, -2974, -5735, -7719, -8363,
        -7572, -5711, -3130, -29, 3212, 5979, 7783, 8278, 7430, 5510, 2893, -41, -2995, -5724,
        -7753, -8415, -7581, -5668, -3037, 54, 3181, 5888, 7702, 8212, 7433, 5727, 3286, 115,
        -3283, -6009, -7585, -8038, -7435, -5739, -3155, -51, 3102, 5749, 7456, 8040, 7426, 5737,
        3154, -22, -3265, -5820, -7370, -7977, -7579, -5891, -3121, 19, 3018, 5670, 7555, 8157,
        7393, 5612, 3098, 75, -3057, -5714, -7479, -8122, -7545, -5796, -3124, 66, 3212, 5746,
        7349, 8023, 7651, 5966, 3187, 2, -3061, -5672, -7476, -8108, -7451, -5655, -3011, 125,
        3260, 5896, 7634, 8215, 7544, 5713, 3031, -37, -3072, -5755, -7658, -8286, -7534, -5657,
        -2998, 73, 3112, 5709, 7470, 8118, 7522, 5745, 3058, -99, -3226, -5856, -7611, -8246,
        -7659, -5865, -3139, -4, 3039, 5647, 7437, 8084, 7483, 5711, 3040, -111, -3268, -5918,
        -7667, -8211, -7509, -5693, -3055, 9, 3050, 5660, 7454, 8076, 7424, 5703, 3145, -2, -3246,
        -5860, -7470, -8041, -7504, -5771, -3090, 3, 3043, 5698, 7572, 8301, 7705, 5855, 3074, -95,
        -3159, -5743, -7502, -8150, -7567, -5786, -3100, 22, 3106, 5762, 7587, 8190, 7496, 5747,
        3194, 65, -3166, -5831, -7524, -8082, -7471, -5731, -3090, 59, 3217, 5887, 7655, 8249,
        7599, 5811, 3138, -24, -3178, -5828, -7587, -8214, -7614, -5833, -3131, 26, 3126, 5742,
        7493, 8155, 7606, 5852, 3136, -23, -3144, -5811, -7650, -8298, -7665, -5864, -3196, -45,
        3090, 5714, 7474, 8147, 7611, 5836, 3089, -41, -3092, -5738, -7606, -8269, -7593, -5779,
        -3136, 23, 3194, 5853, 7589, 8182, 7559, 5788, 3119, 10, -3092, -5781, -7620, -8270, -7616,
        -5819, -3163, -30, 3112, 5789, 7584, 8226, 7604, 5802, 3107, -49, -3192, -5844, -7627,
        -8234, -7597, -5805, -3148, -24, 3087, 5736, 7530, 8194, 7593, 5814, 3121, 0, -3087,
    ];
}
