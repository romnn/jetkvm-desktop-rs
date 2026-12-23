//! Encodes the sound with Opus, the only codec Moonlight plays, and sends it to the TV.
//!
//! The parity packets of the protocol are left out: a lost packet costs a few milliseconds of
//! sound, which Opus conceals.

use std::sync::Arc;

use aws_lc_rs::cipher::{AES_128, EncryptionContext, PaddedBlockEncryptingKey, UnboundCipherKey};
use aws_lc_rs::iv::FixedLength;
use opus_rs::{Application, OpusEncoder};
use tokio::sync::mpsc;

use crate::host::{Host, Stream};
use crate::port::Port;
use crate::{AUDIO_PORT, Sound};

/// Plenty for speech, and nothing beside the video.
const BITS_PER_SECOND: i32 = 64_000;
/// The largest packet Opus makes.
const PACKET: usize = 1275;
const RTP_OPUS: u8 = 97;

/// The sound of a stream.
struct Active {
    stream: Arc<Stream>,
    port: Port,
    key: PaddedBlockEncryptingKey,
    /// The encoder, for the rate of the newest sound.
    encoder: Option<(u32, OpusEncoder)>,
    /// Samples too few for a packet yet.
    waiting: Vec<f32>,
    sequence: u16,
}

impl Active {
    async fn new(stream: Arc<Stream>) -> Option<Self> {
        let key = UnboundCipherKey::new(&AES_128, &stream.launch.key)
            .and_then(PaddedBlockEncryptingKey::cbc_pkcs7)
            .ok()?;
        Some(Self {
            port: Port::open(&stream, AUDIO_PORT, stream.launch.audio_ping).await?,
            stream,
            key,
            encoder: None,
            waiting: Vec::new(),
            sequence: 0,
        })
    }

    /// Takes more sound, and returns the packets it completes.
    fn encode(&mut self, sound: &Sound) -> Vec<Vec<u8>> {
        let Self {
            stream,
            key,
            encoder,
            waiting,
            sequence,
            ..
        } = self;
        if encoder.as_ref().is_none_or(|(rate, _)| *rate != sound.rate) {
            waiting.clear();
            *encoder = new_encoder(sound.rate).map(|encoder| (sound.rate, encoder));
        }
        let Some((_, encoder)) = encoder else {
            return Vec::new();
        };
        waiting.extend(&sound.samples);
        let duration = stream.format.sound_ms;
        let samples = (sound.rate * duration / 1000) as usize;
        let whole = waiting.len() - waiting.len() % samples.max(1);
        waiting
            .drain(..whole)
            .collect::<Vec<_>>()
            .chunks_exact(samples)
            .filter_map(|frame| {
                let mut packet = vec![0; PACKET];
                let length = encoder
                    .encode(frame, samples, &mut packet)
                    .inspect_err(|err| tracing::debug!(%err, "encoding the sound failed"))
                    .ok()?;
                packet.truncate(length);
                let number = *sequence;
                *sequence = number.wrapping_add(1);
                seal(key, stream.launch.key_id, number, duration, packet)
            })
            .collect()
    }
}

fn new_encoder(rate: u32) -> Option<OpusEncoder> {
    let rate = i32::try_from(rate).ok()?;
    let mut encoder = OpusEncoder::new(rate, 1, Application::RestrictedLowDelay)
        .inspect_err(|err| tracing::warn!(%err, "the sound does not reach the TV"))
        .ok()?;
    encoder.bitrate_bps = BITS_PER_SECOND;
    Some(encoder)
}

/// Encrypts a packet and puts its header in front.
fn seal(
    key: &PaddedBlockEncryptingKey,
    key_id: u32,
    sequence: u16,
    duration: u32,
    mut packet: Vec<u8>,
) -> Option<Vec<u8>> {
    let mut iv = [0; 16];
    if let Some(counter) = iv.first_chunk_mut() {
        *counter = key_id.wrapping_add(sequence.into()).to_be_bytes();
    }
    key.less_safe_encrypt(&mut packet, EncryptionContext::Iv128(FixedLength::from(iv)))
        .ok()?;
    // The clock of the sound counts milliseconds.
    let timestamp = u32::from(sequence) * duration;
    Some(
        [
            &[0x80, RTP_OPUS],
            sequence.to_be_bytes().as_slice(),
            &timestamp.to_be_bytes(),
            &[0; 4],
            &packet,
        ]
        .concat(),
    )
}

/// Sends the sound to the TV of each stream until it is dropped.
pub(crate) async fn serve(host: Arc<Host>, mut sounds: mpsc::Receiver<Sound>) {
    let mut streams = host.stream();
    let mut active: Option<Active> = None;
    loop {
        tokio::select! {
            changed = streams.changed() => {
                if changed.is_err() {
                    return;
                }
                // The next stream needs the port of the last one.
                active = None;
                let stream = streams.borrow_and_update().clone();
                if let Some(stream) = stream {
                    active = Active::new(stream).await;
                }
            }
            () = Port::pinged(active.as_mut().map(|active| &mut active.port)) => {}
            sound = sounds.recv() => {
                let Some(sound) = sound else {
                    return;
                };
                if let Some(active) = active.as_mut().filter(|active| active.port.is_ready()) {
                    for packet in active.encode(&sound) {
                        if let Err(err) = active.port.send(&packet).await {
                            tracing::debug!(%err, "sending the sound to the TV failed");
                        }
                    }
                }
            }
        }
    }
}
