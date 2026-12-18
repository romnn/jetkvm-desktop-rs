//! The NAL units of H.264 and H.265 access units in Annex B format.
//!
//! Annex B separates NAL units with start codes, the bytes `00 00 01`, optionally after
//! further zero bytes.
//! Decoders that take length-prefixed units and keep the parameter sets themselves, such as
//! VideoToolbox, split access units and identify parameter sets here.

use crate::frame::Codec;

/// What a NAL unit holds, as far as a decoder needs to know.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NalKind {
    /// A parameter set.
    ParameterSet {
        /// Which parameter set it is.
        kind: ParameterSetKind,
        /// The ID the set declares, which later sets of its kind with the same ID replace,
        /// or `None` when the set ends before its ID.
        id: Option<u32>,
    },
    /// Anything else, such as slices or SEI messages.
    Other,
}

/// The kinds of parameter set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParameterSetKind {
    /// An H.265 video parameter set (VPS).
    Video,
    /// A sequence parameter set (SPS).
    Sequence,
    /// A picture parameter set (PPS).
    Picture,
}

/// One NAL unit, without its start code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NalUnit<'a> {
    /// What the unit holds.
    pub kind: NalKind,
    /// The unit's bytes from its header on, with emulation prevention bytes left in place.
    pub bytes: &'a [u8],
}

/// An iterator over the NAL units of an Annex B access unit, from
/// [`AccessUnit::nal_units`](crate::frame::AccessUnit::nal_units).
///
/// Bytes before the first start code are skipped, and so are empty units.
#[derive(Debug, Clone)]
pub struct NalUnits<'a> {
    codec: Codec,
    rest: &'a [u8],
}

impl<'a> NalUnits<'a> {
    /// Returns an iterator over the NAL units in `data`, which holds `codec`.
    pub(crate) fn new(codec: Codec, data: &'a [u8]) -> Self {
        Self { codec, rest: data }
    }
}

impl<'a> Iterator for NalUnits<'a> {
    type Item = NalUnit<'a>;

    fn next(&mut self) -> Option<NalUnit<'a>> {
        loop {
            let start = find_start_code(self.rest)?;
            let after = self.rest.get(start + START_CODE.len()..)?;
            let end = find_start_code(after).unwrap_or(after.len());
            let (unit, rest) = after.split_at_checked(end)?;
            self.rest = rest;
            // A NAL unit never ends in a zero byte, so trailing zeros belong to the next
            // start code, as in a four-byte `00 00 00 01`.
            let length = unit
                .iter()
                .rposition(|&byte| byte != 0)
                .map_or(0, |last| last + 1);
            let bytes = unit.get(..length).unwrap_or_default();
            if !bytes.is_empty() {
                return Some(NalUnit {
                    kind: kind(self.codec, bytes),
                    bytes,
                });
            }
        }
    }
}

const START_CODE: [u8; 3] = [0, 0, 1];

fn find_start_code(data: &[u8]) -> Option<usize> {
    data.windows(START_CODE.len())
        .position(|window| window == START_CODE)
}

/// Classifies the non-empty NAL unit `bytes` by its header, reading the ID of a parameter
/// set.
fn kind(codec: Codec, bytes: &[u8]) -> NalKind {
    let parameter_set = |kind, header_length| NalKind::ParameterSet {
        kind,
        id: bytes
            .get(header_length..)
            .and_then(|payload| parameter_set_id(codec, kind, &unescape(payload))),
    };
    let header = bytes.first().copied().unwrap_or_default();
    match codec {
        // H.264 7.3.1: a one-byte header whose low five bits are the type.
        Codec::H264 => match header & 0x1F {
            7 => parameter_set(ParameterSetKind::Sequence, 1),
            8 => parameter_set(ParameterSetKind::Picture, 1),
            _ => NalKind::Other,
        },
        // H.265 7.3.1.2: a two-byte header whose type is the six bits after the forbidden
        // zero bit.
        Codec::H265 => match (header >> 1) & 0x3F {
            32 => parameter_set(ParameterSetKind::Video, 2),
            33 => parameter_set(ParameterSetKind::Sequence, 2),
            34 => parameter_set(ParameterSetKind::Picture, 2),
            _ => NalKind::Other,
        },
    }
}

/// Reads the ID at the start of a parameter set's payload, without its emulation
/// prevention bytes.
fn parameter_set_id(codec: Codec, kind: ParameterSetKind, payload: &[u8]) -> Option<u32> {
    let mut reader = BitReader::new(payload);
    match (codec, kind) {
        // H.264 7.3.2.1.1: profile_idc, eight constraint and reserved bits and level_idc
        // come before seq_parameter_set_id.
        (Codec::H264, ParameterSetKind::Sequence) => {
            reader.skip(24)?;
            reader.unsigned_exp_golomb()
        }
        // H.264 7.3.2.2 and H.265 7.3.2.3.1: the PPS starts with its ID.
        (Codec::H264 | Codec::H265, ParameterSetKind::Picture) => reader.unsigned_exp_golomb(),
        // H.265 7.3.2.1: vps_video_parameter_set_id is the first four bits.
        (Codec::H265, ParameterSetKind::Video) => reader.bits(4),
        // H.265 7.3.2.2.1: the VPS ID, the sub-layer count and the nesting flag, then the
        // profile, tier and level before sps_seq_parameter_set_id.
        (Codec::H265, ParameterSetKind::Sequence) => {
            reader.skip(4)?;
            let max_sub_layers_minus1 = reader.bits(3)?;
            reader.skip(1)?;
            skip_profile_tier_level(&mut reader, max_sub_layers_minus1)?;
            reader.unsigned_exp_golomb()
        }
        // H.264 has no video parameter set.
        (Codec::H264, ParameterSetKind::Video) => None,
    }
}

