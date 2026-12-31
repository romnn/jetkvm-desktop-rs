//! Encrypts the sound and sends it to the TV.
//!
//! The parity packets of the protocol are left out: a lost packet costs a few milliseconds of
//! sound, which Opus conceals.

use aws_lc_rs::cipher::{AES_128, EncryptionContext, PaddedBlockEncryptingKey, UnboundCipherKey};
use aws_lc_rs::iv::FixedLength;

use crate::Sound;
use crate::moonlight::port::Port;
use crate::moonlight::stream::Stream;
use crate::sounds::{Encoder, Sounds};

const RTP_OPUS: u8 = 97;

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
        let Sound { samples, rate, .. } = sounds.decode(packet, None);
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
