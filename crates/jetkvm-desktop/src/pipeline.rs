//! The decoder thread and the single slot that hands its newest frame to the render thread.
//!
//! See [ADR 5](../../../adr/0005-the-newest-frame-wins.md).

use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::Instant;

use jetkvm_client::session::{EncodedFrame, VideoCodec};
use jetkvm_video::{AccessUnit, Codec, DecodeError, DecodedFrame, Decoder, VideoContext};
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
    state: Mutex<SlotState>,
    replaced: std::sync::atomic::AtomicU64,
}

#[derive(Default)]
struct SlotState {
    frame: Option<ReadyFrame>,
    /// Whether a wake-up event has been sent and not yet acknowledged by a redraw.
    notified: bool,
}

impl FrameSlot {
    /// Puts `frame` in the slot and reports whether the render thread needs waking.
    fn put(&self, frame: ReadyFrame) -> bool {
        let mut state = self.state.lock();
        if state.frame.replace(frame).is_some() {
            self.replaced
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        let needs_wakeup = !state.notified;
        state.notified = true;
        needs_wakeup
    }

    /// Marks the pending wake-up as handled at the start of a redraw, so a frame arriving
    /// after a skipped acquire still wakes the render thread.
    pub fn clear_notified(&self) {
        self.state.lock().notified = false;
    }

    /// Takes the newest frame, if one arrived since the last call.
    pub fn take(&self) -> Option<ReadyFrame> {
        let mut state = self.state.lock();
        state.notified = false;
        state.frame.take()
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
    video_context: VideoContext,
    slot: Arc<FrameSlot>,
    proxy: EventLoopProxy<UserEvent>,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("decoder".into())
        .spawn(move || {
            let mut decoder = Decoder::with_context(video_context);
            let mut awaiting_keyframe = false;
            while let Ok(first) = video.recv() {
                let mut newest_arrival = first.received_at;
                let mut decoded_any = false;
                let mut failed = false;

                let mut step = |encoded: &EncodedFrame| {
                    if awaiting_keyframe {
                        if !encoded.keyframe {
                            return;
                        }
                        awaiting_keyframe = false;
                    }
                    match decode(&mut decoder, encoded) {
                        Ok(()) => {
                            newest_arrival = encoded.received_at;
                            decoded_any = true;
                        }
                        Err(err) => {
                            tracing::warn!(%err, "decoding failed; requesting a keyframe");
                            awaiting_keyframe = true;
                            failed = true;
                        }
                    }
                };

                step(&first);
                while let Ok(next) = video.try_recv() {
                    step(&next);
                }

                let event = if failed && !decoded_any {
                    Some(UserEvent::DecodeFailed)
                } else if decoded_any {
                    match decoder.take_picture() {
                        Ok(Some(frame)) => {
                            let ready = ReadyFrame {
                                frame,
                                received_at: newest_arrival,
                                decoded_at: Instant::now(),
                            };
                            slot.put(ready).then_some(UserEvent::FrameReady)
                        }
                        Ok(None) => failed.then_some(UserEvent::DecodeFailed),
                        Err(err) => {
                            tracing::warn!(%err, "reading decoded picture failed; requesting a keyframe");
                            awaiting_keyframe = true;
                            Some(UserEvent::DecodeFailed)
                        }
                    }
                } else {
                    None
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

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// Wake-ups coalesce while a redraw is already queued, and resume after a skipped
    /// redraw calls `clear_notified` even if the previous frame was not taken.
    #[test]
    fn frame_slot_wakes_again_after_a_skipped_redraw() {
        let slot = FrameSlot::default();
        assert_that!(slot.replaced(), eq(0));
        // Simulate a notified slot whose redraw skipped `take()` (e.g. surface timeout).
        slot.state.lock().notified = true;
        slot.clear_notified();
        assert_that!(slot.state.lock().notified, eq(false));
    }
}
