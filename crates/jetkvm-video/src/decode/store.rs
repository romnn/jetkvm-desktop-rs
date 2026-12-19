//! The parameter sets of a stream, kept in fixed slots by ID, and the chain of them that a
//! picture uses.

use crate::decode::annex_b::ParameterSet;
use crate::frame::Codec;

/// A parameter set ID, or the ID one refers to, lies outside its range, or a set does not
/// exist in the stream's codec.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct OutOfRange;

/// The parameter sets a stream has carried, one raw NAL unit per ID slot.
///
/// A set replaces the one in its slot, as in the decoding process of both codecs.
pub(super) enum Store {
    H264 {
        /// SPS IDs 0 to 31.
        sequence: Vec<Option<Vec<u8>>>,
        /// PPS IDs 0 to 255.
        picture: Vec<Option<Referring>>,
    },
    H265 {
        /// VPS IDs 0 to 15.
        video: Vec<Option<Vec<u8>>>,
        /// SPS IDs 0 to 15.
        sequence: Vec<Option<Referring>>,
        /// PPS IDs 0 to 63.
        picture: Vec<Option<Referring>>,
    },
}

/// A stored parameter set that refers to another, by that one's ID.
pub(super) struct Referring {
    bytes: Vec<u8>,
    refers_to: u32,
}

impl Store {
    pub(super) fn new(codec: Codec) -> Self {
        match codec {
            Codec::H264 => Self::H264 {
                sequence: slots(32),
                picture: slots(256),
            },
            Codec::H265 => Self::H265 {
                video: slots(16),
                sequence: slots(16),
                picture: slots(64),
            },
        }
    }

    pub(super) fn codec(&self) -> Codec {
        match self {
            Self::H264 { .. } => Codec::H264,
            Self::H265 { .. } => Codec::H265,
        }
    }

    /// Stores `bytes` as `set`, replacing the set in its slot.
    ///
    /// # Errors
    ///
    /// Returns [`OutOfRange`] when the set's ID or the ID it refers to lies outside its
    /// range, or the set does not exist in the store's codec.
    pub(super) fn insert(&mut self, set: ParameterSet, bytes: &[u8]) -> Result<(), OutOfRange> {
        let bytes = bytes.to_vec();
        match (self, set) {
            (Self::H264 { sequence, .. }, ParameterSet::Sequence { id, video: None }) => {
                put(sequence, id, bytes)
            }
            (Self::H265 { video, .. }, ParameterSet::Video { id }) => put(video, id, bytes),
            (
                Self::H265 {
                    video, sequence, ..
                },
                ParameterSet::Sequence {
                    id,
                    video: Some(refers_to),
                },
            ) => {
                check_slot(video, refers_to)?;
                put(sequence, id, Referring { bytes, refers_to })
            }
            (
                Self::H264 { sequence, picture },
                ParameterSet::Picture {
                    id,
                    sequence: refers_to,
                },
            ) => {
                check_slot(sequence, refers_to)?;
                put(picture, id, Referring { bytes, refers_to })
            }
            (
                Self::H265 {
                    sequence, picture, ..
                },
                ParameterSet::Picture {
                    id,
                    sequence: refers_to,
                },
            ) => {
                check_slot(sequence, refers_to)?;
                put(picture, id, Referring { bytes, refers_to })
            }
            _ => Err(OutOfRange),
        }
    }

    /// Returns the chain of parameter sets that picture parameter set `id` selects, or
    /// `None` while a set of it has not arrived.
    ///
    /// # Errors
    ///
    /// Returns [`OutOfRange`] when `id` lies outside its range.
    pub(super) fn chain(&self, id: u32) -> Result<Option<Chain<'_>>, OutOfRange> {
        Ok(match self {
            Self::H264 { sequence, picture } => slot(picture, id)?.and_then(|picture| {
                let sequence = slot(sequence, picture.refers_to).ok()??;
                Some(Chain::H264 {
                    sequence,
                    picture: &picture.bytes,
                })
            }),
            Self::H265 {
                video,
                sequence,
                picture,
            } => slot(picture, id)?.and_then(|picture| {
                let sequence = slot(sequence, picture.refers_to).ok()??;
                let video = slot(video, sequence.refers_to).ok()??;
                Some(Chain::H265 {
                    video,
                    sequence: &sequence.bytes,
                    picture: &picture.bytes,
                })
            }),
        })
    }
}

/// Returns `count` empty slots.
fn slots<T>(count: usize) -> Vec<Option<T>> {
    std::iter::repeat_with(|| None).take(count).collect()
}

/// Puts `entry` into slot `id`.
fn put<T>(slots: &mut [Option<T>], id: u32, entry: T) -> Result<(), OutOfRange> {
    let slot = slots.get_mut(id as usize).ok_or(OutOfRange)?;
    *slot = Some(entry);
    Ok(())
}

/// Checks that `id` names one of `slots`.
fn check_slot<T>(slots: &[Option<T>], id: u32) -> Result<(), OutOfRange> {
    slot(slots, id).map(|_| ())
}

/// Returns what slot `id` holds.
fn slot<T>(slots: &[Option<T>], id: u32) -> Result<Option<&T>, OutOfRange> {
    slots.get(id as usize).map(Option::as_ref).ok_or(OutOfRange)
}

