//! Splits encoded pictures into the encrypted datagrams Moonlight puts together again.
//!
//! A picture and the header before it are cut into shards of equal size.
//! Up to four blocks of shards each get parity shards, computed over the whole of each shard
//! with its headers, from which the TV restores as many lost ones.
//! Every shard is then encrypted into a datagram of its own.

use std::collections::HashMap;

use aws_lc_rs::aead::{AES_128_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use fec_rs::ReedSolomon;

/// The encryption's part of a datagram: its nonce, the picture's number and the tag.
const PREFIX: usize = NONCE + 4 + TAG;
const NONCE: usize = 12;
const TAG: usize = 16;
/// An RTP header and four empty bytes.
const RTP_HEADER: usize = 16;
/// The header with the shard's place in its picture.
const PLACE_HEADER: usize = 16;
/// The header before each picture.
const PICTURE_HEADER: usize = 8;

/// The most shards of a block, parity included.
const BLOCK_SHARDS: usize = 255;
/// The most blocks of a picture.
const BLOCKS: usize = 4;
/// Parity shards per 100 data shards.
const PARITY_PERCENT: usize = 20;

/// The flags of a shard: it carries a picture, and is its block's last or first.
const PICTURE: u8 = 1;
const LAST: u8 = 2;
const FIRST: u8 = 4;

/// The smallest and largest packets a TV may ask for: what fits an Ethernet frame, and
/// enough to carry a picture at all.
pub(crate) const PACKET_SIZES: std::ops::RangeInclusive<usize> = 256..=1392;

/// Why a picture cannot be sent.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum PacketError {
    /// The picture has more bytes than the protocol can number.
    #[error("the picture is too large to send")]
    TooLarge,
    /// The encryption or the parity failed.
    #[error("encoding the packets failed")]
    Encode,
}

/// A picture to send.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Payload<'a> {
    /// The access unit.
    pub(crate) data: &'a [u8],
    pub(crate) keyframe: bool,
    /// When it was received, on the 90 kHz clock of the stream.
    pub(crate) timestamp: u32,
}

/// The datagrams of one stream, which numbers them.
pub(crate) struct Packetizer {
    /// The bytes of a picture in each shard.
    shard_payload: usize,
    /// The parity shards the TV wants at least for each block.
    minimum_parity: usize,
    key: LessSafeKey,
    /// How many datagrams the key has encrypted, which no two may share.
    sealed: u64,
    /// The parity codes in use, by the number of data and parity shards.
    codes: HashMap<(usize, usize), ReedSolomon>,
    picture: u32,
    sequence: u32,
}

impl Packetizer {
    /// Starts the stream of a TV that wants packets of `packet_size` bytes, one of the
    /// [`PACKET_SIZES`].
    pub(crate) fn new(key: &[u8; 16], packet_size: usize, minimum_parity: usize) -> Option<Self> {
        let key = UnboundKey::new(&AES_128_GCM, key).ok()?;
        Some(Self {
            shard_payload: packet_size - PLACE_HEADER,
            minimum_parity,
            key: LessSafeKey::new(key),
            sealed: 0,
            codes: HashMap::new(),
            picture: 0,
            sequence: 0,
        })
    }

