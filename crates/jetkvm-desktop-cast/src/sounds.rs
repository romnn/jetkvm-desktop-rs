//! The sound for a TV: decodes what the feed brings, and encodes it with Opus.

use opus_rs::{Application, OpusEncoder};
use tokio::sync::mpsc;

use crate::{Fed, Sound};

/// Plenty for speech, and nothing beside the video.
const BITS_PER_SECOND: i32 = 64_000;
/// The largest packet Opus makes.
const PACKET: usize = 1275;

/// The sound from the feed, and what decodes it.
pub(crate) struct Sounds<P> {
    pub(crate) fed: mpsc::Receiver<Fed<P>>,
    pub(crate) decode: Box<dyn FnMut(P, bool, Option<u32>) -> Sound + Send>,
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

    /// Decodes `packet` at `rate`, or its own, and tells the decoder whether it follows on the
    /// one before.
    pub(crate) fn decode(&mut self, packet: Fed<P>, rate: Option<u32>) -> Sound {
        let Fed {
            number,
            item: packet,
        } = packet;
        let follows = self.next == Some(number);
        self.next = Some(number + 1);
        (self.decode)(packet, follows, rate)
    }
}

/// Encodes the sound at one rate.
pub(crate) struct Encoder {
    pub(crate) rate: u32,
    opus: OpusEncoder,
    /// The samples of the next packet, and how many it takes.
    samples: Vec<f32>,
    packet_samples: usize,
}

impl Encoder {
    pub(crate) fn new(rate: u32, packet_ms: u32) -> Option<Self> {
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
    pub(crate) fn add(&mut self, sample: f32) -> Option<Vec<u8>> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Queue;
    use googletest::prelude::*;

    /// A decoder that predicts from packet to packet has to learn of every packet it did not
    /// get: one that was left out while no TV played, and one the full queue did not take.
    #[tokio::test]
    async fn the_decoder_learns_of_what_was_left_out() {
        let (queue, received) = Queue::new(2);
        // It answers with whether the packet follows on the one before.
        let decode = |(), follows, _| Sound {
            samples: Vec::new(),
            rate: u32::from(follows),
            received: std::time::Instant::now(),
        };
        let mut sounds = Sounds {
            fed: received,
            decode: Box::new(decode),
            next: None,
        };
        let mut follows = async |plays: bool| {
            let packet = sounds.fed().await;
            plays.then(|| sounds.decode(packet, None).rate == 1)
        };
        queue.put(());
        queue.put(());
        assert_that!(follows(true).await, some(eq(false)));
        assert_that!(follows(true).await, some(eq(true)));

        // One that no TV plays
        queue.put(());
        queue.put(());
        assert_that!(follows(false).await, none());
        assert_that!(follows(true).await, some(eq(false)));

        // A third one while two wait
        queue.put(());
        queue.put(());
        queue.put(());
        assert_that!(follows(true).await, some(eq(true)));
        assert_that!(follows(true).await, some(eq(true)));
        queue.put(());
        assert_that!(follows(true).await, some(eq(false)));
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
