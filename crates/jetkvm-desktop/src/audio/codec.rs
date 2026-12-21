//! Decodes the device's G.722 and PCMU packets to samples in `-1.0..1.0`.

use std::sync::LazyLock;

use jetkvm_desktop_client::audio::AudioCodec;
use nanoaudio_g722::G722Decoder;

/// The decoder of one stream; G.722 keeps state from packet to packet.
#[derive(Debug)]
pub enum Decoder {
    /// G.722 at 64 kbit/s, the device's only rate.
    G722(Box<G722Decoder>),
    /// G.711 μ-law, which has no state.
    Pcmu,
}

impl Decoder {
    pub fn new(codec: AudioCodec) -> Self {
        match codec {
            AudioCodec::G722 => Self::G722(Box::default()),
            AudioCodec::Pcmu => Self::Pcmu,
        }
    }

    pub fn codec(&self) -> AudioCodec {
        match self {
            Self::G722(_) => AudioCodec::G722,
            Self::Pcmu => AudioCodec::Pcmu,
        }
    }

    /// Decodes `payload` and appends its samples to `samples`.
    pub fn decode(&mut self, payload: &[u8], samples: &mut Vec<f32>) {
        match self {
            Self::G722(decoder) => {
                for &byte in payload {
                    let [first, second] = decoder.decode_byte(byte);
                    samples.extend([pcm(first), pcm(second)]);
                }
            }
            Self::Pcmu => samples.extend(payload.iter().map(|&byte| pcm(ulaw(byte)))),
        }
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
            .map(|sample| {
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
