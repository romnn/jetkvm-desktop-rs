//! The user's microphone, as one for the programs of the target.
//!
//! A computer the client is connected to directly adds a microphone for as long as the client asks
//! for one.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::json;
use tokio::sync::Notify;

use crate::rpc::{METHOD_NOT_FOUND, RpcError};
use crate::session::{CallError, Session};

/// The samples per second of the user's voice, the ones of Opus.
pub const VOICE_RATE: u32 = 48_000;

/// How long each packet of it lasts.
pub const PACKET_TIME: Duration = Duration::from_millis(10);

/// How old the user's voice may be when it is sent.
///
/// A voice that comes late is worse than a gap.
pub const MOST_AGE: Duration = Duration::from_millis(100);

/// How much later than the end of a recording's last part its next one may begin before that is a gap.
///
/// The system hands them over a little early or late.
pub const GAP: Duration = Duration::from_millis(50);

/// One packet of the user's voice, in Opus.
#[derive(Debug, Clone)]
pub struct VoicePacket {
    /// The payload.
    pub data: Arc<[u8]>,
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
    /// `None` once it has ended.
    ///
    /// Held while a packet goes to the transport, so that none goes there after the end.
    waiting: Mutex<Option<VecDeque<VoicePacket>>>,
    arrived: Notify,
    ended: Notify,
}

impl Voice {
    pub(crate) fn new() -> Self {
        Self(Arc::new(Line {
            waiting: Mutex::new(Some(VecDeque::new())),
            arrived: Notify::new(),
            ended: Notify::new(),
        }))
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
    /// The place after the last packet, in samples of [`VOICE_RATE`].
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
    pub(crate) fn place(&mut self, recorded: Instant) -> u64 {
        let place = samples(recorded.saturating_duration_since(self.since));
        if place > self.next + samples(GAP) {
            self.next = place;
        }
        let place = self.next;
        self.next += samples(PACKET_TIME);
        place
    }
}

/// Returns how many samples of [`VOICE_RATE`] last so long.
fn samples(time: Duration) -> u64 {
    let samples = time.as_micros() * u128::from(VOICE_RATE) / 1_000_000;
    u64::try_from(samples).unwrap_or(u64::MAX)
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

/// Asks whether the device can give the target's programs the user's voice.
///
/// # Errors
///
/// Returns [`CallError`] when the device does not answer, or not as expected.
pub async fn is_offered(session: &Session) -> Result<bool, CallError> {
    #[derive(Deserialize)]
    struct State {
        enabled: bool,
    }
    // The answer to the offer says whether anything can be sent on the audio line at all.
    if !session.takes_voice() {
        return Ok(false);
    }
    match session.call("getMicrophoneState", json!({})).await {
        Ok(state) => {
            let State { enabled } = serde_json::from_value(state).map_err(CallError::Answer)?;
            Ok(enabled)
        }
        // One that can have no microphone does not know the call.
        Err(CallError::Rpc(RpcError {
            code: METHOD_NOT_FOUND,
            ..
        })) => Ok(false),
        Err(err) => Err(err),
    }
}

/// Adds the microphone to a computer the client is connected to directly, or removes it.
///
/// # Errors
///
/// Returns [`CallError`] when the computer cannot add one, or the session ends.
pub async fn switch(session: &Session, on: bool) -> Result<(), CallError> {
    let enabled = json!({"enabled": on});
    session.call("guestMicrophoneSet", enabled).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use googletest::prelude::*;

    use super::*;

    fn packet(number: u8, recorded: Instant) -> VoicePacket {
        let data = Arc::from([number]);
        VoicePacket { data, recorded }
    }

    fn next(voice: &Voice) -> Option<u8> {
        let mut next = None;
        voice.hand_over(|packet| next = packet.data.first().copied());
        next
    }

    /// What got old while it waited is not sent, and the end waits for a packet on its way to the
    /// transport.
    #[gtest]
    fn only_fresh_speech_goes_out_and_none_after_the_end() -> googletest::Result<()> {
        let now = Instant::now();
        let old = now.checked_sub(2 * MOST_AGE).or_fail()?;
        let voice = Voice::new();
        voice.send(packet(1, old));
        voice.send(packet(2, now));
        voice.send(packet(3, now));
        expect_that!(next(&voice), some(eq(2)));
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
        let mut place = |milliseconds| time.place(start + Duration::from_millis(milliseconds));
        expect_that!(place(0), eq(48_000));
        expect_that!(place(12), eq(48_480));
        expect_that!(place(300), eq(48_000 + 300 * 48));
        expect_that!(place(280), eq(48_000 + 310 * 48));
        expect_that!(place(281), eq(48_000 + 320 * 48));
    }
}
