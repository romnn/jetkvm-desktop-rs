//! The decoder thread and what it hands the render thread: the single slot with its newest
//! frame, and how many pictures it decoded.
//!
//! See [ADR 5](../../../adr/0005-the-newest-frame-wins.md).

use std::convert::Infallible;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use jetkvm_desktop_client::message::Message;
use jetkvm_desktop_client::reach::Reach;
use jetkvm_desktop_client::session::{
    EncodedFrame, Intake, KEYFRAME_RETRY, LATENCY_LOG, Session, VideoCodec,
};
use jetkvm_desktop_video::{AccessUnit, Codec, DecodedFrame, Decoder, FrameSize, VideoContext};
use parking_lot::{Condvar, Mutex};
use tokio::sync::{Notify, oneshot};

use crate::{UserEvent, WindowProxy};

/// Encoded frames the decoder may fall behind by before the session drops frames.
///
/// Half a second of video absorbs the bursts the network releases after a retransmission;
/// a decoder that falls further behind than that cannot catch up, and starts again at a
/// keyframe.
pub const VIDEO_QUEUE: usize = 30;

/// How long a complete access unit may wait for the decoder.
///
/// A decoder slower than the stream falls behind; units that waited longer than this are
/// not decoded, and decoding starts again at a fresh random-access picture, so the picture
/// on screen never lags by more than this and the decoder's work.
/// A decoder that keeps up must never reach it: in software, a 4K keyframe of one slice
/// takes up to about 80 milliseconds, and the units that arrive meanwhile then wait close
/// to 100 milliseconds, so a shorter limit would skip them, ask for another keyframe and
/// start the same wait again.
/// The wait starts when the unit is complete rather than at its first packet, since the
/// device paces a 4K keyframe out over about 200 milliseconds.
pub const MAX_UNIT_WAIT: Duration = Duration::from_millis(250);

/// How long a viewer that ends waits for a call to the decoder's driver, of which some never return.
const DRIVER_PATIENCE: Duration = Duration::from_secs(1);

/// A decoded frame waiting to be drawn.
pub struct ReadyFrame {
    pub frame: DecodedFrame,
    /// When the decoder handed the picture out, complete on the GPU.
    pub handed_out: Instant,
    /// The access unit the picture was decoded from, unless the hardware did not say which.
    pub unit: Option<Unit>,
    /// What the picture is.
    pub report: PictureReport,
}

/// What a picture is, as the decoder handed it out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PictureReport {
    /// The codec of the access unit it was decoded from, unless the hardware did not say
    /// which unit that was.
    pub codec: Option<VideoCodec>,
    /// The backend that decoded it.
    pub backend: Option<&'static str>,
    pub size: FrameSize,
    /// The positions of the device's mouse that reach the display it shows, unless the hardware did not
    /// say which unit it came from.
    pub reach: Option<Reach>,
    /// Only a picture that says the capture left the pointer out gets a local one.
    pub local_pointer: bool,
    /// Only a picture with a known origin can confirm a choice.
    pub choice: Option<u32>,
}

impl PictureReport {
    /// Returns what counts once this picture is on screen after the one `before`, whose reach stays while
    /// that of this one is unknown.
    pub fn after(self, before: Option<Self>) -> Self {
        let known = before.and_then(|before| before.reach);
        Self {
            reach: self.reach.or(known),
            ..self
        }
    }
}

/// What the decoder thread shares with the render thread for one connection attempt.
#[derive(Default)]
pub struct DecoderOutput {
    /// The newest picture.
    pub slot: FrameSlot<ReadyFrame>,
    /// Tells a connection that waits for it of each picture in the slot.
    pub arrived: Notify,
    /// The pictures the hardware completed, as [`Decoder::with_context`] counts them.
    pub decoded: Arc<AtomicU64>,
    /// The access units that arrived and gave no picture to show: they waited too long, a
    /// later one took their place, they followed a loss, or decoding or drawing them failed.
    pub skipped: AtomicU64,
    /// Whether the attempt ended, which retires it from the worker at the next access unit,
    /// or before it starts.
    pub ended: AtomicBool,
}

impl DecoderOutput {
    /// Counts `unit` as skipped, and ends its line of the latency log with `fate`.
    pub fn skip(&self, unit: &Unit, fate: Fate) {
        self.skipped.fetch_add(1, Ordering::Relaxed);
        unit.log(fate);
    }
}