    /// Returns the datagrams of the next picture.
    pub(crate) fn picture(&mut self, payload: Payload<'_>) -> Result<Vec<Vec<u8>>, PacketError> {
        let length = PICTURE_HEADER + payload.data.len();
        let data_shards = length.div_ceil(self.shard_payload);
        let per_block = BLOCK_SHARDS * 100 / (100 + PARITY_PERCENT);
        // The largest pictures give up parity for data.
        let blocks = data_shards.div_ceil(per_block).min(BLOCKS);
        if data_shards > BLOCKS * BLOCK_SHARDS {
            return Err(PacketError::TooLarge);
        }
        self.picture = self.picture.wrapping_add(1);
        let last_length = length - (data_shards - 1) * self.shard_payload;
        let header = picture_header(payload.keyframe, last_length)?;
        // The first shard holds the header too.
        let room = self.shard_payload - PICTURE_HEADER;
        let (first, rest) = payload.data.split_at(room.min(payload.data.len()));
        let first = [&header, first].concat();
        let mut pieces = std::iter::once(first.as_slice()).chain(rest.chunks(self.shard_payload));

        let mut datagrams = Vec::with_capacity(data_shards + data_shards.div_ceil(4) + BLOCKS);
        // Blocks differ by one shard at most, so each protects the picture as well.
        let (even, larger) = (data_shards / blocks, data_shards % blocks);
        for block in 0..blocks {
            let data = even + usize::from(block < larger);
            let (parity, percent) = parity_shards(data, self.minimum_parity);
            let place = Place {
                picture: self.picture,
                block,
                blocks,
                data,
                percent,
            };
            let first = datagrams.len();
            for index in 0..data {
                let mut datagram = self.datagram(payload.timestamp);
                place.write(&mut datagram, index, self.sequence)?;
                let piece = pieces.next().unwrap_or_default();
                if let Some(slot) = payload_mut(&mut datagram).get_mut(..piece.len()) {
                    slot.copy_from_slice(piece);
                }
                self.sequence = self.sequence.wrapping_add(1);
                datagrams.push(datagram);
            }
            datagrams.resize_with(first + data + parity, || self.datagram(payload.timestamp));
            let shards = datagrams.get_mut(first..).unwrap_or_default();
            self.add_parity(shards, data, parity)?;
            for (index, datagram) in shards.iter_mut().enumerate().skip(data) {
                // The parity covers the headers too, and the TV reads these fields from the
                // parity shards themselves.
                place.write_parity(datagram, index, self.sequence)?;
                self.sequence = self.sequence.wrapping_add(1);
            }
            for datagram in shards {
                self.seal(datagram)?;
            }
        }
        Ok(datagrams)
    }

    /// An empty datagram with an RTP header, room for its encryption, and nothing sealed yet.
    fn datagram(&self, timestamp: u32) -> Vec<u8> {
        let mut datagram = vec![0; PREFIX + RTP_HEADER + PLACE_HEADER + self.shard_payload];
        if let Some(shard) = datagram.get_mut(PREFIX..)
            && let Some((kind, rest)) = shard.split_at_mut_checked(4)
            && let Some(time) = rest.first_chunk_mut()
        {
            kind.copy_from_slice(&[0x90, 0, 0, 0]);
            *time = timestamp.to_be_bytes();
        }
        datagram
    }

    fn add_parity(
        &mut self,
        shards: &mut [Vec<u8>],
        data: usize,
        parity: usize,
    ) -> Result<(), PacketError> {
        if parity == 0 {
            return Ok(());
        }
        let code = match self.codes.entry((data, parity)) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(ReedSolomon::new(data, parity).map_err(|_| PacketError::Encode)?)
            }
        };
        let mut shards: Vec<_> = shards
            .iter_mut()
            .filter_map(|datagram| datagram.get_mut(PREFIX..))
            .collect();
        code.encode(&mut shards).map_err(|_| PacketError::Encode)
    }

    /// Encrypts a datagram in place, and puts what decrypts it in front.
    fn seal(&mut self, datagram: &mut [u8]) -> Result<(), PacketError> {
        let mut nonce = [0; NONCE];
        let (counter, side) = nonce.split_at_mut(8);
        counter.copy_from_slice(&self.sealed.to_le_bytes());
        side.copy_from_slice(&[0, 0, 0, b'V']);
        self.sealed += 1;
        let (prefix, shard) = datagram
            .split_at_mut_checked(PREFIX)
            .ok_or(PacketError::Encode)?;
        let tag = self
            .key
            .seal_in_place_separate_tag(Nonce::assume_unique_for_key(nonce), Aad::empty(), shard)
            .map_err(|_| PacketError::Encode)?;
        let written = [&nonce, self.picture.to_le_bytes().as_slice(), tag.as_ref()].concat();
        prefix.copy_from_slice(&written);
        Ok(())
    }
}

/// The part of a datagram that carries the picture.
fn payload_mut(datagram: &mut [u8]) -> &mut [u8] {
    datagram
        .get_mut(PREFIX + RTP_HEADER + PLACE_HEADER..)
        .unwrap_or_default()
}

fn picture_header(keyframe: bool, last_length: usize) -> Result<[u8; PICTURE_HEADER], PacketError> {
    let last_length = u32::try_from(last_length).map_err(|_| PacketError::TooLarge)?;
    let [a, b, c, d] = last_length.to_le_bytes();
    // Its version, two bytes for how long the computer took, which nothing needs, and its kind.
    Ok([1, 0, 0, if keyframe { 2 } else { 1 }, a, b, c, d])
}

