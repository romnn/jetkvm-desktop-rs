//! The NAL units of Annex B access units, and the few header fields the decoder follows.
//!
//! Annex B separates NAL units with start codes, the bytes `00 00 01`, optionally after
//! further zero bytes.
//! The decoder reads the IDs and references of parameter sets, and from the first slice of
//! each picture the picture parameter set it uses, to know which sets are active.
//!
//! No crate reads only these.
//! `h264-reader` for H.264 and `hevc_parser` for H.265 read whole parameter sets and slice headers
//! for them, which takes 10 to 100 times as long, and `hevc_parser` fails on streams that FFmpeg
//! decodes.
//! The tests compare the fields with FFmpeg's reading of the same units.

use crate::frame::Codec;

/// What one NAL unit means to the decoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Nal {
    /// A parameter set, which the decoder keeps rather than sends with the picture.
    ParameterSet(ParameterSet),
    /// The first slice of a picture.
    FirstSlice(FirstSlice),
    /// Any other unit of a picture's coded samples, such as a later slice, which goes with
    /// the picture as it is.
    Slice,
    /// A unit that holds no coded samples of the picture, such as an SEI message or a unit of
    /// a further H.265 layer, which goes with the picture as it is.
    Other,
}

/// A parameter set's ID and the ID of the set it refers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ParameterSet {
    /// An H.265 video parameter set.
    Video { id: u32 },
    /// A sequence parameter set, which in H.265 refers to a video parameter set.
    Sequence { id: u32, video: Option<u32> },
    /// A picture parameter set, which refers to a sequence parameter set.
    Picture { id: u32, sequence: u32 },
}

/// The fields of a picture's first slice that select its parameter sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FirstSlice {
    /// The ID of the picture parameter set the picture uses.
    pub(super) picture_parameter_set: u32,
    /// What the picture depends on.
    pub(super) kind: PictureKind,
}

/// What a picture depends on, relative to the random-access picture before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PictureKind {
    /// Decoding can start here: an H.264 IDR picture, or an H.265 IDR, CRA or BLA picture.
    RandomAccess,
    /// An H.265 RASL picture, which leads its random-access picture in output order and may
    /// refer to pictures from before it, so a decoder that started at that picture skips it.
    SkippedLeading,
    /// An H.265 RADL picture, which leads its random-access picture in output order and
    /// refers only to it and its other such pictures.
    DecodableLeading,
    /// Any other picture.
    Trailing,
}

impl FirstSlice {
    /// Whether decoding can start at this picture.
    pub(super) fn random_access(self) -> bool {
        self.kind == PictureKind::RandomAccess
    }
}

/// Returns the NAL units in `data`, without start codes, skipping bytes before the first
/// start code and empty units.
pub(super) fn nal_units(data: &[u8]) -> NalUnits<'_> {
    NalUnits { rest: data }
}

/// An iterator over the NAL units of an Annex B access unit.
pub(super) struct NalUnits<'a> {
    rest: &'a [u8],
}

impl<'a> Iterator for NalUnits<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<&'a [u8]> {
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
                return Some(bytes);
            }
        }
    }
}

/// The bytes in front of every NAL unit.
pub(super) const START_CODE: [u8; 3] = [0, 0, 1];

/// Returns where the first start code in `data` begins, found with memchr's vectorized
/// search, since a keyframe is a megabyte to scan.
fn find_start_code(data: &[u8]) -> Option<usize> {
    memchr::memmem::find(data, &START_CODE)
}

