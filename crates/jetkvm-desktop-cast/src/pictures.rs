//! The pictures for a TV, in the form it can start at.

use std::collections::BTreeMap;

use tokio::sync::{mpsc, watch};

use crate::{Codec, Fed, Picture};

/// The pictures from the feed, and the parameter sets they build on.
pub(crate) struct Pictures {
    fed: mpsc::Receiver<Fed<Picture>>,
    /// The codec of the newest one.
    pub(crate) codec: watch::Sender<Option<Codec>>,
    sets: ParameterSets,
    /// The number of the picture that follows on the last one from the feed.
    next: u64,
}

impl Pictures {
    pub(crate) fn new(fed: mpsc::Receiver<Fed<Picture>>) -> Self {
        Self {
            fed,
            codec: watch::Sender::new(None),
            sets: ParameterSets::default(),
            next: 0,
        }
    }

    /// Takes the next picture from the feed, which is left out unless it is sent.
    pub(crate) async fn next(&mut self) -> Unit {
        let Some(Fed {
            number,
            item: picture,
        }) = self.fed.recv().await
        else {
            // Whoever feeds it is gone, and the thread about to end.
            return std::future::pending().await;
        };
        let after_drop = number != self.next;
        self.next = number + 1;
        let changed = self.codec.send_if_modified(|codec| {
            let known = codec.replace(picture.codec);
            known != Some(picture.codec)
        });
        if changed {
            self.sets = ParameterSets::default();
        }
        Unit {
            slices: self.sets.take_in(&picture.data, picture.codec),
            picture,
            after_drop,
        }
    }

    /// Returns the newest H.264 sequence parameter set, which describes the pictures.
    pub(crate) fn h264_format(&self) -> Option<&[u8]> {
        let ParameterSets(sets) = &self.sets;
        sets.get(&7).map(Vec::as_slice)
    }

    /// Returns the keyframe with `slices` behind the newest parameter sets.
    pub(crate) fn keyframe(&self, slices: &[u8]) -> Vec<u8> {
        self.sets.keyframe(slices)
    }
}

/// The next unit from the feed.
pub(crate) struct Unit {
    pub(crate) picture: Picture,
    /// Where its first slice begins, unless it has none and shows nothing.
    pub(crate) slices: Option<usize>,
    /// Whether the feed left out the one before, as it does while the thread is behind.
    pub(crate) after_drop: bool,
}

/// The start code in front of each unit.
const START: [u8; 4] = [0, 0, 0, 1];

/// The newest parameter sets of the video, by the type of their units.
///
/// Moonlight takes a picture for a keyframe only when it begins with its parameter sets, and
/// when the first datagram also holds the start of the picture itself.
/// They may arrive as a unit of their own before the keyframe, and some encoders put a delimiter
/// in front, or a long note about themselves in between.
#[derive(Debug, Default)]
struct ParameterSets(BTreeMap<u8, Vec<u8>>);

impl ParameterSets {
    /// Takes in the sets of an access unit, and returns where the header of its first slice is,
    /// or `None` when it has no picture.
    fn take_in(&mut self, unit: &[u8], codec: Codec) -> Option<usize> {
        // Start codes also come without the first zero.
        let next = |from: usize| {
            let mut runs = unit.get(from..)?.windows(3);
            Some(from + runs.position(|bytes| bytes == [0, 0, 1])? + 3)
        };
        let mut newest = BTreeMap::<u8, Vec<u8>>::new();
        let mut start = next(0);
        let slices = loop {
            let Some(begin) = start else {
                break None;
            };
            let header = unit.get(begin).copied().unwrap_or(0);
            let (kind, sets, pictures) = match codec {
                Codec::H264 => (header & 0x1f, 7..=8, 1..=5),
                Codec::H265 => (header >> 1 & 0x3f, 32..=34, 0..=31),
            };
            if pictures.contains(&kind) {
                break Some(begin);
            }
            start = next(begin);
            if sets.contains(&kind) {
                let end = start.map_or(unit.len(), |next| next - 3);
                let set = newest.entry(kind).or_default();
                set.extend(START);
                set.extend(unit.get(begin..end).unwrap_or_default());
                // The first zero of a longer start code, which no unit ends with.
                while set.pop_if(|last| *last == 0).is_some() {}
            }
        };
        self.0.extend(newest);
        slices
    }

    /// Returns the keyframe with `slices` as Moonlight needs it.
    fn keyframe(&self, slices: &[u8]) -> Vec<u8> {
        let mut unit = self.0.values().flatten().copied().collect::<Vec<_>>();
        unit.extend(START);
        unit.extend(slices);
        unit
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// Takes in `units`, and returns the last one as a keyframe.
    fn keyframe(units: &[&[u8]], codec: Codec) -> Option<Vec<u8>> {
        let mut sets = ParameterSets::default();
        let slices = units.iter().map(|unit| sets.take_in(unit, codec));
        let start = slices.last()??;
        Some(sets.keyframe(units.last()?.get(start..)?))
    }

    /// What an encoder adds before a keyframe's picture goes, apart from the parameter sets, and
    /// every unit in front has a long start code.
    #[test]
    fn a_keyframe_begins_with_its_parameter_sets_and_its_picture() {
        // A delimiter, two parameter sets, a note, and two slices.
        let h265 = [
            0, 0, 0, 1, 0x46, 1, 0x50, 0, 0, 0, 1, 0x40, 1, 7, 0, 0, 1, 0x42, 1, 8, 0, 0, 1, 0x4e,
            1, 5, 5, 0, 0, 1, 0x28, 1, 9, 0, 0, 0, 1, 0x28, 1, 9,
        ];
        let plain = [
            0, 0, 0, 1, 0x40, 1, 7, 0, 0, 0, 1, 0x42, 1, 8, 0, 0, 0, 1, 0x28, 1, 9, 0, 0, 0, 1,
            0x28, 1, 9,
        ];
        assert_that!(keyframe(&[&h265], Codec::H265), some(eq(&plain)));
        assert_that!(keyframe(&[&plain], Codec::H265), some(eq(&plain)));

        let h264 = [
            0, 0, 1, 9, 0xf0, 0, 0, 1, 0x67, 1, 0, 0, 1, 0x68, 2, 0, 0, 1, 6, 5, 0, 0, 1, 0x65, 3,
        ];
        let plain = [
            0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68, 2, 0, 0, 0, 1, 0x65, 3,
        ];
        assert_that!(keyframe(&[&h264], Codec::H264), some(eq(&plain)));
    }

    /// The parameter sets may come before the keyframe, and a new one replaces only its own kind.
    #[test]
    fn a_keyframe_gets_the_newest_parameter_sets() {
        let sets = [0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68, 2];
        let newer = [0, 0, 0, 1, 0x68, 4];
        let picture = [0, 0, 0, 1, 0x65, 3];
        assert_that!(
            keyframe(&[&sets, &newer, &picture], Codec::H264),
            some(eq(&[
                0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68, 4, 0, 0, 0, 1, 0x65, 3
            ]))
        );
        // Without a slice there is nothing to show.
        assert_that!(keyframe(&[&picture, &sets], Codec::H264), none());
        assert_that!(keyframe(&[&[]], Codec::H264), none());
    }
}