impl std::fmt::Debug for DecoderOutput {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DecoderOutput")
            .field("decoded", &self.decoded)
            .finish_non_exhaustive()
    }
}

/// An access unit the decoder took.
#[derive(Debug)]
pub struct Unit {
    /// When the session read its first packet.
    pub received: Instant,
    /// When the session queued it for the decoder, complete.
    pub handed_over: Instant,
    /// See [`EncodedFrame::delay`](jetkvm_desktop_client::session::EncodedFrame::delay).
    delay: Option<Duration>,
    /// See [`EncodedFrame::left_at`](jetkvm_desktop_client::session::EncodedFrame::left_at).
    left_at: Option<u64>,
    codec: VideoCodec,
    /// What OS Services says about its picture.
    pub message: Message,
    /// How it fared so far, while the latency log is on.
    times: Option<FrameTimes>,
}

impl Unit {
    /// Returns how long it waited to be sent, and then took longer than a free way through the network.
    pub fn delay(&self) -> Option<Duration> {
        let until_sent = self.left_at.and_then(|left_at| self.message.until(left_at));
        let waited = until_sent
            .zip(self.message.encode)
            .map(|(until_sent, encode)| until_sent.saturating_sub(encode));
        Some(self.delay? + waited.unwrap_or_default())
    }

    /// Ends the unit's line of the latency log, while the log is on.
    pub fn log(&self, fate: Fate) {
        if let Some(times) = &self.times {
            times.log(self.received, self.handed_over, fate);
        }
    }
}