/// Reads what the non-empty NAL unit `unit` of `codec` means, or returns `None` when a
/// header it reads ends early.
pub(super) fn parse(codec: Codec, unit: &[u8]) -> Option<Nal> {
    let header = *unit.first()?;
    match codec {
        // H.264 7.3.1: a one-byte header whose low five bits are the type.
        Codec::H264 => {
            let mut reader = BitReader::new(unit.get(1..)?);
            match header & 0x1F {
                // 7.3.2.1.1: profile_idc, eight constraint and reserved bits and level_idc
                // come before seq_parameter_set_id.
                7 => {
                    reader.skip(24)?;
                    let id = reader.unsigned_exp_golomb()?;
                    Some(Nal::ParameterSet(ParameterSet::Sequence {
                        id,
                        video: None,
                    }))
                }
                // 7.3.2.2: pic_parameter_set_id, then seq_parameter_set_id.
                8 => picture_parameter_set(&mut reader),
                // 7.3.3: first_mb_in_slice and slice_type come before pic_parameter_set_id.
                kind @ (1 | 5) => {
                    if reader.unsigned_exp_golomb()? != 0 {
                        return Some(Nal::Slice);
                    }
                    reader.unsigned_exp_golomb()?;
                    Some(Nal::FirstSlice(FirstSlice {
                        picture_parameter_set: reader.unsigned_exp_golomb()?,
                        kind: if kind == 5 {
                            PictureKind::RandomAccess
                        } else {
                            PictureKind::Trailing
                        },
                    }))
                }
                // Table 7-1: the slice data partitions of a picture.
                2..=4 => Some(Nal::Slice),
                _ => Some(Nal::Other),
            }
        }
        // H.265 7.3.1.2: a two-byte header whose type is the six bits after the forbidden
        // zero bit, before the six bits of nuh_layer_id.
        Codec::H265 => {
            let layer = (header & 1) << 5 | *unit.get(1)? >> 3;
            // Layer 0 is a whole stream by itself, and all that the decoder shows.
            // Further layers have parameter sets of their own, some in the form of annex F.
            if layer != 0 {
                return Some(Nal::Other);
            }
            let mut reader = BitReader::new(unit.get(2..)?);
            match (header >> 1) & 0x3F {
                // 7.3.2.1: vps_video_parameter_set_id is the first four bits.
                32 => Some(Nal::ParameterSet(ParameterSet::Video {
                    id: reader.bits(4)?,
                })),
                // 7.3.2.2.1: the VPS ID, the sub-layer count and the nesting flag, then the
                // profile, tier and level before sps_seq_parameter_set_id.
                33 => {
                    let video = reader.bits(4)?;
                    let max_sub_layers_minus1 = reader.bits(3)?;
                    reader.skip(1)?;
                    skip_profile_tier_level(&mut reader, max_sub_layers_minus1)?;
                    Some(Nal::ParameterSet(ParameterSet::Sequence {
                        id: reader.unsigned_exp_golomb()?,
                        video: Some(video),
                    }))
                }
                // 7.3.2.3.1: pps_pic_parameter_set_id, then pps_seq_parameter_set_id.
                34 => picture_parameter_set(&mut reader),
                // 7.3.6.1: first_slice_segment_in_pic_flag, no_output_of_prior_pics_flag in
                // IRAP pictures, then slice_pic_parameter_set_id.
                kind @ 0..=31 => {
                    if reader.bits(1)? == 0 {
                        return Some(Nal::Slice);
                    }
                    if (16..=23).contains(&kind) {
                        reader.skip(1)?;
                    }
                    Some(Nal::FirstSlice(FirstSlice {
                        picture_parameter_set: reader.unsigned_exp_golomb()?,
                        kind: match kind {
                            16..=21 => PictureKind::RandomAccess,
                            6 | 7 => PictureKind::DecodableLeading,
                            8 | 9 => PictureKind::SkippedLeading,
                            _ => PictureKind::Trailing,
                        },
                    }))
                }
                _ => Some(Nal::Other),
            }
        }
    }
}

/// Reads a picture parameter set, which in both codecs starts with its ID and the ID of its
/// sequence parameter set.
fn picture_parameter_set(reader: &mut BitReader<'_>) -> Option<Nal> {
    let id = reader.unsigned_exp_golomb()?;
    let sequence = reader.unsigned_exp_golomb()?;
    Some(Nal::ParameterSet(ParameterSet::Picture { id, sequence }))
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
        reader.skip(2 * (8 - max_sub_layers_minus1))?;
    }
    // Each sub-layer profile takes 88 bits, and each sub-layer level 8.
    reader.skip(88 * profile_present + 8 * level_present)
}

