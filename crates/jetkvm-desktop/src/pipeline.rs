//! The decoder thread and the single slot that hands its newest frame to the render thread.
//!
//! See [ADR 5](../../../adr/0005-the-newest-frame-wins.md).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::time::Instant;

use jetkvm_client::session::{EncodedFrame, Intake, Session, VideoCodec};
use jetkvm_video::{AccessUnit, Codec, DecodedFrame, Decoder, VideoContext};
use parking_lot::Mutex;
use winit::event_loop::EventLoopProxy;

use crate::UserEvent;

/// A decoded frame waiting to be drawn.
pub struct ReadyFrame {
    pub frame: DecodedFrame,
    /// How its access unit got here.
    pub times: FrameTimes,
    /// When the decoder handed the picture out, complete on the GPU.
    pub handed_out: Instant,
}

/// How one access unit fared on its way to the screen, logged once, where its way ends.
pub struct FrameTimes {
    intake: Intake,
    keyframe: bool,
    bytes: usize,
    /// How much later than its RTP time says, measured from the session's first access
    /// unit, its first packet was read; growth means video queues up on its way in.
    drift_ms: f64,
    /// When the decoder thread took it from the session's queue.
    dequeued: Instant,
    /// When the decoder returned from decoding it.
    decoded: Instant,
}

/// Where an access unit's way to the screen ended.
#[derive(Debug, Clone, Copy)]
pub enum Fate {
    /// A later access unit decoded in the same pass gave the picture handed out.
    Superseded,
    /// The decoder skipped it or produced no picture for it.
    NoPicture,
    /// Decoding it failed.
    Failed,
    /// The decoder handed its picture out at `handed_out`, and a newer picture replaced it
    /// before the renderer took it.
    Replaced { handed_out: Instant },
    /// The decoder handed its picture out at `handed_out`, and the renderer took it at
    /// `taken` and presented it by `presented`.
    Presented {
        handed_out: Instant,
        taken: Instant,
        presented: Instant,
    },
}

impl FrameTimes {
    /// When the access unit's first packet was read.
    pub fn first_read(&self) -> Instant {
        self.intake.first_read
    }

    /// Writes the access unit's line of the latency log, with each time in milliseconds
    /// after its first packet was read.
    pub fn log(&self, fate: Fate) {
        let Intake {
            rtp_time,
            first_read,
            last_read,
            packets,
            handed_over,
            contiguous,
        } = self.intake;
        let after = |time: Instant| Millis(Some(time.saturating_duration_since(first_read)));
        let none = || Millis(None);
        let (fate, handed_out, taken, presented) = match fate {
            Fate::Superseded => ("superseded", none(), none(), none()),
            Fate::NoPicture => ("no picture", none(), none(), none()),
            Fate::Failed => ("failed", none(), none(), none()),
            Fate::Replaced { handed_out } => ("replaced", after(handed_out), none(), none()),
            Fate::Presented {
                handed_out,
                taken,
                presented,
            } => (
                "presented",
                after(handed_out),
                after(taken),
                after(presented),
            ),
        };
        tracing::debug!(
            rtp_time,
            drift_ms = format_args!("{:.1}", self.drift_ms),
            keyframe = self.keyframe,
            contiguous,
            packets,
            bytes = self.bytes,
            last_read_ms = %after(last_read),
            handed_over_ms = %after(handed_over),
            dequeued_ms = %after(self.dequeued),
            decode_ms = %Millis(Some(self.decoded.saturating_duration_since(self.dequeued))),
            handed_out_ms = %handed_out,
            taken_ms = %taken,
            presented_ms = %presented,
            fate,
            "access unit"
        );
    }
}

/// A duration in milliseconds with one decimal, or `-` when there is none.
struct Millis(Option<std::time::Duration>);

impl std::fmt::Display for Millis {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {
            Some(duration) => write!(formatter, "{:.1}", duration.as_secs_f64() * 1000.0),
            None => formatter.write_str("-"),
        }
    }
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

/// What putting a value in a [`FrameSlot`] did.
struct Put<T> {
    /// Whether the render thread needs waking for the value.
    needs_wakeup: bool,
    /// The value it replaced, which the render thread never took.
    replaced: Option<T>,
}

