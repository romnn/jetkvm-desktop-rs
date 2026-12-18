//! The decoder thread and the single slot that hands its newest frame to the render thread.
//!
//! See [ADR 5](../../../adr/0005-the-newest-frame-wins.md).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::time::Instant;

use jetkvm_client::session::{EncodedFrame, Session, VideoCodec};
use jetkvm_video::{AccessUnit, Codec, DecodedFrame, Decoder, VideoContext};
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

/// The newest value the render thread has not taken yet, and whether it has been woken
/// for it.
pub struct FrameSlot<T> {
    state: Mutex<SlotState<T>>,
    replaced: AtomicU64,
}

struct SlotState<T> {
    value: Option<T>,
    /// Whether a wake-up event has been sent and not yet acknowledged by a redraw.
    notified: bool,
}

impl<T> Default for FrameSlot<T> {
    fn default() -> Self {
        Self {
            state: Mutex::new(SlotState {
                value: None,
                notified: false,
            }),
            replaced: AtomicU64::new(0),
        }
    }
}

impl<T> FrameSlot<T> {
    /// Puts `value` in the slot and reports whether the render thread needs waking.
    fn put(&self, value: T) -> bool {
        let mut state = self.state.lock();
        if state.value.replace(value).is_some() {
            self.replaced.fetch_add(1, Ordering::Relaxed);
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

    /// Takes the newest value, if one arrived since the last call.
    pub fn take(&self) -> Option<T> {
        let mut state = self.state.lock();
        state.notified = false;
        state.value.take()
    }

    /// Returns how many values were replaced before they were taken.
    pub fn replaced(&self) -> u64 {
        self.replaced.load(Ordering::Relaxed)
    }
}

/// Starts a decoder thread for one session's video.
///
/// The thread decodes every frame that has arrived, then hands out only the newest
/// picture, so a burst of frames costs one transfer rather than one per frame.
/// While the decoder waits for a picture it can start at, it asks `session` for a
/// keyframe.
/// The thread ends when the session closes its video channel.
pub fn spawn_decoder(
    video: Receiver<EncodedFrame>,
    video_context: VideoContext,
    session: Session,
    slot: Arc<FrameSlot<ReadyFrame>>,
    proxy: EventLoopProxy<UserEvent>,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("decoder".into())
        .spawn(move || {
            let mut decoder = Decoder::with_context(&video_context);
            while let Ok(first) = video.recv() {
                // Every queued frame goes to the decoder, which skips what it cannot use.
                let mut newest_arrival = None;
                for encoded in
                    std::iter::once(first).chain(std::iter::from_fn(|| video.try_recv().ok()))
                {
                    match decoder.decode(access_unit(&encoded)) {
                        Ok(()) => newest_arrival = Some(encoded.received_at),
                        Err(err) => tracing::warn!(%err, "decoding failed"),
                    }
                }
                if decoder.needs_keyframe() {
                    session.request_keyframe();
                }
                let Some(received_at) = newest_arrival else {
                    continue;
                };
                match decoder.take_picture() {
                    Ok(Some(frame)) => {
                        let ready = ReadyFrame {
                            frame,
                            received_at,
                            decoded_at: Instant::now(),
                        };
                        if slot.put(ready) && proxy.send_event(UserEvent::FrameReady).is_err() {
                            return;
                        }
                    }
                    Ok(None) => {}
                    Err(err) => tracing::warn!(%err, "handing out the decoded picture failed"),
                }
            }
        })
}

fn access_unit(encoded: &EncodedFrame) -> AccessUnit<'_> {
    let codec = match encoded.codec {
        VideoCodec::H264 => Codec::H264,
        VideoCodec::H265 => Codec::H265,
    };
    AccessUnit {
        codec,
        data: &encoded.data,
        after_loss: encoded.after_loss,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// Wake-ups coalesce while a redraw is pending, and a redraw that acknowledged the
    /// wake-up without taking the frame, as one whose surface acquire timed out does,
    /// lets the next frame wake the render thread again.
    #[test]
    fn frame_slot_wakes_again_after_a_skipped_redraw() {
        let slot = FrameSlot::default();

        // The first frame wakes the render thread; the second replaces it silently.
        assert_that!(slot.put(1), eq(true));
        assert_that!(slot.put(2), eq(false));
        assert_that!(slot.replaced(), eq(1));

        // A redraw acknowledges the wake-up but skips before taking the frame.
        slot.clear_notified();

        // The next frame wakes it again, and the newest frame is the one taken.
        assert_that!(slot.put(3), eq(true));
        assert_that!(slot.take(), some(eq(3)));
        assert_that!(slot.take(), none());
    }
}
