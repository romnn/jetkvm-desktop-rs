//! Annex B access units as a decoder that is sent whole pictures takes them.
//!
//! The stream's parameter sets go into the store every platform keeps them in, by ID.
//! A picture goes to the decoder behind the chain of sets it uses whenever the decoder was
//! not sent that chain last: after it opened, and after a set of the chain changed.
//! Chain and picture travel in one packet, as FFmpeg's H.264 decoder refuses a packet of
//! parameter sets alone, so a picture never reaches a decoder without the sets it uses.

use std::borrow::Cow;

use crate::decode::DecodeError;
use crate::decode::annex_b::{self, FirstSlice, Nal, START_CODE};
use crate::decode::store::{Chain, OutOfRange, Store};
use crate::frame::Codec;

/// The parameter sets of a stream of one codec, and the chain the open decoder was sent.
pub(crate) struct Feed {
    store: Store,
    /// The chain the open decoder was last sent, each set a raw NAL unit; empty while it
    /// was sent none.
    sent: Vec<Vec<u8>>,
}

impl Feed {
    pub(crate) fn new(codec: Codec) -> Self {
        Self {
            store: Store::new(codec),
            sent: Vec::new(),
        }
    }

    pub(crate) fn codec(&self) -> Codec {
        self.store.codec()
    }

    /// Keeps the parameter sets of `data`, an access unit, and returns the first slice of
    /// the picture it holds, or `None` when it holds no coded samples.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError::MalformedStream`] when a NAL unit header ends early or names
    /// an ID outside its range, and [`DecodeError::PartialPicture`] when the unit holds
    /// slices of a picture without its first.
    pub(crate) fn take_in(&mut self, data: &[u8]) -> Result<Option<FirstSlice>, DecodeError> {
        let codec = self.codec();
        let mut first_slice = None;
        let mut slices = false;
        for unit in annex_b::nal_units(data) {
            match annex_b::parse(codec, unit).ok_or(DecodeError::MalformedStream)? {
                Nal::ParameterSet(set) => self.store.insert(set, unit).map_err(malformed)?,
                Nal::FirstSlice(slice) => {
                    first_slice.get_or_insert(slice);
                }
                Nal::Slice => slices = true,
                Nal::Other => {}
            }
        }
        match first_slice {
            None if slices => Err(DecodeError::PartialPicture),
            first_slice => Ok(first_slice),
        }
    }

    /// Returns the chain of parameter sets the picture of `slice` uses.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError::MissingParameterSets`] while a set of the chain has not
    /// arrived, and [`DecodeError::MalformedStream`] when the slice names an ID outside its
    /// range.
    pub(crate) fn chain(&self, slice: FirstSlice) -> Result<Chain<'_>, DecodeError> {
        self.store
            .chain(slice.picture_parameter_set)
            .map_err(malformed)?
            .ok_or(DecodeError::MissingParameterSets)
    }

    /// Notes that a new decoder opened, which was sent no parameter sets.
    pub(crate) fn decoder_opened(&mut self) {
        self.sent.clear();
    }

    /// Returns what sends the picture of `data`, whose first slice is `slice`, to the
    /// decoder, which counts as sent the picture's chain from then on.
    ///
    /// That is the unit as it is when the decoder was sent the same chain last, and
    /// otherwise the chain followed by the unit's NAL units other than parameter sets.
    /// A decoder that fails to take the packet is closed, and the next one opened starts
    /// with none sent.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Self::chain`].
    pub(crate) fn packet<'a>(
        &mut self,
        slice: FirstSlice,
        data: &'a [u8],
    ) -> Result<Cow<'a, [u8]>, DecodeError> {
        let chain = self.chain(slice)?;
        if self.sent.iter().map(Vec::as_slice).eq(chain.sets()) {
            return Ok(Cow::Borrowed(data));
        }
        let codec = self.codec();
        let mut packet = Vec::with_capacity(data.len() + 256);
        let picture = annex_b::nal_units(data)
            .filter(|unit| !matches!(annex_b::parse(codec, unit), Some(Nal::ParameterSet(_))));
        for unit in chain.sets().chain(picture) {
            packet.extend_from_slice(&START_CODE);
            packet.extend_from_slice(unit);
        }
        let sent = chain.sets().map(<[u8]>::to_vec).collect();
        self.sent = sent;
        Ok(Cow::Owned(packet))
    }
}