/// Skips an H.265 `profile_tier_level(1, max_sub_layers_minus1)`, 7.3.3.
fn skip_profile_tier_level(reader: &mut BitReader<'_>, max_sub_layers_minus1: u32) -> Option<()> {
    // The general profile, its flags and the general level take 96 bits.
    reader.skip(96)?;
    let mut profile_present = 0;
    let mut level_present = 0;
    for _ in 0..max_sub_layers_minus1 {
        profile_present += reader.bits(1)?;
        level_present += reader.bits(1)?;
    }
    if max_sub_layers_minus1 > 0 {
        // Two reserved bits for each of the eight sub-layer slots without flags.
        reader.skip(2 * (8 - max_sub_layers_minus1 as usize))?;
    }
    // Each sub-layer profile takes 88 bits, and each sub-layer level 8.
    reader.skip(88 * profile_present as usize + 8 * level_present as usize)
}

/// Returns `payload` without the emulation prevention bytes, the `03` in each `00 00 03`.
fn unescape(payload: &[u8]) -> Vec<u8> {
    let mut unescaped = Vec::with_capacity(payload.len());
    let mut zeros = 0;
    for &byte in payload {
        if zeros >= 2 && byte == 3 {
            zeros = 0;
            continue;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        unescaped.push(byte);
    }
    unescaped
}

/// Reads bits, most significant first, from a byte slice.
struct BitReader<'a> {
    bytes: &'a [u8],
    /// The index of the next bit.
    position: usize,
}

