//! The NAL units of H.264 and H.265 access units in Annex B format.
//!
//! Annex B separates NAL units with start codes, the bytes `00 00 01`, optionally after
//! further zero bytes.
//! The platform decoders that take length-prefixed units, or that need to know where a
//! keyframe starts, split access units here.

use crate::frame::Codec;

/// What a NAL unit holds, as far as a decoder needs to know.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NalKind {
    /// A parameter set: an H.264 SPS or PPS, or an H.265 VPS, SPS or PPS.
    ParameterSet,
    /// A slice of a picture that decoding can start from: an H.264 IDR picture, or an
    /// H.265 IRAP picture (IDR, CRA or BLA).
    RandomAccess,
    /// Anything else, such as other slices or SEI messages.
    Other,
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
            if let Some(&header) = bytes.first() {
                return Some(NalUnit {
                    kind: kind(self.codec, header),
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

/// Classifies a NAL unit by the first byte of its header.
fn kind(codec: Codec, header: u8) -> NalKind {
    match codec {
        // H.264 7.3.1: the type is the low five bits.
        Codec::H264 => match header & 0x1F {
            7 | 8 => NalKind::ParameterSet,
            5 => NalKind::RandomAccess,
            _ => NalKind::Other,
        },
        // H.265 7.3.1.2: the type is the six bits after the forbidden zero bit.
        Codec::H265 => match (header >> 1) & 0x3F {
            32..=34 => NalKind::ParameterSet,
            16..=21 => NalKind::RandomAccess,
            _ => NalKind::Other,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    fn units(codec: Codec, data: &[u8]) -> Vec<NalUnit<'_>> {
        NalUnits::new(codec, data).collect()
    }

    /// An H.264 keyframe access unit: SPS and PPS behind four-byte start codes, then an
    /// IDR slice behind a three-byte one.
    #[test]
    fn splits_h264_keyframe() {
        let data = [
            0, 0, 0, 1, 0x67, 0x42, 0x0A, //
            0, 0, 0, 1, 0x68, 0xCE, //
            0, 0, 1, 0x65, 0x88, 0x84,
        ];
        assert_that!(
            units(Codec::H264, &data),
            elements_are![
                eq(&NalUnit {
                    kind: NalKind::ParameterSet,
                    bytes: &[0x67, 0x42, 0x0A],
                }),
                eq(&NalUnit {
                    kind: NalKind::ParameterSet,
                    bytes: &[0x68, 0xCE],
                }),
                eq(&NalUnit {
                    kind: NalKind::RandomAccess,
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

    /// The H.265 types of VPS, SPS and PPS, an IDR and a CRA slice, and a trailing slice.
    #[test]
    fn classifies_h265_units() {
        let data = [
            0, 0, 0, 1, 0x40, 0x01, //
            0, 0, 0, 1, 0x42, 0x01, //
            0, 0, 0, 1, 0x44, 0x01, //
            0, 0, 1, 0x26, 0x01, //
            0, 0, 1, 0x2A, 0x01, //
            0, 0, 1, 0x02, 0x01,
        ];
        let kinds: Vec<NalKind> = units(Codec::H265, &data)
            .iter()
            .map(|unit| unit.kind)
            .collect();
        assert_that!(
            kinds,
            elements_are![
                eq(&NalKind::ParameterSet),
                eq(&NalKind::ParameterSet),
                eq(&NalKind::ParameterSet),
                eq(&NalKind::RandomAccess),
                eq(&NalKind::RandomAccess),
                eq(&NalKind::Other),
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
}