fn malformed(OutOfRange: OutOfRange) -> DecodeError {
    DecodeError::MalformedStream
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    // An H.264 SPS 0, a PPS 0 of SPS 0, an IDR slice and a trailing slice using PPS 0: the
    // slices' `first_mb_in_slice` is `1` (0), their `slice_type` `1` (0), their PPS `1` (0).
    const SPS: [u8; 9] = [0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1f, 0x80];
    const NEW_SPS: [u8; 9] = [0, 0, 0, 1, 0x67, 0x42, 0x00, 0x28, 0x80];
    const PPS: [u8; 6] = [0, 0, 1, 0x68, 0xce, 0x38];
    const IDR: [u8; 6] = [0, 0, 1, 0x65, 0xe0, 0x84];
    const TRAILING: [u8; 6] = [0, 0, 1, 0x41, 0xe0, 0x9a];

    fn unit(parts: &[&[u8]]) -> Vec<u8> {
        parts.concat()
    }

    /// What `feed` sends for `data`, or `None` when it holds no picture.
    fn send(feed: &mut Feed, data: &[u8]) -> Result<Option<Vec<u8>>, DecodeError> {
        let Some(slice) = feed.take_in(data)? else {
            return Ok(None);
        };
        Ok(Some(feed.packet(slice, data)?.into_owned()))
    }

    /// Sets that arrive in separate units go in front of the first picture a decoder is
    /// sent, in decoding order, with start codes and without the picture's own copy of a
    /// set; later pictures go as they are.
    #[test]
    fn a_new_decoder_gets_the_whole_chain_with_its_first_picture() -> googletest::Result<()> {
        let mut feed = Feed::new(Codec::H264);
        feed.decoder_opened();
        assert_that!(send(&mut feed, &SPS)?, none());
        let first = send(&mut feed, &unit(&[&PPS, &IDR]))?;
        let chain = unit(&[&[0, 0, 1], &SPS[4..], &PPS, &IDR]);
        assert_that!(first, some(eq(&chain)));
        assert_that!(send(&mut feed, &TRAILING)?, some(eq(&TRAILING.to_vec())));

        // The next decoder starts without, so it gets the chain again.
        feed.decoder_opened();
        let restart = send(&mut feed, &IDR)?;
        assert_that!(restart, some(eq(&chain)));
        Ok(())
    }

    /// A set of the chain that changes goes to the decoder with the next picture, while a
    /// unit that repeats the sets the decoder has goes as it is.
    #[test]
    fn a_changed_set_goes_with_the_next_picture() -> googletest::Result<()> {
        let mut feed = Feed::new(Codec::H264);
        feed.decoder_opened();
        send(&mut feed, &unit(&[&SPS, &PPS, &IDR]))?;
        let repeated = unit(&[&SPS, &PPS, &IDR]);
        assert_that!(send(&mut feed, &repeated)?, some(eq(&repeated)));

        assert_that!(send(&mut feed, &NEW_SPS)?, none());
        let changed = send(&mut feed, &TRAILING)?;
        let expected = unit(&[&[0, 0, 1], &NEW_SPS[4..], &PPS, &TRAILING]);
        assert_that!(changed, some(eq(&expected)));
        Ok(())
    }

    /// A picture whose chain has not arrived in full cannot be sent.
    #[test]
    fn a_picture_without_its_sets_is_refused() -> googletest::Result<()> {
        let mut feed = Feed::new(Codec::H264);
        let data = unit(&[&PPS, &IDR]);
        let refused = feed
            .take_in(&data)?
            .map(|slice| feed.packet(slice, &data).map(Cow::into_owned));
        assert_that!(
            refused,
            some(err(predicate(|err: &DecodeError| matches!(
                err,
                DecodeError::MissingParameterSets
            ))))
        );
        Ok(())
    }
}
