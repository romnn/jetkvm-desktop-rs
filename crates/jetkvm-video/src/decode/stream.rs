//! Annex B access units as a hardware decoder takes them: what a unit carries, and the
//! parameter sets a decoder still lacks.
//!
//! A decoder is only ever sent whole pictures.
//! FFmpeg's H.264 decoder refuses a packet that carries parameter sets alone, so sets that
//! arrive without a picture, or with a picture the decoder skips, go in front of the next
//! picture it is sent.

use std::borrow::Cow;

use crate::frame::Codec;

/// The parts of an Annex-B access unit that steer the decoder.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct UnitInfo {
    /// The unit's parameter set NAL units (VPS, SPS and PPS), each behind a start code, or
    /// empty when it carries none.
    pub(crate) parameter_sets: Vec<u8>,
    /// The unit's sequence parameter sets alone, each behind a start code, which fix the
    /// profile and picture size a decoder must take.
    #[allow(
        dead_code,
        reason = "Linux binds its backend to the sequence; Windows reads only the other fields"
    )]
    pub(crate) sequence: Vec<u8>,
    /// Whether the unit holds a picture: any slice.
    pub(crate) picture: bool,
    /// Whether the unit holds a random-access picture: an IDR picture in H.264, an IRAP
    /// picture in H.265.
    pub(crate) random_access: bool,
}

/// The parameter sets the stream carried most recently, and whether the open decoder has
/// them.
#[derive(Debug, Default)]
pub(crate) struct ParameterSets {
    /// The sets, each behind a start code.
    sets: Vec<u8>,
    /// Whether the open decoder may lack `sets`: they arrived in a unit it was not sent,
    /// or it opened since.
    pending: bool,
}

const START_CODE: [u8; 3] = [0, 0, 1];

/// What a NAL unit means to the decoder.
#[derive(Clone, Copy, PartialEq, Eq)]
enum NalKind {
    /// A slice of a picture decoding can start at.
    RandomAccess,
    /// A slice of a picture that depends on earlier ones.
    Dependent,
    /// A sequence parameter set.
    Sequence,
    /// A video or picture parameter set.
    OtherParameters,
    /// Any other unit, such as a dependent slice or an SEI message.
    Other,
}

impl UnitInfo {
    /// Scans the NAL units of `data`, an access unit of `codec`.
    pub(crate) fn scan(codec: Codec, data: &[u8]) -> Self {
        let mut info = Self::default();
        for unit in nal_units(data) {
            let Some(&header) = unit.first() else {
                continue;
            };
            let kind = match codec {
                // nal_unit_type is the low five bits: 1 to 4 are slices of other pictures, 5 an
                // IDR slice, 7 and 8 are SPS and PPS.
                Codec::H264 => match header & 0x1f {
                    1..=4 => NalKind::Dependent,
                    5 => NalKind::RandomAccess,
                    7 => NalKind::Sequence,
                    8 => NalKind::OtherParameters,
                    _ => NalKind::Other,
                },
                // nal_unit_type is bits 1 to 6: 0 to 31 are slices, of IRAP pictures from 16
                // to 23, and 32 to 34 are VPS, SPS and PPS.
                Codec::H265 => match (header >> 1) & 0x3f {
                    16..=23 => NalKind::RandomAccess,
                    0..=15 | 24..=31 => NalKind::Dependent,
                    33 => NalKind::Sequence,
                    32 | 34 => NalKind::OtherParameters,
                    _ => NalKind::Other,
                },
            };
            if matches!(kind, NalKind::Sequence | NalKind::OtherParameters) {
                info.parameter_sets.extend_from_slice(&START_CODE);
                info.parameter_sets.extend_from_slice(unit);
            }
            if kind == NalKind::Sequence {
                info.sequence.extend_from_slice(&START_CODE);
                info.sequence.extend_from_slice(unit);
            }
            info.random_access |= kind == NalKind::RandomAccess;
            info.picture |= matches!(kind, NalKind::RandomAccess | NalKind::Dependent);
        }
        info
    }
}

impl ParameterSets {
    /// Keeps the parameter sets a unit carried, `carried` as [`UnitInfo::parameter_sets`]
    /// gives them, as the ones the decoder must have.
    pub(crate) fn record(&mut self, carried: &[u8]) {
        if !carried.is_empty() {
            self.sets.clear();
            self.sets.extend_from_slice(carried);
            self.pending = true;
        }
    }

    /// Notes that a new decoder opened, which has none of the sets yet.
    pub(crate) fn decoder_opened(&mut self) {
        self.pending = true;
    }

    /// Returns what sends the picture `data` to the decoder: the unit alone when it
    /// carries its own parameter sets or the decoder has the recorded ones, and otherwise
    /// the recorded sets followed by the unit, as one access unit.
    pub(crate) fn packet<'a>(&self, info: &UnitInfo, data: &'a [u8]) -> Cow<'a, [u8]> {
        if self.pending && info.parameter_sets.is_empty() && !self.sets.is_empty() {
            Cow::Owned([self.sets.as_slice(), data].concat())
        } else {
            Cow::Borrowed(data)
        }
    }

    /// Notes that the decoder took a packet from [`Self::packet`], and with it the sets.
    pub(crate) fn delivered(&mut self) {
        self.pending = false;
    }
}