impl<'a> BitReader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, position: 0 }
    }

    fn skip(&mut self, count: usize) -> Option<()> {
        let position = self.position + count;
        if position > self.bytes.len() * 8 {
            return None;
        }
        self.position = position;
        Some(())
    }

    fn bit(&mut self) -> Option<u32> {
        let byte = self.bytes.get(self.position / 8)?;
        let bit = (byte >> (7 - self.position % 8)) & 1;
        self.position += 1;
        Some(u32::from(bit))
    }

    /// Reads `count` bits, at most 32, as an unsigned number.
    fn bits(&mut self, count: u32) -> Option<u32> {
        (0..count).try_fold(0, |value: u32, _| Some((value << 1) | self.bit()?))
    }

    /// Reads an unsigned Exp-Golomb number, as H.264 9.1 and H.265 9.2 define it.
    fn unsigned_exp_golomb(&mut self) -> Option<u32> {
        let mut leading_zeros = 0;
        while self.bit()? == 0 {
            leading_zeros += 1;
            if leading_zeros > 31 {
                return None;
            }
        }
        let suffix = self.bits(leading_zeros)?;
        u32::try_from((1_u64 << leading_zeros) - 1 + u64::from(suffix)).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    fn units(codec: Codec, data: &[u8]) -> Vec<NalUnit<'_>> {
        NalUnits::new(codec, data).collect()
    }

    fn sequence(id: u32) -> NalKind {
        NalKind::ParameterSet {
            kind: ParameterSetKind::Sequence,
            id: Some(id),
        }
    }

    fn picture(id: u32) -> NalKind {
        NalKind::ParameterSet {
            kind: ParameterSetKind::Picture,
            id: Some(id),
        }
    }

    /// An H.264 keyframe access unit: SPS 0 and PPS 0 behind four-byte start codes, then
    /// an IDR slice behind a three-byte one.
    #[test]
    fn splits_h264_keyframe() {
        let data = [
            0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1F, 0x80, //
            0, 0, 0, 1, 0x68, 0xCE, //
            0, 0, 1, 0x65, 0x88, 0x84,
        ];
        assert_that!(
            units(Codec::H264, &data),
            elements_are![
                eq(&NalUnit {
                    kind: sequence(0),
                    bytes: &[0x67, 0x42, 0x00, 0x1F, 0x80],
                }),
                eq(&NalUnit {
                    kind: picture(0),
                    bytes: &[0x68, 0xCE],
                }),
                eq(&NalUnit {
                    kind: NalKind::Other,
                    bytes: &[0x65, 0x88, 0x84],
                }),
            ]
        );
    }

    /// The zero byte after the first slice belongs to the next four-byte start code, while
    /// the `00 00 03` inside the slice is an emulation prevention sequence, not a start code.
    #[test]
    fn keeps_unit_bytes_intact() {
        let data = [0, 0, 1, 0x41, 0, 0, 3, 1, 0x80, 0, 0, 0, 1, 0x41, 0x9A];
        assert_that!(
            units(Codec::H264, &data),
            elements_are![
                eq(&NalUnit {
                    kind: NalKind::Other,
                    bytes: &[0x41, 0, 0, 3, 1, 0x80],
                }),
                eq(&NalUnit {
                    kind: NalKind::Other,
                    bytes: &[0x41, 0x9A],
                }),
            ]
        );
    }

    /// Bytes before the first start code, empty units and trailing zeros yield nothing.
    #[test]
    fn skips_garbage_and_empty_units() {
        assert_that!(units(Codec::H264, &[]), is_empty());
        assert_that!(units(Codec::H264, &[0x65, 0x88]), is_empty());
        assert_that!(units(Codec::H264, &[0, 0, 1, 0, 0, 1, 0, 0, 0]), is_empty());
        assert_that!(
            units(Codec::H264, &[7, 0, 0, 1, 0, 0, 1, 0x09, 0xF0, 0, 0]),
            elements_are![eq(&NalUnit {
                kind: NalKind::Other,
                bytes: &[0x09, 0xF0],
            })]
        );
    }

    /// The IDs of H.264 parameter sets, from Exp-Golomb codes of several lengths.
    #[test]
    fn reads_h264_parameter_set_ids() {
        // SPS: profile 100, constraint byte, level 40, then Exp-Golomb `00101` for ID 4.
        let sps = [0, 0, 1, 0x67, 0x64, 0x00, 0x28, 0b0010_1000];
        // PPS: Exp-Golomb `0001001` for ID 8.
        let pps = [0, 0, 1, 0x68, 0b0001_0011, 0x80];
        assert_that!(units(Codec::H264, &sps)[0].kind, eq(sequence(4)));
        assert_that!(units(Codec::H264, &pps)[0].kind, eq(picture(8)));
    }

    /// An emulation prevention byte inside the bits before the ID is removed first.
    #[test]
    fn reads_ids_after_emulation_prevention() {
        // SPS with profile 0 and constraint 0, so the encoder inserted a `03` after them,
        // then level 0x01 and Exp-Golomb `011` for ID 2.
        let sps = [0, 0, 1, 0x67, 0x00, 0x00, 0x03, 0x01, 0b0110_0000];
        assert_that!(units(Codec::H264, &sps)[0].kind, eq(sequence(2)));
    }

    /// A parameter set that ends before its ID has none.
    #[test]
    fn truncated_parameter_set_has_no_id() {
        let sps = [0, 0, 1, 0x67, 0x64, 0x00];
        assert_that!(
            units(Codec::H264, &sps)[0].kind,
            eq(NalKind::ParameterSet {
                kind: ParameterSetKind::Sequence,
                id: None,
            })
        );
    }

    /// H.265 VPS 3, an SPS with one sub-layer and one with sub-layer profile and level
    /// present, and PPS 5.
    #[test]
    fn reads_h265_parameter_set_ids() {
        // VPS: ID 3 in the first four bits.
        let vps = [0, 0, 1, 0x40, 0x01, 0x3C, 0xFF];

        // SPS: VPS ID 0, no extra sub-layers, nesting 1, 96 bits of profile, tier and
        // level, then Exp-Golomb `011` for ID 2.
        let mut single = vec![0, 0, 1, 0x42, 0x01, 0b0000_0001];
        single.extend([0x11; 12]);
        single.push(0b0110_0000);

        // SPS: VPS ID 0, one extra sub-layer, nesting 1, and 96 bits of general profile,
        // tier and level.
        let mut layered = vec![0, 0, 1, 0x42, 0x01, 0b0000_0011];
        layered.extend([0x11; 12]);
        // Flags `11`, then fourteen reserved zero bits: 16 bits.
        layered.extend([0b1100_0000, 0x00]);
        // 88 + 8 bits of sub-layer profile and level.
        layered.extend([0x22; 12]);
        // Exp-Golomb `00100` for ID 3.
        layered.push(0b0010_0000);

        // PPS: Exp-Golomb `00110` for ID 5.
        let pps = [0, 0, 1, 0x44, 0x01, 0b0011_0000];

        assert_that!(
            units(Codec::H265, &vps)[0].kind,
            eq(NalKind::ParameterSet {
                kind: ParameterSetKind::Video,
                id: Some(3),
            })
        );
        assert_that!(units(Codec::H265, &single)[0].kind, eq(sequence(2)));
        assert_that!(units(Codec::H265, &layered)[0].kind, eq(sequence(3)));
        assert_that!(units(Codec::H265, &pps)[0].kind, eq(picture(5)));
    }

    /// An H.265 IDR slice is an ordinary unit, not a parameter set.
    #[test]
    fn slices_are_other_units() {
        let idr = [0, 0, 1, 0x26, 0x01, 0xAF];
        assert_that!(units(Codec::H265, &idr)[0].kind, eq(NalKind::Other));
    }
}