/// The parameter sets one picture uses, each a raw NAL unit.
#[derive(Clone, Copy)]
pub(super) enum Chain<'a> {
    H264 {
        sequence: &'a [u8],
        picture: &'a [u8],
    },
    H265 {
        video: &'a [u8],
        sequence: &'a [u8],
        picture: &'a [u8],
    },
}

impl<'a> Chain<'a> {
    /// Returns the sequence parameter set, which says which sequence the picture belongs to.
    #[cfg_attr(
        windows,
        expect(
            dead_code,
            reason = "Windows has one decoder, so no backend choice is kept per sequence"
        )
    )]
    pub(super) fn sequence(self) -> &'a [u8] {
        let (Self::H264 { sequence, .. } | Self::H265 { sequence, .. }) = self;
        sequence
    }

    /// Returns the sets in the order a decoder reads them, the order `CoreMedia` takes them
    /// in too.
    pub(super) fn sets(self) -> impl Iterator<Item = &'a [u8]> {
        let sets = match self {
            Self::H264 { sequence, picture } => [None, Some(sequence), Some(picture)],
            Self::H265 {
                video,
                sequence,
                picture,
            } => [Some(video), Some(sequence), Some(picture)],
        };
        sets.into_iter().flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// Stand-ins for raw NAL units; the store keeps bytes without reading them.
    const SPS: &[u8] = &[0x67, 1];
    const NEW_SPS: &[u8] = &[0x67, 2];
    const PPS: &[u8] = &[0x68, 1];
    const VPS: &[u8] = &[0x40, 1];

    fn chain_sets(store: &Store, id: u32) -> Result<Option<Vec<Vec<u8>>>, OutOfRange> {
        store
            .chain(id)
            .map(|chain| chain.map(|chain| chain.sets().map(<[u8]>::to_vec).collect()))
    }

    fn sequence(id: u32, video: Option<u32>) -> ParameterSet {
        ParameterSet::Sequence { id, video }
    }

    fn picture(id: u32, sequence: u32) -> ParameterSet {
        ParameterSet::Picture { id, sequence }
    }

    /// A PPS leads to the SPS it names, and a chain stays incomplete until both arrived.
    #[test]
    fn resolves_h264_chain() -> Result<(), OutOfRange> {
        let mut store = Store::new(Codec::H264);
        store.insert(picture(3, 7), PPS)?;
        assert_that!(chain_sets(&store, 3), eq(&Ok(None)));

        store.insert(sequence(7, None), SPS)?;
        assert_that!(
            chain_sets(&store, 3),
            eq(&Ok(Some(vec![SPS.to_vec(), PPS.to_vec()])))
        );
        // A PPS that never arrived selects no chain.
        assert_that!(chain_sets(&store, 4), eq(&Ok(None)));
        Ok(())
    }

    /// An H.265 chain runs from the PPS through its SPS to the VPS, and is ordered VPS,
    /// SPS, PPS for `CoreMedia`.
    #[test]
    fn resolves_h265_chain() -> Result<(), OutOfRange> {
        let mut store = Store::new(Codec::H265);
        store.insert(picture(0, 1), PPS)?;
        store.insert(sequence(1, Some(2)), SPS)?;
        assert_that!(chain_sets(&store, 0), eq(&Ok(None)));

        store.insert(ParameterSet::Video { id: 2 }, VPS)?;
        assert_that!(
            chain_sets(&store, 0),
            eq(&Ok(Some(vec![VPS.to_vec(), SPS.to_vec(), PPS.to_vec()])))
        );
        Ok(())
    }

    /// A set with an ID already stored replaces it, and the chain follows the new bytes.
    #[test]
    fn same_id_replaces_slot() -> Result<(), OutOfRange> {
        let mut store = Store::new(Codec::H264);
        store.insert(sequence(0, None), SPS)?;
        store.insert(picture(0, 0), PPS)?;
        store.insert(sequence(0, None), NEW_SPS)?;
        assert_that!(
            chain_sets(&store, 0),
            eq(&Ok(Some(vec![NEW_SPS.to_vec(), PPS.to_vec()])))
        );
        Ok(())
    }

    /// IDs and references beyond each kind's range, and sets the codec lacks, are
    /// malformed rather than stored.
    #[test]
    fn rejects_ids_outside_their_range() {
        let mut h264 = Store::new(Codec::H264);
        assert_that!(h264.insert(sequence(32, None), SPS), eq(Err(OutOfRange)));
        assert_that!(h264.insert(picture(256, 0), PPS), eq(Err(OutOfRange)));
        assert_that!(h264.insert(picture(0, 32), PPS), eq(Err(OutOfRange)));
        assert_that!(
            h264.insert(ParameterSet::Video { id: 0 }, VPS),
            eq(Err(OutOfRange))
        );
        assert_that!(chain_sets(&h264, 256), eq(&Err(OutOfRange)));

        let mut h265 = Store::new(Codec::H265);
        assert_that!(h265.insert(sequence(0, Some(16)), SPS), eq(Err(OutOfRange)));
        assert_that!(h265.insert(picture(64, 0), PPS), eq(Err(OutOfRange)));
        assert_that!(h265.insert(picture(0, 16), PPS), eq(Err(OutOfRange)));
        assert_that!(chain_sets(&h265, 64), eq(&Err(OutOfRange)));
    }
}