impl<T> FrameSlot<T> {
    /// Puts `value` in the slot.
    fn put(&self, value: T) -> Put<T> {
        let mut state = self.state.lock();
        let replaced = state.value.replace(value);
        if replaced.is_some() {
            self.replaced.fetch_add(1, Ordering::Relaxed);
        }
        let needs_wakeup = !state.notified;
        state.notified = true;
        Put {
            needs_wakeup,
            replaced,
        }
    }

    /// Marks the pending wake-up as handled at the start of a redraw, so a frame arriving
    /// after a skipped acquire still wakes the render thread.
    pub fn clear_notified(&self) {
        self.state.lock().notified = false;
    }

    /// Whether a value waits to be taken.
    pub fn is_waiting(&self) -> bool {
        self.state.lock().value.is_some()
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
            let mut clock = SessionClock::default();
            while let Ok(first) = video.recv() {
                // Every queued frame goes to the decoder, which skips what it cannot use.
                let mut newest = None;
                for encoded in
                    std::iter::once(first).chain(std::iter::from_fn(|| video.try_recv().ok()))
                {
                    let dequeued = Instant::now();
                    let result = decoder.decode(access_unit(&encoded));
                    let times = FrameTimes {
                        intake: encoded.intake,
                        keyframe: encoded.keyframe,
                        bytes: encoded.data.len(),
                        drift_ms: clock.drift_ms(&encoded.intake),
                        dequeued,
                        decoded: Instant::now(),
                    };
                    match result {
                        Ok(()) => {
                            if let Some(earlier) = newest.replace(times) {
                                earlier.log(Fate::Superseded);
                            }
                        }
                        Err(err) => {
                            tracing::warn!(%err, "decoding failed");
                            times.log(Fate::Failed);
                        }
                    }
                }
                if decoder.needs_keyframe() {
                    session.request_keyframe();
                }
                let Some(times) = newest else {
                    continue;
                };
                match decoder.take_picture() {
                    Ok(Some(frame)) => {
                        let ready = ReadyFrame {
                            frame,
                            times,
                            handed_out: Instant::now(),
                        };
                        let Put {
                            needs_wakeup,
                            replaced,
                        } = slot.put(ready);
                        if let Some(ReadyFrame {
                            times, handed_out, ..
                        }) = replaced
                        {
                            times.log(Fate::Replaced { handed_out });
                        }
                        if needs_wakeup && proxy.send_event(UserEvent::FrameReady).is_err() {
                            return;
                        }
                    }
                    Ok(None) => times.log(Fate::NoPicture),
                    Err(err) => {
                        tracing::warn!(%err, "handing out the decoded picture failed");
                        times.log(Fate::Failed);
                    }
                }
            }
        })
}

/// The session's first access unit: when its first packet was read, and its RTP time.
#[derive(Default)]
struct SessionClock {
    origin: Option<(Instant, u32)>,
}

impl SessionClock {
    /// Returns how much later than the first access unit's pace, by RTP time, the first
    /// packet of `intake` was read.
    fn drift_ms(&mut self, intake: &Intake) -> f64 {
        let (read, rtp_time) = *self
            .origin
            .get_or_insert((intake.first_read, intake.rtp_time));
        let elapsed = intake
            .first_read
            .saturating_duration_since(read)
            .as_secs_f64();
        // The video clock runs at 90 kHz and wraps around after 13 hours.
        let media = f64::from(intake.rtp_time.wrapping_sub(rtp_time)) / 90_000.0;
        (elapsed - media) * 1000.0
    }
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
        assert_that!(slot.is_waiting(), eq(false));
        assert_that!(slot.put(1).needs_wakeup, eq(true));
        assert_that!(slot.is_waiting(), eq(true));
        let second = slot.put(2);
        assert_that!(second.needs_wakeup, eq(false));
        assert_that!(second.replaced, some(eq(1)));
        assert_that!(slot.replaced(), eq(1));

        // A redraw acknowledges the wake-up but skips before taking the frame.
        slot.clear_notified();

        // The next frame wakes it again, and the newest frame is the one taken.
        assert_that!(slot.put(3).needs_wakeup, eq(true));
        assert_that!(slot.take(), some(eq(3)));
        assert_that!(slot.take(), none());
        assert_that!(slot.is_waiting(), eq(false));
    }
}
