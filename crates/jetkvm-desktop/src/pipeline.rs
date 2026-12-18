//! The decoder thread and the single slot that hands its newest frame to the render thread.
//!
//! See [ADR 5](../../../adr/0005-the-newest-frame-wins.md).

use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::Instant;

use jetkvm_client::session::{EncodedFrame, VideoCodec};
use jetkvm_video::{AccessUnit, Codec, DecodeError, DecodedFrame, Decoder};
use parking_lot::Mutex;
use winit::event_loop::EventLoopProxy;

use crate::UserEvent;

/// A decoded frame waiting to be drawn.
pub struct ReadyFrame {
    pub frame: DecodedFrame,
    /// When the first packet of the frame arrived from the network.
    pub received_at: Instant,
    /// When the decoder finished it.
    pub decoded_at: Instant,
}

/// The newest decoded frame the render thread has not drawn yet.
#[derive(Default)]
pub struct FrameSlot {
    frame: Mutex<Option<ReadyFrame>>,
    replaced: std::sync::atomic::AtomicU64,
}

impl FrameSlot {
    /// Puts `frame` in the slot and reports whether the slot was empty, which is when the
    /// render thread needs waking.
    fn put(&self, frame: ReadyFrame) -> bool {
        let previous = self.frame.lock().replace(frame);
        if previous.is_some() {
            self.replaced
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        previous.is_none()
    }

    /// Takes the newest frame, if one arrived since the last call.
    pub fn take(&self) -> Option<ReadyFrame> {
        self.frame.lock().take()
    }

    /// Returns how many decoded frames were replaced before they were drawn.
    pub fn replaced(&self) -> u64 {
        self.replaced.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// Starts a decoder thread for one session's video.
///
/// The thread decodes every frame that has arrived, then copies out only the newest
/// picture, so a burst of frames costs one copy rather than one per frame.
/// It ends when the session closes its video channel.
pub fn spawn_decoder(
    video: Receiver<EncodedFrame>,
    slot: Arc<FrameSlot>,
    proxy: EventLoopProxy<UserEvent>,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("decoder".into())
        .spawn(move || {
            let mut decoder = Decoder::new();
            while let Ok(first) = video.recv() {
                let mut newest_arrival = first.received_at;
                let mut result = decode(&mut decoder, &first);
                while let Ok(next) = video.try_recv() {
                    newest_arrival = next.received_at;
                    result = result.and_then(|()| decode(&mut decoder, &next));
                }
                let picture = result.and_then(|()| decoder.take_picture());
                let event = match picture {
                    Ok(Some(frame)) => {
                        let ready = ReadyFrame {
                            frame,
                            received_at: newest_arrival,
                            decoded_at: Instant::now(),
                        };
                        // Only an empty slot needs a wake-up; a full one is drawn already.
                        slot.put(ready).then_some(UserEvent::FrameReady)
                    }
                    Ok(None) => None,
                    Err(err) => {
                        tracing::warn!(%err, "decoding failed; requesting a keyframe");
                        Some(UserEvent::DecodeFailed)
                    }
                };
                if let Some(event) = event
                    && proxy.send_event(event).is_err()
                {
                    return;
                }
            }
        })
}

fn decode(decoder: &mut Decoder, encoded: &EncodedFrame) -> Result<(), DecodeError> {
    let codec = match encoded.codec {
        VideoCodec::H264 => Codec::H264,
        VideoCodec::H265 => Codec::H265,
    };
    decoder.decode(AccessUnit {
        codec,
        data: &encoded.data,
    })
}
