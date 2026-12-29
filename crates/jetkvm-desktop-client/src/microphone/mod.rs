//! The user's microphone, as one for the programs of the target.
//!
//! A JetKVM plays the voice it gets into the target as a USB microphone, where that is on in its
//! settings, which the client never changes.
//! A computer the client is connected to directly gives its programs the voice for as long as the
//! client asks for that.

mod encoder;

use std::collections::VecDeque;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::json;
use tokio::sync::Notify;

pub(crate) use self::encoder::VoiceEncoder;
use crate::discovery::Kind;
use crate::rpc::{METHOD_NOT_FOUND, RpcError};
use crate::session::{CallError, Session};

/// How old the user's voice may be when it is sent.
///
/// A voice that comes late is worse than a gap.
pub const MOST_AGE: Duration = Duration::from_millis(100);

/// How much later than the end of a recording's last part its next one may begin before that is a gap.
///
/// The system hands them over a little early or late.
pub const GAP: Duration = Duration::from_millis(50);

/// A codec that a device takes the user's voice in, always mono.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceCodec {
    /// G.722 at 16 kHz in packets of 20 ms, for a JetKVM.
    G722,
    /// Opus at 48 kHz in packets of 10 ms, for a computer.
    Opus,
}

impl VoiceCodec {
    /// Its samples per second.
    #[must_use]
    pub fn sample_rate(self) -> u32 {
        match self {
            Self::G722 => 16_000,
            Self::Opus => 48_000,
        }
    }

    /// How long each of its packets lasts.
    #[must_use]
    pub fn packet_time(self) -> Duration {
        match self {
            Self::G722 => Duration::from_millis(20),
            Self::Opus => Duration::from_millis(10),
        }
    }

    /// Returns how many of its samples last so long.
    #[must_use]
    pub fn samples(self, time: Duration) -> u64 {
        let samples = time.as_micros() * u128::from(self.sample_rate()) / 1_000_000;
        u64::try_from(samples).unwrap_or(u64::MAX)
    }
}

/// One packet of the user's voice, which the session encodes only as it sends it.
///
/// So the encoder has seen what the device's decoder sees, and nothing that got too old or that was
/// still waiting at the end.
#[derive(Debug, Clone)]
pub struct VoicePacket {
    /// Its samples in `-1.0..1.0`, for the [`packet_time`](VoiceCodec::packet_time) of the codec.
    pub samples: Vec<f32>,
    /// When its first sample was recorded.
    pub recorded: Instant,
}

/// The way of the user's voice to the device, which [`Session::open_voice`] opens.
///
/// Every clone is the same way.
/// It ends with the session, or once any clone says so, and never opens again.
#[derive(Debug, Clone)]
pub struct Voice(Arc<Line>);

#[derive(Debug)]
struct Line {
    codec: VoiceCodec,
    /// `None` once it has ended.
    ///
    /// Held while a packet goes to the transport, so that none goes there after the end.
    waiting: Mutex<Option<VecDeque<VoicePacket>>>,
    arrived: Notify,
    ended: Notify,
    /// Why the computer ended it, if it did.
    problem: OnceLock<String>,
}

impl Voice {
    pub(crate) fn new(codec: VoiceCodec) -> Self {
        Self(Arc::new(Line {
            codec,
            waiting: Mutex::new(Some(VecDeque::new())),
            arrived: Notify::new(),
            ended: Notify::new(),
            problem: OnceLock::new(),
        }))
    }

    /// Returns the codec that the device takes its packets in.
    #[must_use]
    pub fn codec(&self) -> VoiceCodec {
        self.0.codec
    }

    /// Whether what [`Self::send`] takes still reaches the device.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.0.waiting.lock().is_some()
    }

    /// Sends a packet, unless it gets older than [`MOST_AGE`] before the session comes to it.
    pub fn send(&self, packet: VoicePacket) {
        if let Some(waiting) = self.0.waiting.lock().as_mut() {
            forget_old(waiting);
            waiting.push_back(packet);
        }
        self.0.arrived.notify_one();
    }

    /// Ends it: once this returns, nothing more goes to the transport.
    pub fn end(&self) {
        *self.0.waiting.lock() = None;
        self.0.ended.notify_one();
    }

    /// Ends it, as the computer says that its programs do not hear it any more.
    pub(crate) fn lose(&self, problem: String) {
        self.0.problem.get_or_init(|| problem);
        self.end();
    }

    /// Returns why the computer's programs do not hear it any more, if the computer ended it.
    #[must_use]
    pub fn problem(&self) -> Option<&str> {
        self.0.problem.get().map(String::as_str)
    }

    /// Waits until it has ended, for the one task that does.
    pub async fn ended(&self) {
        while self.is_open() {
            self.0.ended.notified().await;
        }
    }

    /// Waits until there may be a packet to hand over, for ever once it has ended.
    pub(crate) async fn arrived(&self) {
        while self
            .0
            .waiting
            .lock()
            .as_ref()
            .is_none_or(VecDeque::is_empty)
        {
            self.0.arrived.notified().await;
        }
    }

    /// Hands the next packet to `transport`, if one is there and it has not ended.
    pub(crate) fn hand_over(&self, transport: impl FnOnce(VoicePacket)) {
        if let Some(waiting) = self.0.waiting.lock().as_mut() {
            forget_old(waiting);
            if let Some(packet) = waiting.pop_front() {
                transport(packet);
            }
        }
    }
}

fn forget_old(waiting: &mut VecDeque<VoicePacket>) {
    while waiting
        .front()
        .is_some_and(|packet| packet.recorded.elapsed() > MOST_AGE)
    {
        waiting.pop_front();
    }
}