/// Splits Annex-B `data` into its NAL units, without their start codes.
///
/// A three-byte start code ends a unit.
/// Zeros before it belong to the byte stream, such as the first byte of a four-byte start
/// code, since a NAL unit never ends in a zero byte.
fn nal_units(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut rest = data;
    std::iter::from_fn(move || {
        loop {
            let start = find_start_code(rest)?;
            let body = rest.get(start + START_CODE.len()..)?;
            let end = find_start_code(body).unwrap_or(body.len());
            let (unit, next) = body.split_at(end);
            rest = next;
            let length = unit
                .iter()
                .rposition(|&byte| byte != 0)
                .map_or(0, |last| last + 1);
            let (unit, _) = unit.split_at(length);
            if !unit.is_empty() {
                return Some(unit);
            }
        }
    })
}

fn find_start_code(data: &[u8]) -> Option<usize> {
    data.windows(START_CODE.len())
        .position(|window| window == START_CODE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// An H.265 IDR access unit yields its VPS, SPS and PPS with start codes and counts as
    /// random access, while a trailing picture yields neither.
    #[test]
    fn h265_units_yield_parameter_sets_and_random_access() {
        // VPS (type 32), SPS (33), PPS (34), then an IDR_W_RADL slice (19).
        let idr = [
            0, 0, 0, 1, 0x40, 0x01, 0xaa, //
            0, 0, 0, 1, 0x42, 0x01, 0xbb, //
            0, 0, 1, 0x44, 0x01, 0xcc, //
            0, 0, 1, 0x26, 0x01, 0xdd, 0xee,
        ];
        assert_that!(
            UnitInfo::scan(Codec::H265, &idr),
            eq(&UnitInfo {
                parameter_sets: vec![
                    0, 0, 1, 0x40, 0x01, 0xaa, //
                    0, 0, 1, 0x42, 0x01, 0xbb, //
                    0, 0, 1, 0x44, 0x01, 0xcc,
                ],
                sequence: vec![0, 0, 1, 0x42, 0x01, 0xbb],
                picture: true,
                random_access: true,
            })
        );

        // A TRAIL_R slice (type 1) depends on earlier pictures.
        let trailing = [0, 0, 0, 1, 0x02, 0x01, 0xdd];
        assert_that!(
            UnitInfo::scan(Codec::H265, &trailing),
            eq(&UnitInfo {
                picture: true,
                ..UnitInfo::default()
            })
        );
    }

    /// An H.264 PPS on its own is a parameter set without a picture.
    #[test]
    fn h264_parameter_set_without_picture_is_not_random_access() {
        let pps_only = [0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80];
        assert_that!(
            UnitInfo::scan(Codec::H264, &pps_only),
            eq(&UnitInfo {
                parameter_sets: vec![0, 0, 1, 0x68, 0xce, 0x3c, 0x80],
                sequence: Vec::new(),
                picture: false,
                random_access: false,
            })
        );

        // An IDR slice (type 5) is random access.
        let idr = [0, 0, 1, 0x65, 0x88];
        assert_that!(UnitInfo::scan(Codec::H264, &idr).random_access, eq(true));
    }

    /// Parameter sets that came without a picture go in front of the next picture, until
    /// the decoder took them; a unit with its own sets goes alone.
    #[test]
    fn parameter_sets_ride_with_the_next_picture() {
        let sps_pps = [0, 0, 1, 0x67, 0x42, 0, 0, 1, 0x68, 0xce];
        let idr = [0, 0, 1, 0x65, 0x88];
        let next = [0, 0, 1, 0x41, 0x9a];
        let mut sets = ParameterSets::default();

        // The sets arrive alone, so the next picture carries them.
        let carried = UnitInfo::scan(Codec::H264, &sps_pps);
        assert_that!(carried.picture, eq(false));
        sets.record(&carried.parameter_sets);
        let packet = sets.packet(&UnitInfo::scan(Codec::H264, &idr), &idr);
        assert_that!(packet.as_ref(), eq(&[sps_pps.as_slice(), &idr].concat()));

        // Once the decoder took them, pictures go alone.
        sets.delivered();
        let packet = sets.packet(&UnitInfo::scan(Codec::H264, &next), &next);
        assert_that!(packet.as_ref(), eq(&next));

        // A new decoder gets them again with its first picture.
        sets.decoder_opened();
        let packet = sets.packet(&UnitInfo::scan(Codec::H264, &idr), &idr);
        assert_that!(packet.as_ref(), eq(&[sps_pps.as_slice(), &idr].concat()));

        // A unit that carries its own sets goes as it is.
        let whole = [sps_pps.as_slice(), &idr].concat();
        let info = UnitInfo::scan(Codec::H264, &whole);
        sets.record(&info.parameter_sets);
        assert_that!(sets.packet(&info, &whole).as_ref(), eq(&whole));
    }
}