/// Returns how many parity shards a block of `data` shards gets, and the percentage from which
/// the TV computes the same number, rounding up.
fn parity_shards(data: usize, minimum: usize) -> (usize, usize) {
    let room = BLOCK_SHARDS - data;
    let least = minimum.saturating_sub(1) * 100 / data + 1;
    let percent = PARITY_PERCENT.max(least).min(room * 100 / data).min(255);
    ((data * percent).div_ceil(100), percent)
}

/// Where a shard belongs.
#[derive(Debug, Clone, Copy)]
struct Place {
    picture: u32,
    block: usize,
    blocks: usize,
    /// The block's data shards.
    data: usize,
    /// Its parity shards, as a percentage of the data shards.
    percent: usize,
}

impl Place {
    fn write(self, datagram: &mut [u8], index: usize, sequence: u32) -> Result<(), PacketError> {
        let mut flags = PICTURE;
        if index == 0 {
            flags |= FIRST;
        }
        if index + 1 == self.data {
            flags |= LAST;
        }
        let place = place_mut(datagram)?;
        let (count, rest) = place.split_at_mut(4);
        count.copy_from_slice(&(sequence << 8).to_le_bytes());
        if let Some(slot) = rest.get_mut(4..7) {
            slot.copy_from_slice(&[flags, 0, 0x10]);
        }
        self.write_parity(datagram, index, sequence)
    }

    /// Writes what a parity shard has of its own.
    fn write_parity(
        self,
        datagram: &mut [u8],
        index: usize,
        sequence: u32,
    ) -> Result<(), PacketError> {
        let rtp = datagram.get_mut(PREFIX..).unwrap_or_default();
        let sequence = u16::try_from(sequence & 0xffff).unwrap_or(0).to_be_bytes();
        if let Some((kind, _)) = rtp.split_at_mut_checked(4) {
            let [high, low] = sequence;
            kind.copy_from_slice(&[0x90, 0, high, low]);
        }
        let blocks = u8::try_from(self.block << 4 | (self.blocks - 1) << 6)
            .map_err(|_| PacketError::TooLarge)?;
        let shard = u32::try_from(index << 12 | self.data << 22 | self.percent << 4)
            .map_err(|_| PacketError::TooLarge)?;
        let place = place_mut(datagram)?;
        if let Some(slot) = place.get_mut(4..8) {
            slot.copy_from_slice(&self.picture.to_le_bytes());
        }
        if let Some((_, last)) = place.split_at_mut_checked(11) {
            let [a, b, c, d] = shard.to_le_bytes();
            last.copy_from_slice(&[blocks, a, b, c, d]);
        }
        Ok(())
    }
}