/// The RTP time of the user's voice on the session's audio line.
///
/// It goes on from one [`Voice`] to the next, and never back.
#[derive(Debug)]
pub(crate) struct VoiceTime {
    since: Instant,
    /// The place after the last packet, in samples of the codec, which stays the same.
    next: u64,
}

impl VoiceTime {
    pub(crate) fn new() -> Self {
        Self {
            since: Instant::now(),
            next: 0,
        }
    }

    /// Returns the place of a packet whose first sample was `recorded` then.
    ///
    /// Packets follow on each other by the microphone's clock, which differs a little from this one, and
    /// only a gap in the recording is one here.
    pub(crate) fn place(&mut self, recorded: Instant, codec: VoiceCodec) -> u64 {
        let place = codec.samples(recorded.saturating_duration_since(self.since));
        if place > self.next + codec.samples(GAP) {
            self.next = place;
        }
        let place = self.next;
        self.next += codec.samples(codec.packet_time());
        place
    }
}

/// The session's hold on a voice, which ends with it.
#[derive(Debug)]
pub(crate) struct Carried(pub(crate) Voice);

impl Drop for Carried {
    fn drop(&mut self) {
        let Self(voice) = self;
        voice.end();
    }
}

/// The code of a computer's error when its programs cannot hear the user.
///
/// Its message says why, or what somebody there has to do.
pub const NO_MICROPHONE: i64 = -32000;

/// What the device does with the user's voice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Offer {
    /// It gives it to the target's programs.
    Takes,
    /// It could, but its USB microphone is off in its settings.
    Off,
    /// Its USB microphone is on in its settings, but the target does not have it.
    Inactive,
    /// The computer could have one, once somebody there does this.
    Needs(String),
    /// It has no microphone for the target.
    Nothing,
}

/// Asks the device what it does with the user's voice.
///
/// # Errors
///
/// Returns [`CallError`] when the device does not answer, or not as expected.
pub async fn offer(session: &Session) -> Result<Offer, CallError> {
    #[derive(Deserialize)]
    struct State {
        enabled: bool,
        /// Only a JetKVM says this, as a computer adds its microphone when it is asked to.
        active: Option<bool>,
    }
    // The answer to the offer says whether anything can be sent on the audio line at all.
    if session.voice_codec().is_none() {
        return Ok(Offer::Nothing);
    }
    match session.call("getMicrophoneState", json!({})).await {
        Ok(state) => {
            let State { enabled, active } =
                serde_json::from_value(state).map_err(CallError::Answer)?;
            Ok(match (enabled, active) {
                (false, _) => Offer::Off,
                (true, Some(false)) => Offer::Inactive,
                (true, _) => Offer::Takes,
            })
        }
        Err(CallError::Rpc(RpcError {
            code: NO_MICROPHONE,
            message,
            ..
        })) if session.kind() == Kind::Computer => Ok(Offer::Needs(message)),
        // A computer that can have no microphone does not know the call, and neither does old
        // firmware.
        Err(CallError::Rpc(RpcError {
            code: METHOD_NOT_FOUND,
            ..
        })) => Ok(Offer::Nothing),
        Err(err) => Err(err),
    }
}

/// Adds the microphone to a computer the client is connected to directly, or removes it.
///
/// A JetKVM has its own all the time.
///
/// # Errors
///
/// Returns [`CallError`] when the computer cannot add one, or the session ends.
pub async fn switch(session: &Session, on: bool) -> Result<(), CallError> {
    if session.kind() == Kind::Computer {
        let enabled = json!({"enabled": on, "notifyEnded": true});
        session.call("guestMicrophoneSet", enabled).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use googletest::prelude::*;

    use super::*;

    fn packet(number: u8, recorded: Instant) -> VoicePacket {
        let samples = vec![f32::from(number)];
        VoicePacket { samples, recorded }
    }

    fn next(voice: &Voice) -> Option<f32> {
        let mut next = None;
        voice.hand_over(|packet| next = packet.samples.first().copied());
        next
    }

    /// What got old while it waited is not sent, and the end waits for a packet on its way to the
    /// transport.
    #[gtest]
    fn only_fresh_speech_goes_out_and_none_after_the_end() -> googletest::Result<()> {
        let old = Instant::now().checked_sub(2 * MOST_AGE).or_fail()?;
        // Stays fresh, however slow the computer is.
        let now = Instant::now() + Duration::from_secs(600);
        let voice = Voice::new(VoiceCodec::Opus);
        voice.send(packet(1, old));
        voice.send(packet(2, now));
        voice.send(packet(3, now));
        expect_that!(next(&voice), some(eq(2.0)));
        voice.hand_over(|_| expect_that!(voice.0.waiting.is_locked(), eq(true)));

        voice.send(packet(4, now));
        voice.end();
        voice.send(packet(5, now));
        expect_that!(next(&voice), none());
        expect_that!(voice.is_open(), eq(false));
        Ok(())
    }

    /// A gap in the recording is one in RTP time, a clock that is a little off is none, and a voice that
    /// begins before the end of the last one follows on it.
    #[gtest]
    fn rtp_time_never_goes_back() {
        let mut time = VoiceTime::new();
        let start = time.since + Duration::from_secs(1);
        let mut place = |milliseconds| {
            let recorded = start + Duration::from_millis(milliseconds);
            time.place(recorded, VoiceCodec::Opus)
        };
        expect_that!(place(0), eq(48_000));
        expect_that!(place(12), eq(48_480));
        expect_that!(place(300), eq(48_000 + 300 * 48));
        expect_that!(place(280), eq(48_000 + 310 * 48));
        expect_that!(place(281), eq(48_000 + 320 * 48));
    }
}
