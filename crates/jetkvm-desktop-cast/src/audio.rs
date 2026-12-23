//! Encodes the sound with Opus, the only codec Moonlight plays, and sends it to the TV.
//!
//! The parity packets of the protocol are left out: a lost packet costs a few milliseconds of
//! sound, which Opus conceals.

use aws_lc_rs::cipher::{AES_128, EncryptionContext, PaddedBlockEncryptingKey, UnboundCipherKey};
use aws_lc_rs::iv::FixedLength;
use opus_rs::{Application, OpusEncoder};
use tokio::sync::mpsc;

use crate::port::Port;
use crate::stream::Stream;
use crate::{Fed, Sound};

/// Plenty for speech, and nothing beside the video.
const BITS_PER_SECOND: i32 = 64_000;
/// The largest packet Opus makes.
const PACKET: usize = 1275;
const RTP_OPUS: u8 = 97;

/// The sound from the feed, and what decodes it.
pub(crate) struct Sounds<P> {
    pub(crate) fed: mpsc::Receiver<Fed<P>>,
    pub(crate) decode: Box<dyn FnMut(P, bool) -> Sound + Send>,
    /// The number of the packet that follows on the one decoded last.
    pub(crate) next: Option<u64>,
}

impl<P> Sounds<P> {
    /// Waits for the next packet from the feed, which is left out unless it is decoded.
    pub(crate) async fn fed(&mut self) -> Fed<P> {
        match self.fed.recv().await {
            Some(fed) => fed,
            // Whoever feeds it is gone, and the thread about to end.
            None => std::future::pending().await,
        }
    }

    /// Decodes `packet`, and tells the decoder whether it follows on the one before.
    fn decode(&mut self, packet: Fed<P>) -> Sound {
        let Fed {
            number,
            item: packet,
        } = packet;
        let follows = self.next == Some(number);
        self.next = Some(number + 1);
        (self.decode)(packet, follows)
    }
}

/// Encodes the sound at one rate.
struct Encoder {
    rate: u32,
    opus: OpusEncoder,
    /// The samples of the next packet, and how many it takes.
    samples: Vec<f32>,
    packet_samples: usize,
}

impl Encoder {
    fn new(rate: u32, packet_ms: u32) -> Option<Self> {
        let hertz = i32::try_from(rate).ok()?;
        let mut opus = OpusEncoder::new(hertz, 1, Application::RestrictedLowDelay)
            .inspect_err(|err| tracing::warn!(%err, rate, "the sound does not reach the TV"))
            .ok()?;
        opus.bitrate_bps = BITS_PER_SECOND;
        // Moonlight takes four packets for a block, and drops one whose packets differ in size.
        opus.use_cbr = true;
        Some(Self {
            rate,
            opus,
            samples: Vec::new(),
            packet_samples: usize::try_from(rate * packet_ms / 1000).ok()?,
        })
    }

    /// Adds a sample, and returns the packet it completes.
    fn add(&mut self, sample: f32) -> Option<Vec<u8>> {
        self.samples.push(sample);
        if self.samples.len() < self.packet_samples {
            return None;
        }
        let mut packet = vec![0; PACKET];
        let encoded = self
            .opus
            .encode(&self.samples, self.packet_samples, &mut packet);
        self.samples.clear();
        packet.truncate(
            encoded
                .inspect_err(|err| tracing::debug!(%err, "encoding the sound failed"))
                .ok()?,
        );
        Some(packet)
    }
}

/// Encrypts and numbers the packets of a stream.
struct Sealer {
    key: PaddedBlockEncryptingKey,
    key_id: u32,
    packet_ms: u32,
    sequence: u16,
    /// Counts milliseconds.
    timestamp: u32,
}

impl Sealer {
    fn new(stream: &Stream) -> Option<Self> {
        let key = UnboundCipherKey::new(&AES_128, &stream.launch.key)
            .and_then(PaddedBlockEncryptingKey::cbc_pkcs7)
            .ok()?;
        Some(Self {
            key,
            key_id: stream.launch.key_id,
            packet_ms: stream.format.sound_ms,
            sequence: 0,
            timestamp: 0,
        })
    }