fn place_mut(datagram: &mut [u8]) -> Result<&mut [u8], PacketError> {
    datagram
        .get_mut(PREFIX + RTP_HEADER..PREFIX + RTP_HEADER + PLACE_HEADER)
        .ok_or(PacketError::Encode)
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use std::collections::BTreeMap;

    const KEY: [u8; 16] = [9; 16];
    const PACKET: usize = 1024;

    /// Reads the number in the `N` bytes at `at`.
    fn number<const N: usize>(bytes: &[u8], at: usize) -> usize {
        let bytes = bytes.iter().skip(at).take(N).rev();
        bytes.fold(0, |number, byte| number << 8 | usize::from(*byte))
    }

    /// The shards of a block that arrived.
    struct Block {
        data: usize,
        percent: usize,
        shards: BTreeMap<usize, Vec<u8>>,
    }

    /// Puts a picture together as the TV does, from the datagrams that arrived.
    fn receive(datagrams: &[Vec<u8>]) -> googletest::Result<Vec<u8>> {
        let key = LessSafeKey::new(UnboundKey::new(&AES_128_GCM, &KEY).or_fail()?);
        let mut blocks: BTreeMap<usize, Block> = BTreeMap::new();
        for datagram in datagrams {
            let (prefix, shard) = datagram.split_at_checked(PREFIX).or_fail()?;
            let nonce =
                Nonce::try_assume_unique_for_key(prefix.get(..NONCE).or_fail()?).or_fail()?;
            let mut sealed = [shard, prefix.get(NONCE + 4..).or_fail()?].concat();
            let shard = key
                .open_in_place(nonce, Aad::empty(), &mut sealed)
                .or_fail()?
                .to_vec();
            let place = shard.get(RTP_HEADER..).or_fail()?;
            let info = number::<4>(place, 12);
            let block = number::<1>(place, 11) >> 4 & 3;
            let block = blocks.entry(block).or_insert_with(|| Block {
                data: info >> 22,
                percent: info >> 4 & 0xff,
                shards: BTreeMap::new(),
            });
            block.shards.insert(info >> 12 & 0x3ff, shard);
        }
        let mut bytes = Vec::new();
        for block in blocks.into_values() {
            let Block {
                data,
                percent,
                shards,
            } = block;
            let parity = (data * percent).div_ceil(100);
            let mut slots: Vec<_> = (0..data + parity)
                .map(|index| shards.get(&index).cloned())
                .collect();
            if slots.iter().take(data).any(Option::is_none) {
                ReedSolomon::new(data, parity)
                    .or_fail()?
                    .reconstruct(&mut slots)
                    .or_fail()?;
            }
            for shard in slots.into_iter().take(data) {
                bytes.extend(shard.or_fail()?.into_iter().skip(RTP_HEADER + PLACE_HEADER));
            }
        }
        // The last shard's filling is cut off by the length in the picture's header.
        let last = number::<4>(&bytes, 4);
        bytes.truncate(bytes.len() - (PACKET - PLACE_HEADER) + last);
        Ok(bytes.split_off(PICTURE_HEADER))
    }

    fn picture(length: usize) -> Vec<u8> {
        (0..=250).cycle().take(length).collect()
    }

    /// A picture of any size arrives whole, whether it fills one shard or several blocks, and
    /// also when as many datagrams as there are parity shards get lost.
    #[test]
    fn a_picture_survives_lost_datagrams() -> googletest::Result<()> {
        let mut packetizer = Packetizer::new(&KEY, PACKET, 2).or_fail()?;
        for length in [1, 1000, 1001, 50_000, 400_000, 950_000] {
            let data = picture(length);
            let payload = Payload {
                data: &data,
                keyframe: true,
                timestamp: 90,
            };
            let datagrams = packetizer.picture(payload).or_fail()?;
            assert_that!(receive(&datagrams)?, eq(&data));

            // Two of every hundred are lost, the first of all among them.
            let arrived: Vec<_> = datagrams
                .iter()
                .enumerate()
                .filter(|(index, _)| index % 100 > 1 || datagrams.len() < 3)
                .map(|(_, datagram)| datagram.clone())
                .collect();
            assert_that!(receive(&arrived)?, eq(&data), "{length} bytes");
        }
        Ok(())
    }

    /// No two datagrams are encrypted alike, and pictures are numbered from one on.
    #[test]
    fn datagrams_and_pictures_are_numbered() -> googletest::Result<()> {
        let mut packetizer = Packetizer::new(&KEY, PACKET, 0).or_fail()?;
        let mut nonces = std::collections::HashSet::new();
        for expected in 1..=3 {
            let payload = Payload {
                data: &[0; 5000],
                keyframe: false,
                timestamp: 0,
            };
            for datagram in packetizer.picture(payload).or_fail()? {
                assert_that!(number::<4>(&datagram, NONCE), eq(expected));
                assert_that!(
                    nonces.insert(datagram.get(..NONCE).or_fail()?.to_vec()),
                    eq(true)
                );
            }
        }
        Ok(())
    }

    /// The TV computes the number of parity shards from the percentage, so both must agree for
    /// every size of block, and never exceed what a block holds.
    #[test]
    fn the_percentage_gives_the_parity_shards() {
        for data in 1..=BLOCK_SHARDS {
            for minimum in [0, 1, 2, 20] {
                let (parity, percent) = parity_shards(data, minimum);
                assert_that!((data * percent).div_ceil(100), eq(parity));
                assert_that!(percent, le(255));
                assert_that!(data + parity, le(BLOCK_SHARDS));
            }
        }
    }

    /// A picture the protocol cannot number is refused.
    #[test]
    fn a_picture_can_be_too_large() -> googletest::Result<()> {
        let mut packetizer = Packetizer::new(&KEY, PACKET, 0).or_fail()?;
        let payload = Payload {
            data: &picture(2_000_000),
            keyframe: true,
            timestamp: 0,
        };
        assert_that!(packetizer.picture(payload), err(eq(&PacketError::TooLarge)));
        Ok(())
    }
}