/// Reads bits, most significant first, from the payload of a NAL unit, leaving out its
/// emulation prevention bytes, the `03` in each `00 00 03`.
struct BitReader<'a> {
    /// The bytes not loaded yet.
    rest: &'a [u8],
    /// The byte being read.
    current: u8,
    /// How many bits of `current` are still unread.
    unread: u8,
    /// How many zero bytes were loaded in a row.
    zeros: u8,
}

impl<'a> BitReader<'a> {
    fn new(payload: &'a [u8]) -> Self {
        Self {
            rest: payload,
            current: 0,
            unread: 0,
            zeros: 0,
        }
    }

    fn bit(&mut self) -> Option<u32> {
        if self.unread == 0 {
            let (&byte, rest) = self.rest.split_first()?;
            self.rest = rest;
            let byte = if self.zeros >= 2 && byte == 3 {
                let (&byte, rest) = self.rest.split_first()?;
                self.rest = rest;
                self.zeros = 0;
                byte
            } else {
                byte
            };
            self.zeros = if byte == 0 {
                self.zeros.saturating_add(1)
            } else {
                0
            };
            self.current = byte;
            self.unread = 8;
        }
        self.unread -= 1;
        Some(u32::from((self.current >> self.unread) & 1))
    }

    fn skip(&mut self, count: u32) -> Option<()> {
        (0..count).try_for_each(|_| self.bit().map(|_| ()))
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
    use super::PictureKind::{DecodableLeading, RandomAccess, SkippedLeading, Trailing};
    use super::*;
    use googletest::prelude::*;

    fn units(data: &[u8]) -> Vec<Vec<u8>> {
        nal_units(data).map(<[u8]>::to_vec).collect()
    }

    fn parsed(codec: Codec, data: &[u8]) -> Vec<Option<Nal>> {
        nal_units(data).map(|unit| parse(codec, unit)).collect()
    }

    /// An H.264 keyframe access unit: SPS 0 and PPS 0 behind four-byte start codes, then
    /// the first slice of an IDR picture using PPS 0 behind a three-byte one.
    #[test]
    fn reads_h264_keyframe() {
        let data = [
            0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1F, 0x80, //
            0, 0, 0, 1, 0x68, 0xCE, //
            0, 0, 1, 0x65, 0x88, 0x84,
        ];
        assert_that!(
            units(&data),
            elements_are![
                eq(&vec![0x67, 0x42, 0x00, 0x1F, 0x80]),
                eq(&vec![0x68, 0xCE]),
                eq(&vec![0x65, 0x88, 0x84]),
            ]
        );
        assert_that!(
            parsed(Codec::H264, &data),
            elements_are![
                some(eq(&Nal::ParameterSet(ParameterSet::Sequence {
                    id: 0,
                    video: None,
                }))),
                some(eq(&Nal::ParameterSet(ParameterSet::Picture {
                    id: 0,
                    sequence: 0,
                }))),
                some(eq(&Nal::FirstSlice(FirstSlice {
                    picture_parameter_set: 0,
                    kind: PictureKind::RandomAccess,
                }))),
            ]
        );
    }

    /// The zero byte after the first slice belongs to the next four-byte start code, while
    /// the `00 00 03` inside the slice is an emulation prevention sequence, not a start code.
    #[test]
    fn keeps_unit_bytes_intact() {
        let data = [0, 0, 1, 0x41, 0, 0, 3, 1, 0x80, 0, 0, 0, 1, 0x41, 0x9A];
        assert_that!(
            units(&data),
            elements_are![eq(&vec![0x41, 0, 0, 3, 1, 0x80]), eq(&vec![0x41, 0x9A]),]
        );
    }

    /// Bytes before the first start code, empty units and trailing zeros yield nothing.
    #[test]
    fn skips_garbage_and_empty_units() {
        assert_that!(nal_units(&[]).count(), eq(0));
        assert_that!(nal_units(&[0x65, 0x88]).count(), eq(0));
        assert_that!(nal_units(&[0, 0, 1, 0, 0, 1, 0, 0, 0]).count(), eq(0));
        assert_that!(
            units(&[7, 0, 0, 1, 0, 0, 1, 0x09, 0xF0, 0, 0]),
            elements_are![eq(&vec![0x09, 0xF0])]
        );
    }

    /// H.264 parameter set IDs and references from Exp-Golomb codes of several lengths.
    #[test]
    fn reads_h264_parameter_sets() {
        // SPS: profile 100, constraint byte, level 40, then Exp-Golomb `00101` for ID 4.
        let sps = [0, 0, 1, 0x67, 0x64, 0x00, 0x28, 0b0010_1000];
        // PPS: Exp-Golomb `0001001` for ID 8, then `00101` for SPS 4.
        let pps = [0, 0, 1, 0x68, 0b0001_0010, 0b0101_0000];
        assert_that!(
            parsed(Codec::H264, &sps),
            elements_are![some(eq(&Nal::ParameterSet(ParameterSet::Sequence {
                id: 4,
                video: None,
            })))]
        );
        assert_that!(
            parsed(Codec::H264, &pps),
            elements_are![some(eq(&Nal::ParameterSet(ParameterSet::Picture {
                id: 8,
                sequence: 4,
            })))]
        );
    }

    /// The reader leaves out an emulation prevention byte among the bits it reads.
    #[test]
    fn skips_emulation_prevention_while_reading() {
        // SPS with profile 0 and constraint 0, so the encoder inserted a `03` after them,
        // then level 0x01 and Exp-Golomb `011` for ID 2.
        let sps = [0, 0, 1, 0x67, 0x00, 0x00, 0x03, 0x01, 0b0110_0000];
        assert_that!(
            parsed(Codec::H264, &sps),
            elements_are![some(eq(&Nal::ParameterSet(ParameterSet::Sequence {
                id: 2,
                video: None,
            })))]
        );
    }

    /// A parameter set that ends before its ID cannot be read.
    #[test]
    fn truncated_parameter_set_is_unreadable() {
        let sps = [0, 0, 1, 0x67, 0x64, 0x00];
        assert_that!(parsed(Codec::H264, &sps), elements_are![none()]);
    }

    /// Only an H.264 slice with `first_mb_in_slice` 0 starts a picture; a non-IDR first
    /// slice is not a random-access point.
    #[test]
    fn reads_h264_slices() {
        // Non-IDR slice: first_mb_in_slice `1` (0), slice_type `011` (2), PPS `010` (1).
        let first = [0, 0, 1, 0x41, 0b1011_0100];
        // Non-IDR slice: first_mb_in_slice `010` (1).
        let later = [0, 0, 1, 0x41, 0b0101_0000];
        assert_that!(
            parsed(Codec::H264, &first),
            elements_are![some(eq(&Nal::FirstSlice(FirstSlice {
                picture_parameter_set: 1,
                kind: PictureKind::Trailing,
            })))]
        );
        assert_that!(
            parsed(Codec::H264, &later),
            elements_are![some(eq(&Nal::Slice))]
        );
    }

    /// H.265 VPS 3, an SPS with one sub-layer and one with sub-layer profile and level
    /// present, and PPS 5 of SPS 2.
    #[test]
    fn reads_h265_parameter_sets() {
        // VPS: ID 3 in the first four bits.
        let vps = [0, 0, 1, 0x40, 0x01, 0x3C, 0xFF];

        // SPS: VPS ID 3, no extra sub-layers, nesting 1, 96 bits of profile, tier and
        // level, then Exp-Golomb `011` for ID 2.
        let mut single = vec![0, 0, 1, 0x42, 0x01, 0b0011_0001];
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

        // PPS: Exp-Golomb `00110` for ID 5, then `011` for SPS 2.
        let pps = [0, 0, 1, 0x44, 0x01, 0b0011_0011];

        assert_that!(
            parsed(Codec::H265, &vps),
            elements_are![some(eq(&Nal::ParameterSet(ParameterSet::Video { id: 3 })))]
        );
        assert_that!(
            parsed(Codec::H265, &single),
            elements_are![some(eq(&Nal::ParameterSet(ParameterSet::Sequence {
                id: 2,
                video: Some(3),
            })))]
        );
        assert_that!(
            parsed(Codec::H265, &layered),
            elements_are![some(eq(&Nal::ParameterSet(ParameterSet::Sequence {
                id: 3,
                video: Some(0),
            })))]
        );
        assert_that!(
            parsed(Codec::H265, &pps),
            elements_are![some(eq(&Nal::ParameterSet(ParameterSet::Picture {
                id: 5,
                sequence: 2,
            })))]
        );
    }

    /// An H.265 IRAP slice carries `no_output_of_prior_pics_flag` before its PPS ID, and a
    /// trailing picture's first slice does not.
    #[test]
    fn reads_h265_slices() {
        // IDR_W_RADL: first slice `1`, no_output_of_prior_pics `0`, PPS `011` (2).
        let idr = [0, 0, 1, 0x26, 0x01, 0b1001_1000];
        // TRAIL_R: first slice `1`, PPS `011` (2).
        let trailing = [0, 0, 1, 0x02, 0x01, 0b1011_0000];
        // TRAIL_R: a later slice segment.
        let later = [0, 0, 1, 0x02, 0x01, 0b0100_0000];
        assert_that!(
            parsed(Codec::H265, &idr),
            elements_are![some(eq(&Nal::FirstSlice(FirstSlice {
                picture_parameter_set: 2,
                kind: PictureKind::RandomAccess,
            })))]
        );
        assert_that!(
            parsed(Codec::H265, &trailing),
            elements_are![some(eq(&Nal::FirstSlice(FirstSlice {
                picture_parameter_set: 2,
                kind: PictureKind::Trailing,
            })))]
        );
        assert_that!(
            parsed(Codec::H265, &later),
            elements_are![some(eq(&Nal::Slice))]
        );
    }

    /// Data partitions hold a picture's coded samples, and SEI messages none.
    #[test]
    fn tells_coded_samples_from_other_units() {
        // H.264 slice data partition A, and an SEI message.
        let partition = [0, 0, 1, 0x02, 0x80];
        let h264_sei = [0, 0, 1, 0x06, 0x05];
        // H.265 prefix SEI message.
        let h265_sei = [0, 0, 1, 0x4e, 0x01, 0x05];
        assert_that!(
            parsed(Codec::H264, &partition),
            elements_are![some(eq(&Nal::Slice))]
        );
        assert_that!(
            parsed(Codec::H264, &h264_sei),
            elements_are![some(eq(&Nal::Other))]
        );
        assert_that!(
            parsed(Codec::H265, &h265_sei),
            elements_are![some(eq(&Nal::Other))]
        );
    }

    /// Checks that `unit`, the start of a NAL unit up to the last byte the reader needs, reads
    /// as `nal`.
    ///
    /// Without its end it reads the same or not at all, and no changed bit stops the reader.
    #[track_caller]
    fn assert_reads(codec: Codec, unit: &[u8], nal: Nal) {
        assert_eq!(parse(codec, unit), Some(nal), "{unit:02x?}");
        for length in 1..unit.len() {
            let read = parse(codec, &unit[..length]);
            assert!(
                read.is_none_or(|read| read == nal),
                "{length} bytes of {unit:02x?} read as {read:?}"
            );
        }
        for bit in 0..unit.len() * 8 {
            let mut changed = unit.to_vec();
            changed[bit / 8] ^= 0x80 >> (bit % 8);
            parse(codec, &changed);
        }
    }

    fn video(id: u32) -> Nal {
        Nal::ParameterSet(ParameterSet::Video { id })
    }

    fn sequence(id: u32, video: Option<u32>) -> Nal {
        Nal::ParameterSet(ParameterSet::Sequence { id, video })
    }

    fn picture(id: u32, sequence: u32) -> Nal {
        Nal::ParameterSet(ParameterSet::Picture { id, sequence })
    }

    fn first_slice(picture_parameter_set: u32, kind: PictureKind) -> Nal {
        Nal::FirstSlice(FirstSlice {
            picture_parameter_set,
            kind,
        })
    }

    /// The reader agrees with FFmpeg 9.1, whose reading of each stream this command shows:
    ///
    /// ```text
    /// ffmpeg -loglevel trace -i <stream> -c copy -bsf:v trace_headers -f null -
    /// ```
    #[test]
    fn reads_h264_as_ffmpeg_does() {
        let reads = |unit: &[u8], nal| assert_reads(Codec::H264, unit, nal);

        // libx264, with a B-frame that nothing refers to, and four slices.
        reads(&[0x67, 0x64, 0x00, 0x0A, 0xAC], sequence(0, None));
        reads(&[0x68, 0xEB], picture(0, 0));
        reads(&[0x65, 0x88, 0x84], first_slice(0, RandomAccess));
        reads(&[0x41, 0x9A], first_slice(0, Trailing));
        reads(&[0x01, 0x9E], first_slice(0, Trailing));
        reads(&[0x65, 0x00, 0x20, 0x48], Nal::Slice);
        reads(&[0x06], Nal::Other);

        // libx264, told to give its parameter sets the ID 17.
        reads(&[0x67, 0x64, 0x00, 0x0D, 0x09, 0x2C], sequence(17, None));
        reads(&[0x68, 0x09, 0x04, 0xAB], picture(17, 17));
        reads(&[0x65, 0x88, 0x09, 0x04], first_slice(17, RandomAccess));
        reads(&[0x41, 0x98, 0x24], first_slice(17, Trailing));

        // OS Services, with NVENC.
        reads(&[0x65, 0xB8], first_slice(0, RandomAccess));
        reads(&[0x61, 0xE0], first_slice(0, Trailing));

        // OS Services, with OpenH264, which cuts a picture into slices.
        reads(&[0x67, 0x4D, 0x4C, 0x2A, 0x8C], sequence(0, None));
        reads(&[0x65, 0x00, 0x0B, 0x40, 0xB8], Nal::Slice);

        // `FM1_BT_B` of FFmpeg's conformance samples.
        reads(&[0x65, 0xB3, 0x04], first_slice(5, RandomAccess));
        reads(&[0x41, 0xC4, 0x15], first_slice(7, Trailing));
    }

    /// The same for H.265, with the same command.
    #[test]
    fn reads_h265_as_ffmpeg_does() {
        let reads = |unit: &[u8], nal| assert_reads(Codec::H265, unit, nal);

        // libx265, with B-frames, open and closed groups of pictures, and four slices.
        reads(&[0x40, 0x01, 0x0C], video(0));
        reads(
            &[
                0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03, 0x00,
                0x00, 0x03, 0x00, 0x1E, 0xA0,
            ],
            sequence(0, Some(0)),
        );
        reads(&[0x44, 0x01, 0xC1], picture(0, 0));
        reads(&[0x26, 0x01, 0xAF], first_slice(0, RandomAccess));
        reads(&[0x28, 0x01, 0xAF], first_slice(0, RandomAccess));
        reads(&[0x2A, 0x01, 0xAC], first_slice(0, RandomAccess));
        reads(&[0x10, 0x01, 0xE1], first_slice(0, SkippedLeading));
        reads(&[0x12, 0x01, 0xE2], first_slice(0, SkippedLeading));
        reads(&[0x00, 0x01, 0xE0], first_slice(0, Trailing));
        reads(&[0x02, 0x01, 0xD0], first_slice(0, Trailing));
        reads(&[0x28, 0x01, 0x24], Nal::Slice);
        reads(&[0x4E, 0x01], Nal::Other);

        // libx265, with three temporal layers.
        reads(
            &[
                0x42, 0x01, 0x04, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03, 0x00,
                0x00, 0x03, 0x00, 0x3F, 0x00, 0x00, 0xA0,
            ],
            sequence(0, Some(0)),
        );
        reads(&[0x04, 0x03, 0xE0], first_slice(0, Trailing));

        // OS Services, with NVENC at 3840x2160.
        reads(
            &[
                0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03, 0x00,
                0x00, 0x03, 0x00, 0x99, 0xA0,
            ],
            sequence(0, Some(0)),
        );

        // `VPSID_A`, `SLIST_B`, `PPS_A` and `NUT_A` of FFmpeg's conformance samples, with other
        // IDs, decodable leading pictures, and the three kinds of BLA pictures.
        reads(&[0x40, 0x01, 0x4C], video(4));
        reads(
            &[
                0x42, 0x01, 0x44, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03,
                0x00, 0x00, 0x03, 0x00, 0x5D, 0x00, 0x00, 0xA0,
            ],
            sequence(0, Some(4)),
        );
        reads(
            &[
                0x42, 0x01, 0x01, 0x01, 0xE0, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03,
                0x00, 0x00, 0x03, 0x00, 0x78, 0x48,
            ],
            sequence(1, Some(0)),
        );
        reads(&[0x44, 0x01, 0x10, 0x81], picture(7, 1));
        reads(&[0x44, 0x01, 0x02, 0x04], picture(63, 0));
        reads(&[0x00, 0x01, 0x83, 0xF8], first_slice(62, Trailing));
        reads(&[0x0C, 0x01, 0x88], first_slice(7, DecodableLeading));
        reads(&[0x0E, 0x01, 0x97], first_slice(4, DecodableLeading));
        reads(&[0x20, 0x01, 0xAC], first_slice(0, RandomAccess));
        reads(&[0x22, 0x01, 0xAF], first_slice(0, RandomAccess));
        reads(&[0x24, 0x01, 0xAF], first_slice(0, RandomAccess));

        // `SLPPLP_A` of the same samples, with a profile and a level for each temporal layer.
        reads(
            &[
                0x42, 0x01, 0x04, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03,
                0x00, 0x00, 0x03, 0x00, 0x5D, 0xF0, 0x00, 0x01, 0x40, 0x00, 0x00, 0x03, 0x00, 0x00,
                0x03, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x3F, 0x01, 0x40, 0x00, 0x00, 0x03,
                0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x5A, 0xA0,
            ],
            sequence(0, Some(0)),
        );
    }

    /// The second layer of `MVHEVCS_B`, a conformance sample with a picture for each eye, is no
    /// part of the picture, and its sequence parameter set has another form than the first's.
    #[test]
    fn leaves_out_further_h265_layers() {
        // The parameter sets and the first slice of an IDR picture.
        let sequence = [0x42, 0x09, 0x0E, 0x85, 0x92, 0x46, 0xD9, 0xED, 0xA8, 0x18];
        let picture = [0x44, 0x09, 0x48, 0x5F, 0x58, 0x13, 0x50, 0x0A];
        let slice = [0x26, 0x09, 0x90, 0x80];
        for unit in [&sequence[..], &picture, &slice] {
            assert_reads(Codec::H265, unit, Nal::Other);
        }
    }

    /// Any header in front of the largest and the smallest numbers is read or refused.
    #[cfg_attr(
        miri,
        ignore = "it reads too many units for Miri, and none with unsafe code"
    )]
    #[test]
    fn no_header_stops_the_reader() {
        for header in 0..=u16::MAX {
            for rest in [0x00, 0xFF] {
                let mut unit = [rest; 34];
                unit[..2].copy_from_slice(&header.to_be_bytes());
                parse(Codec::H264, &unit);
                parse(Codec::H265, &unit);
            }
        }
    }

    /// Behind a start code, whatever zeros and further start codes follow, a unit holds none of
    /// them.
    #[test]
    fn units_end_before_the_next_start_code() {
        // Six bytes, each one of four, which two bits of `choices` pick.
        for choices in 0..1 << 12 {
            let mut data = START_CODE.to_vec();
            data.extend((0..6).map(|place| [0, 1, 3, 0x42][choices >> (2 * place) & 3]));
            for unit in nal_units(&data) {
                assert!(find_start_code(unit).is_none(), "{data:02x?}");
                assert_ne!(unit.last(), Some(&0), "{data:02x?}");
            }
        }
    }
}