/// How one access unit fared on its way to the screen, logged once, where its way ends.
#[derive(Debug)]
struct FrameTimes {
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
    /// The decoder handed out no picture of it or of a later access unit of the same pass,
    /// as far as it said which unit its picture came from.
    NoPicture,
    /// Decoding it failed, handing out the picture of its pass did, or that picture is too large
    /// to be drawn.
    Failed,
    /// It had waited longer than [`MAX_UNIT_WAIT`] when the decoder came to it, so it was
    /// not decoded.
    Expired,
    /// The decoder handed its picture out at `handed_out`, and its session ended before the
    /// renderer took it.
    Discarded { handed_out: Instant },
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
    /// Writes the access unit's line of the latency log, with each time in milliseconds
    /// after `received`, when its first packet was read.
    fn log(&self, received: Instant, handed_over: Instant, fate: Fate) {
        let Intake {
            rtp_time,
            last_read,
            packets,
            contiguous,
        } = self.intake;
        let after = |time: Instant| Millis(Some(time.saturating_duration_since(received)));
        let none = || Millis(None);
        let (fate, handed_out, taken, presented) = match fate {
            Fate::Superseded => ("superseded", none(), none(), none()),
            Fate::NoPicture => ("no picture", none(), none(), none()),
            Fate::Failed => ("failed", none(), none(), none()),
            Fate::Expired => ("expired", none(), none(), none()),
            Fate::Replaced { handed_out } => ("replaced", after(handed_out), none(), none()),
            Fate::Discarded { handed_out } => ("discarded", after(handed_out), none(), none()),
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
            target: LATENCY_LOG,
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

    /// Reads the value that waits to be taken, if there is one.
    pub fn peek<R>(&self, read: impl FnOnce(&T) -> R) -> Option<R> {
        self.state.lock().value.as_ref().map(read)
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

/// The thread that decodes the video of each connection attempt on one way in turn.
///
/// A decoder stuck in a driver call holds only this thread, never the connection, which
/// reconnects meanwhile: the newest attempt waits for the thread in place of any attempt
/// that waited before it, so at most one decoder exists for the way however often the
/// connection retries, and one stuck for good costs this one thread.
/// Dropping the worker ends the thread once its attempt returns.
pub struct DecoderWorker {
    next: Arc<NextAttempt<DecoderAttempt>>,
}

/// Tells of the end of a [`DecoderWorker`]'s thread, by when nothing of it uses the graphics device.
pub struct DecoderEnd(oneshot::Receiver<Infallible>);

impl DecoderEnd {
    /// Waits for it, but not for a thread that a driver never gives back.
    pub async fn wait(self) {
        let Self(ended) = self;
        if tokio::time::timeout(DRIVER_PATIENCE, ended).await.is_err() {
            tracing::warn!("the decoder is stuck in its driver, which it keeps a thread for");
        }
    }
}

/// One connection attempt's video, for the [`DecoderWorker`].
pub struct DecoderAttempt {
    /// The session's access units.
    pub video: Receiver<EncodedFrame>,
    /// The session, which the decoder asks for keyframes.
    pub session: Session,
    /// Where the attempt's pictures go.
    pub output: Arc<DecoderOutput>,
    /// When the device began to send video, which it does with a keyframe.
    pub started: Instant,
}

/// The attempt that waits for a worker thread, and whether that is to end.
pub struct NextAttempt<T> {
    state: Mutex<Waiting<T>>,
    changed: Condvar,
}

struct Waiting<T> {
    attempt: Option<T>,
    closed: bool,
}

impl<T> Default for NextAttempt<T> {
    fn default() -> Self {
        Self {
            state: Mutex::new(Waiting {
                attempt: None,
                closed: false,
            }),
            changed: Condvar::new(),
        }
    }
}

impl<T> NextAttempt<T> {
    /// Puts `attempt` in place of one that still waits.
    pub fn put(&self, attempt: T) {
        self.state.lock().attempt = Some(attempt);
        self.changed.notify_one();
    }

    /// Drops the attempt that waits if `ended` says it is one that ended.
    pub fn remove_if(&self, ended: impl FnOnce(&T) -> bool) {
        let mut waiting = self.state.lock();
        if waiting.attempt.as_ref().is_some_and(ended) {
            waiting.attempt = None;
        }
    }

    /// Ends the worker once its current attempt returns, dropping an attempt that waits.
    pub fn close(&self) {
        let mut waiting = self.state.lock();
        waiting.closed = true;
        waiting.attempt = None;
        self.changed.notify_one();
    }

    /// Waits for the next attempt, or returns `None` once the worker is to end.
    pub fn take(&self) -> Option<T> {
        let mut waiting = self.state.lock();
        loop {
            if waiting.closed {
                return None;
            }
            if let Some(attempt) = waiting.attempt.take() {
                return Some(attempt);
            }
            self.changed.wait(&mut waiting);
        }
    }
}

impl DecoderWorker {
    /// Starts the thread, which decodes for `video_context` and wakes `window` for each
    /// picture.
    ///
    /// # Errors
    ///
    /// Returns the error of starting the thread.
    pub fn spawn(
        video_context: VideoContext,
        window: WindowProxy,
    ) -> std::io::Result<(Self, DecoderEnd)> {
        let (running, ended) = oneshot::channel();
        let next: Arc<NextAttempt<DecoderAttempt>> = Arc::default();
        std::thread::Builder::new().name("decoder".into()).spawn({
            let next = Arc::clone(&next);
            move || {
                // It goes after everything else of the thread.
                let _running: oneshot::Sender<Infallible> = running;
                let video_context = video_context;
                while let Some(attempt) = next.take() {
                    let output = Arc::clone(&attempt.output);
                    // An attempt that ended while it waited opens no decoder.
                    if output.ended.load(Ordering::Relaxed) {
                        continue;
                    }
                    // A panic costs its attempt, not the thread, and the session with it, whose
                    // picture nothing would change any more.
                    let session = attempt.session.clone();
                    let decoded = std::panic::catch_unwind(AssertUnwindSafe(|| {
                        decode(attempt, &video_context, &window)
                    }));
                    let window_open = decoded.unwrap_or_else(|_| {
                        tracing::error!("the decoder panicked");
                        session.fail("the video decoder crashed");
                        true
                    });
                    // The attempt has ended, so a picture still waiting in its slot is its
                    // last, and its access unit's way ends here.
                    if let Some(ReadyFrame {
                        unit: Some(unit),
                        handed_out,
                        ..
                    }) = output.slot.take()
                    {
                        unit.log(Fate::Discarded { handed_out });
                    }
                    if !window_open {
                        return;
                    }
                }
            }
        })?;
        Ok((Self { next }, DecoderEnd(ended)))
    }

    /// Hands `attempt` to the thread, in place of an attempt still waiting for it.
    pub fn attach(&self, attempt: DecoderAttempt) {
        self.next.put(attempt);
    }

    /// Ends the attempt whose pictures go to `output`: the thread stops its work at the next
    /// access unit, and an attempt still waiting goes with what it holds.
    pub fn end(&self, output: &Arc<DecoderOutput>) {
        output.ended.store(true, Ordering::Relaxed);
        self.next
            .remove_if(|attempt| Arc::ptr_eq(&attempt.output, output));
    }
}

impl Drop for DecoderWorker {
    fn drop(&mut self) {
        self.next.close();
    }
}

/// Decodes `attempt`'s video until its session closes the video channel or the attempt
/// ends; returns `false` once the window is gone.
///
/// Each pass decodes the frames that have arrived when it starts, at most [`VIDEO_QUEUE`],
/// then hands out only the newest picture, so a burst of frames costs one transfer rather
/// than one per frame.
/// A frame that waited longer than [`MAX_UNIT_WAIT`] by then has only its parameter sets
/// taken in, and its picture counts as lost, so a decoder slower than the stream recovers
/// at the next random-access picture rather than fall further behind.
/// When the decoder starts waiting for a picture it can start at, it asks the session for a
/// keyframe, and again each [`KEYFRAME_RETRY`] it goes on waiting, also while no frame
/// arrives.
fn decode(attempt: DecoderAttempt, video_context: &VideoContext, window: &WindowProxy) -> bool {
    let DecoderAttempt {
        video,
        session,
        output,
        started,
    } = attempt;
    let mut decoder = Decoder::with_context(video_context, Arc::clone(&output.decoded));
    let mut clock = SessionClock::default();
    let mut next_tag: u64 = 0;
    // The frames a pass takes: at most as many as the queue holds, so that a stream
    // faster than the decoder cannot keep a pass from ever ending.
    let mut queued: Vec<EncodedFrame> = Vec::with_capacity(VIDEO_QUEUE);
    // The units of one pass the decoder took, by tag.
    let mut pass: Vec<(u64, Unit)> = Vec::new();
    // The device's first keyframe is too old to decode by now if the attempt had to wait.
    let mut asks = KeyframeAsks::new(if started.elapsed() > MAX_UNIT_WAIT {
        session.request_keyframe();
        Instant::now()
    } else {
        started
    });
    loop {
        // While the decoder waits, its wait for video ends when the next ask is due, so
        // a keyframe that never comes is asked for again although no frame arrives.
        let received = match asks.due(decoder.needs_keyframe()) {
            Some(due) => video.recv_timeout(due.saturating_duration_since(Instant::now())),
            None => video.recv().map_err(RecvTimeoutError::from),
        };
        let first = match received {
            Ok(first) => first,
            Err(RecvTimeoutError::Timeout) => {
                if asks.ask(decoder.needs_keyframe(), Instant::now()) {
                    session.request_keyframe();
                }
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => return true,
        };
        queued.push(first);
        queued.extend(video.try_iter().take(VIDEO_QUEUE - 1));
        // Every queued frame goes to the decoder, which skips what it cannot use,
        // and only the parameter sets of a frame that waited too long.
        for encoded in queued.drain(..) {
            // A driver call that returned after its attempt ended starts no more work for it.
            if output.ended.load(Ordering::Relaxed) {
                break;
            }
            let tag = next_tag;
            // Tags grow without wrapping, as the decoder orders pictures by them.
            next_tag += 1;
            let dequeued = encoded.intake.map(|intake| (intake, Instant::now()));
            let expired = encoded.handed_over.elapsed() > MAX_UNIT_WAIT;
            let unit = access_unit(&encoded, tag);
            let result = if expired {
                decoder.skip(unit)
            } else {
                decoder.decode(unit)
            };
            // A unit that ends the wait ends its asks too, so a loss later in this
            // pass asks at once rather than wait out the last request's interval.
            if !decoder.needs_keyframe() {
                asks.recovered();
            }
            let unit = Unit {
                received: encoded.received,
                handed_over: encoded.handed_over,
                delay: encoded.delay,
                left_at: encoded.left_at,
                codec: encoded.codec,
                message: Message::of(encoded.codec, &encoded.data),
                times: dequeued.map(|(intake, dequeued)| FrameTimes {
                    intake,
                    keyframe: encoded.keyframe,
                    bytes: encoded.data.len(),
                    drift_ms: clock.drift_ms(encoded.received, intake.rtp_time),
                    dequeued,
                    decoded: Instant::now(),
                }),
            };
            match result {
                Ok(()) if expired => output.skip(&unit, Fate::Expired),
                // After a loss, no picture can be shown before one that decoding can start at.
                Ok(()) if decoder.needs_keyframe() => output.skip(&unit, Fate::NoPicture),
                Ok(()) => pass.push((tag, unit)),
                Err(err) => {
                    tracing::warn!(%err, "decoding failed");
                    output.skip(&unit, Fate::Failed);
                }
            }
        }
        if output.ended.load(Ordering::Relaxed) {
            settle(&mut pass, None, &output);
            return true;
        }
        if !pass.is_empty() && !hand_out(&mut decoder, &mut pass, &output, window) {
            return false;
        }
        // Decoding, and handing the picture out, may leave the decoder waiting for a
        // keyframe or end its wait.
        if asks.ask(decoder.needs_keyframe(), Instant::now()) {
            session.request_keyframe();
        }
    }
}

/// When a decoder thread asks its session for a keyframe.
///
/// A decoder that starts waiting for a picture it can start at asks at once, and again each
/// [`KEYFRAME_RETRY`] it goes on waiting; one that recovered asks afresh at its next loss.
#[derive(Debug)]
struct KeyframeAsks {
    /// When the decoder last asked while it waits.
    asked: Option<Instant>,
}

impl KeyframeAsks {
    /// Starts as if a keyframe was asked for at `start`, as the device sends every new session
    /// one.
    fn new(start: Instant) -> Self {
        Self { asked: Some(start) }
    }

    /// When the next ask is due, if the decoder is `waiting`.
    fn due(&self, waiting: bool) -> Option<Instant> {
        self.asked
            .filter(|_| waiting)
            .map(|asked| asked + KEYFRAME_RETRY)
    }

    /// Notes that the decoder took a picture it can start at, ending its wait.
    fn recovered(&mut self) {
        self.asked = None;
    }

    /// Returns whether to ask for a keyframe at `now`, with the decoder `waiting` or not.
    fn ask(&mut self, waiting: bool, now: Instant) -> bool {
        if !waiting {
            self.recovered();
            return false;
        }
        if self.asked.is_some_and(|asked| now < asked + KEYFRAME_RETRY) {
            return false;
        }
        self.asked = Some(now);
        true
    }
}

/// Hands the newest picture of `pass` out to the renderer and ends the latency log lines
/// of the pass's units; returns `false` once the window is gone.
fn hand_out(
    decoder: &mut Decoder,
    pass: &mut Vec<(u64, Unit)>,
    output: &DecoderOutput,
    window: &WindowProxy,
) -> bool {
    match decoder.take_picture() {
        Ok(Some(frame)) => {
            // Settling logs the superseded units, which the hand-out time leaves out.
            let handed_out = Instant::now();
            let unit = settle(pass, frame.tag(), output);
            let ready = ReadyFrame {
                handed_out,
                report: PictureReport {
                    codec: unit.as_ref().map(|unit| unit.codec),
                    backend: decoder.backend(),
                    size: frame.size(),
                    reach: unit.as_ref().map(|unit| unit.message.reach),
                    local_pointer: unit.as_ref().is_some_and(|unit| unit.message.local_pointer),
                    choice: unit.as_ref().and_then(|unit| unit.message.choice),
                },
                unit,
                frame,
            };
            let Put {
                needs_wakeup,
                replaced,
            } = output.slot.put(ready);
            if let Some(ReadyFrame {
                handed_out,
                unit: Some(unit),
                ..
            }) = replaced
            {
                unit.log(Fate::Replaced { handed_out });
            }
            output.arrived.notify_one();
            if needs_wakeup && window.send_event(UserEvent::FrameReady).is_err() {
                return false;
            }
        }
        Ok(None) => {
            for (_, unit) in pass.drain(..) {
                unit.log(Fate::NoPicture);
            }
        }
        Err(err) => {
            tracing::warn!(%err, "handing out the decoded picture failed");
            for (_, unit) in pass.drain(..) {
                output.skip(&unit, Fate::Failed);
            }
        }
    }
    true
}

/// Empties `pass`, ending the lines of its units but the one tagged `picture`, whose
/// picture the decoder handed out, and returns that one.
fn settle(
    pass: &mut Vec<(u64, Unit)>,
    picture: Option<u64>,
    output: &DecoderOutput,
) -> Option<Unit> {
    let mut source = None;
    for (tag, unit) in pass.drain(..) {
        match picture.map(|picture| tag.cmp(&picture)) {
            Some(std::cmp::Ordering::Less) => output.skip(&unit, Fate::Superseded),
            Some(std::cmp::Ordering::Equal) => source = Some(unit),
            Some(std::cmp::Ordering::Greater) | None => unit.log(Fate::NoPicture),
        }
    }
    source
}

/// The session's first access unit: when its first packet was read, and its RTP time.
#[derive(Default)]
struct SessionClock {
    origin: Option<(Instant, u32)>,
}

impl SessionClock {
    /// Returns how much later than the first access unit's pace, by RTP time, the first
    /// packet of the access unit of `rtp_time` was read, at `received`.
    fn drift_ms(&mut self, received: Instant, rtp_time: u32) -> f64 {
        let (origin, origin_rtp_time) = *self.origin.get_or_insert((received, rtp_time));
        let elapsed = received.saturating_duration_since(origin).as_secs_f64();
        // The video clock runs at 90 kHz and wraps around after 13 hours.
        let media = f64::from(rtp_time.wrapping_sub(origin_rtp_time)) / 90_000.0;
        (elapsed - media) * 1000.0
    }
}

/// Returns the `codec` of a session as the video crate names it.
pub fn video_codec(codec: VideoCodec) -> Codec {
    match codec {
        VideoCodec::H264 => Codec::H264,
        VideoCodec::H265 => Codec::H265,
    }
}

fn access_unit(encoded: &EncodedFrame, tag: u64) -> AccessUnit<'_> {
    AccessUnit {
        codec: video_codec(encoded.codec),
        data: &encoded.data,
        after_loss: encoded.after_loss,
        tag,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// Only the newest attempt waits for a busy worker; one that was replaced or ended, and
    /// any at closing, is let go of at once rather than held until the worker comes to it.
    #[test]
    fn the_newest_attempt_waits_in_place_of_older_ones() {
        let next = NextAttempt::default();
        let (first, second, third) = (Arc::new(1), Arc::new(2), Arc::new(3));

        // Two reconnects while the worker is busy leave only the second waiting.
        next.put(Arc::clone(&first));
        next.put(Arc::clone(&second));
        assert_that!(Arc::strong_count(&first), eq(1));
        assert_that!(next.take().as_deref(), some(eq(&2)));

        // Ending another attempt keeps the one that waits; ending it lets go of it.
        next.put(Arc::clone(&third));
        next.remove_if(|attempt| Arc::ptr_eq(attempt, &first));
        assert_that!(Arc::strong_count(&third), eq(2));
        next.remove_if(|attempt| Arc::ptr_eq(attempt, &third));
        assert_that!(Arc::strong_count(&third), eq(1));

        // Closing ends the worker and lets go of the attempt that still waits.
        next.put(Arc::clone(&third));
        next.close();
        assert_that!(Arc::strong_count(&third), eq(1));
        assert_that!(next.take(), none());
    }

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

    /// A picture that was lost 250 ms before the one that shows its change waited that long, and with an
    /// older OS Services only the way counts.
    #[test]
    fn a_change_that_comes_late_waited_to_be_sent() {
        let ms = std::time::Duration::from_millis;
        let now = Instant::now();
        let unit = |changed| Unit {
            received: now,
            handed_over: now,
            delay: Some(ms(2)),
            left_at: Some(1_251_000),
            codec: VideoCodec::H265,
            message: Message {
                encode: Some(ms(1)),
                changed,
                ..Message::of(VideoCodec::H265, &[])
            },
            times: None,
        };
        assert_that!(unit(Some(1_000_000)).delay(), some(eq(ms(252))));
        assert_that!(unit(None).delay(), some(eq(ms(2))));
    }

    /// The picture handed out belongs to the unit whose tag it carries, not to the newest
    /// unit of the pass, which a decoder may have skipped; settling empties the pass.
    #[test]
    fn a_picture_goes_with_the_unit_it_came_from() {
        let start = Instant::now();
        let unit = |millis| Unit {
            received: start + std::time::Duration::from_millis(millis),
            handed_over: start + std::time::Duration::from_millis(millis),
            delay: None,
            left_at: None,
            codec: VideoCodec::H265,
            message: Message::of(VideoCodec::H265, &[]),
            times: None,
        };
        let output = DecoderOutput::default();
        let mut pass = vec![(4, unit(0)), (5, unit(16)), (6, unit(33))];
        let source = settle(&mut pass, Some(5), &output);
        assert_that!(
            source.map(|unit| unit.received),
            some(eq(start + std::time::Duration::from_millis(16)))
        );
        assert_that!(pass, is_empty());
        // The one before it is never shown; the one after may still give a picture.
        assert_that!(output.skipped.load(Ordering::Relaxed), eq(1));

        // A picture of no unit in the pass belongs to none of them.
        let mut pass = vec![(7, unit(50))];
        assert_that!(
            settle(&mut pass, Some(3), &output).map(|unit| unit.received),
            none()
        );
    }

    /// Only the reach carries over from the previous picture.
    #[gtest]
    fn an_unknown_origin_leaves_the_reach_of_the_picture_shown() {
        let left = Reach::named([0, 0, 0x3f, 0xff, 0, 0, 0x7f, 0xff]);
        let picture = |reach| PictureReport {
            codec: None,
            backend: None,
            size: FrameSize {
                width: 1920,
                height: 1080,
            },
            reach,
            local_pointer: false,
            choice: None,
        };
        for (before, new, shown) in [
            (None, None, None),
            (None, Some(left), Some(left)),
            (Some(left), None, Some(left)),
            (Some(left), Some(Reach::ALL), Some(Reach::ALL)),
            (Some(Reach::ALL), None, Some(Reach::ALL)),
        ] {
            let previous = PictureReport {
                choice: Some(1),
                local_pointer: true,
                ..picture(before)
            };
            let after = picture(new).after(Some(previous));
            expect_that!(after, eq(picture(shown)));
        }
        expect_that!(picture(None).after(None), eq(picture(None)));
    }

    /// The keyframe the device sends a new session gets its time; a decoder that still waits
    /// then asks, also when no frame arrives, and asks again only after the retry interval.
    #[test]
    fn a_waiting_decoder_asks_once_per_retry_interval() {
        let start = Instant::now();
        let mut asks = KeyframeAsks::new(start);

        // The session's own keyframe is on its way, so nothing is asked at first.
        assert_that!(
            asks.ask(true, start + Duration::from_millis(100)),
            eq(false)
        );
        assert_that!(asks.due(true), some(eq(start + KEYFRAME_RETRY)));

        // Silence until the retry is due: the decoder asks then, and not again before the
        // next interval ends.
        let retry = start + KEYFRAME_RETRY;
        assert_that!(asks.ask(true, retry), eq(true));
        assert_that!(
            asks.ask(true, retry + Duration::from_millis(300)),
            eq(false)
        );
        assert_that!(asks.due(true), some(eq(retry + KEYFRAME_RETRY)));
    }

    /// A decoder that recovered stops asking, and a loss right after its recovery asks at
    /// once instead of waiting out the interval of the last request.
    #[test]
    fn a_fresh_loss_after_recovery_asks_at_once() {
        let start = Instant::now();
        let mut asks = KeyframeAsks::new(start);
        let retry = start + KEYFRAME_RETRY;
        assert_that!(asks.ask(true, retry), eq(true));

        // The keyframe arrived and the decoder recovered.
        let recovered = retry + Duration::from_millis(300);
        assert_that!(asks.ask(false, recovered), eq(false));
        assert_that!(asks.due(false), none());

        // A new loss half a second later asks at once.
        assert_that!(
            asks.ask(true, recovered + Duration::from_millis(500)),
            eq(true)
        );
    }

    /// A pass that ends the wait and then loses a unit again asks at once after the pass,
    /// since the unit that ended the wait ended the asks of the last request.
    #[test]
    fn a_loss_within_the_pass_that_recovered_asks_at_once() {
        let start = Instant::now();
        let mut asks = KeyframeAsks::new(start);
        let retry = start + KEYFRAME_RETRY;
        assert_that!(asks.ask(true, retry), eq(true));

        // Within one pass: a keyframe ends the wait, and a later unit after a loss starts
        // another.
        asks.recovered();
        assert_that!(asks.ask(true, retry + Duration::from_millis(100)), eq(true));
    }
}