    fn seal(&mut self, mut packet: Vec<u8>) -> Option<Vec<u8>> {
        // The TV computes the vector the same way, so it repeats when the sequence does.
        let mut iv = [0; 16];
        if let Some(counter) = iv.first_chunk_mut() {
            *counter = self.key_id.wrapping_add(self.sequence.into()).to_be_bytes();
        }
        self.key
            .less_safe_encrypt(&mut packet, EncryptionContext::Iv128(FixedLength::from(iv)))
            .ok()?;
        let sealed = [
            &[0x80, RTP_OPUS],
            self.sequence.to_be_bytes().as_slice(),
            &self.timestamp.to_be_bytes(),
            &[0; 4],
            &packet,
        ]
        .concat();
        self.sequence = self.sequence.wrapping_add(1);
        self.timestamp = self.timestamp.wrapping_add(self.packet_ms);
        Some(sealed)
    }
}

/// Sends the sound to the TV until it is dropped.
pub(crate) async fn play<P>(stream: &Stream, mut port: Port, sounds: &mut Sounds<P>) {
    let Some(mut sealer) = Sealer::new(stream) else {
        return;
    };
    let mut encoder: Option<Encoder> = None;
    loop {
        let packet = tokio::select! {
            () = port.pinged() => continue,
            packet = sounds.fed() => packet,
        };
        // Nothing is decoded before the TV has shown where its sound goes.
        if !port.is_ready() {
            continue;
        }
        let Sound { samples, rate } = sounds.decode(packet);
        if encoder.as_ref().is_none_or(|encoder| encoder.rate != rate) {
            encoder = Encoder::new(rate, stream.format.sound_ms);
        }
        let Some(encoder) = &mut encoder else {
            continue;
        };
        for sample in samples {
            if let Some(packet) = encoder.add(sample).and_then(|packet| sealer.seal(packet))
                && let Err(err) = port.send(&packet).await
            {
                tracing::debug!(%err, "sending the sound to the TV failed");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// A decoder that predicts from packet to packet has to learn of every packet it did not
    /// get: one that was left out while no TV played, and one the feed dropped.
    #[tokio::test]
    async fn the_decoder_learns_of_what_was_left_out() -> googletest::Result<()> {
        let (feed, received) = mpsc::channel(8);
        let followed = Arc::new(AtomicBool::new(false));
        let decode = {
            let followed = Arc::clone(&followed);
            move |(), follows| {
                followed.store(follows, Ordering::Relaxed);
                Sound {
                    samples: Vec::new(),
                    rate: 16_000,
                }
            }
        };
        let mut sounds = Sounds {
            fed: received,
            decode: Box::new(decode),
            next: None,
        };
        // The first, its successor, one that no TV plays, the two after it, and one after a
        // packet that never arrived.
        for number in [0, 1, 2, 3, 4, 6] {
            feed.send(Fed { number, item: () }).await?;
        }
        let mut follows = Vec::new();
        for plays in [true, true, false, true, true, true] {
            let packet = sounds.fed().await;
            if plays {
                sounds.decode(packet);
                follows.push(followed.load(Ordering::Relaxed));
            }
        }
        assert_that!(
            follows,
            elements_are![eq(&false), eq(&true), eq(&false), eq(&true), eq(&false)]
        );
        Ok(())
    }

    /// Moonlight drops packets of different sizes, so silence, a tone and noise all make the
    /// same.
    #[test]
    fn every_packet_has_the_same_size() -> googletest::Result<()> {
        let mut encoder = Encoder::new(16_000, 5).or_fail()?;
        let mut noise = 1_u32;
        let mut sizes = Vec::new();
        for index in 0..48_000_u16 {
            noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let sample = match index / 16_000 {
                0 => 0.0,
                1 => (f32::from(index) * 0.17).sin() * 0.8,
                _ => f32::from((noise >> 16) as u16) / 32_768.0 - 1.0,
            };
            sizes.extend(encoder.add(sample).map(|packet| packet.len()));
        }
        assert_that!(sizes, len(eq(600)));
        assert_that!(sizes, each(eq(&40)));
        Ok(())
    }
}
