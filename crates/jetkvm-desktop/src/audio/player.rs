//! The player of one session: decodes its audio into the playback buffer, and opens, watches and
//! reopens the output.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use jetkvm_desktop_client::audio::{AudioCodec, EncodedAudio};

use super::playout::Playout;
use super::system::{Stream, System};
use super::usb::Usb;
use super::{
    ATTACHED, AudioStatus, DeviceSettings, Output, SessionAudio, Sound, THIS_COMPUTER, Target,
};
use crate::{UserEvent, WindowProxy};

/// How long the player waits for a packet before it looks after the output.
const TICK: Duration = Duration::from_millis(20);

/// How long after a failure the output is tried again first, doubling up to
/// [`LAST_RETRY`].
const FIRST_RETRY: Duration = Duration::from_secs(1);
const LAST_RETRY: Duration = Duration::from_secs(30);

/// How long an open output may go without asking for audio before it counts as failed.
const STALLED: Duration = Duration::from_secs(1);

/// How often the playback buffer's state is logged while it plays.
const LOG_INTERVAL: Duration = Duration::from_secs(10);

/// The wait before the output is tried again, which doubles with each failure in a row.
struct Backoff {
    delay: Duration,
}

impl Backoff {
    const fn new() -> Self {
        Self { delay: FIRST_RETRY }
    }

    /// Returns when to try again after an attempt that failed just now.
    ///
    /// The wait counts from the attempt's end, so an attempt that took long to fail still
    /// waits the whole delay.
    fn after_failure(&mut self) -> Instant {
        let at = Instant::now() + self.delay;
        self.delay = (self.delay * 2).min(LAST_RETRY);
        at
    }

    fn reset(&mut self) {
        self.delay = FIRST_RETRY;
    }
}

/// The output while it plays.
struct Open {
    #[expect(dead_code, reason = "the output plays until the stream is dropped")]
    stream: Stream,
    /// The connection the stream plays through, dropped after it.
    #[expect(
        dead_code,
        reason = "the stream plays through the connection while it lives"
    )]
    system: System,
    playout: Playout,
    name: String,
    /// How many requests the player saw at its last check.
    requests: u64,
    last_request: Instant,
    logged: Instant,
}

/// What the output does.
enum State {
    /// Not open; tried at `retry_at`, and silent for `reason` after a failed try.
    Closed {
        retry_at: Instant,
        reason: Option<String>,
    },
    Open(Box<Open>),
}

/// The player's state, all owned by its thread.
struct Player<'a> {
    window: &'a WindowProxy,
    /// Whether the user muted the audio.
    muted: &'a AtomicBool,
    /// Attached USB devices, watched while connected to a JetKVM.
    usb: Option<Usb>,
    /// The connected device's settings, once read.
    settings: Option<DeviceSettings>,
    /// Why audio is off because this session shows this computer.
    blocked: Option<&'static str>,
    /// The codec the device sends, once a packet arrived.
    codec: Option<AudioCodec>,
    state: State,
    retry: Backoff,
    shared: Arc<SessionAudio>,
}

/// Plays the `sound` of a session until that ends, silently while `muted`, and reports to the
/// `window`.
pub fn run(sound: Sound, muted: &AtomicBool, window: &WindowProxy) {
    let Sound {
        packets,
        mut settings,
        shared,
    } = sound;
    // What arrived until now is too old to play.
    while packets.try_recv().is_ok() {}
    let mut player = Player {
        window,
        muted,
        usb: None,
        settings: None,
        blocked: None,
        codec: None,
        state: State::Closed {
            retry_at: Instant::now(),
            reason: None,
        },
        retry: Backoff::new(),
        shared,
    };
    loop {
        let packet = packets.recv_timeout(TICK);
        // Dropping the player silences the output.
        if player.shared.ended.load(Ordering::Relaxed) {
            break;
        }
        match packet {
            Ok(packet) => player.on_packet(&packet),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        if let Ok(settings) = settings.try_recv() {
            player.on_settings(settings);
        }
        player.watch_usb();
        player.look_after_output();
        player.publish();
    }
}

impl Drop for Player<'_> {
    fn drop(&mut self) {
        self.shared.status.send_replace(None);
    }
}

impl Player<'_> {
    fn on_packet(&mut self, packet: &EncodedAudio) {
        self.codec = Some(packet.codec);
        if let State::Open(open) = &mut self.state
            && let Err(err) = open.playout.push(packet, Instant::now())
        {
            tracing::warn!(%err, "could not set up audio conversion");
            let retry_at = self.retry.after_failure();
            self.close(
                Some(format!("could not set up audio conversion: {err}")),
                retry_at,
            );
        }
    }

    fn on_settings(&mut self, settings: DeviceSettings) {
        self.blocked = match settings.target {
            Target::ThisComputer => Some(THIS_COMPUTER),
            Target::Computer => None,
            Target::JetKvm(configured) => {
                let usb = Usb::open();
                let blocked = usb.has_jetkvm(configured).then_some(ATTACHED);
                self.usb = Some(usb);
                blocked
            }
        };
        if let Some(reason) = self.blocked {
            tracing::info!(reason, "audio is off for this session");
        }
        self.settings = Some(settings);
    }

    /// Updates audio playback when a JetKVM is attached to or detached from this computer.
    fn watch_usb(&mut self) {
        let (
            Some(usb),
            Some(DeviceSettings {
                target: Target::JetKvm(configured),
                ..
            }),
        ) = (&mut self.usb, &self.settings)
        else {
            return;
        };
        usb.poll();
        let blocked = usb.has_jetkvm(*configured).then_some(ATTACHED);
        if blocked == self.blocked {
            return;
        }
        self.blocked = blocked;
        if blocked.is_some() {
            tracing::warn!("a JetKVM was attached to this computer; audio is off");
            if let State::Open(open) = &self.state {
                // The callback plays silence from its next period on, before the output closes.
                open.playout.shared().set_muted(true);
            }
            self.close(None, Instant::now());
        } else {
            tracing::info!("the JetKVM was detached from this computer; audio can play again");
            self.retry.reset();
        }
    }

    fn close(&mut self, reason: Option<String>, retry_at: Instant) {
        let closed = State::Closed { retry_at, reason };
        // The driver can block while dropping the stream, so publish the new state first.
        let _previous = std::mem::replace(&mut self.state, closed);
        self.publish();
    }

    /// Opens the output once the session may have audio and audio arrives, and reopens it
    /// after it failed.
    fn look_after_output(&mut self) {
        let now = Instant::now();
        match &mut self.state {
            State::Closed { retry_at, reason } => {
                let (Some(settings), None, Some(codec)) =
                    (&self.settings, self.blocked, self.codec)
                else {
                    return;
                };
                if now < *retry_at {
                    return;
                }
                let previous = reason.take();
                match self.open(now, settings.target, codec) {
                    Ok(open) => {
                        tracing::info!(output = %open.name, "audio output opened");
                        self.retry.reset();
                        self.state = State::Open(Box::new(open));
                    }
                    Err(reason) => {
                        // A retry that fails alike is not news.
                        if previous.as_ref() != Some(&reason) {
                            tracing::info!(%reason, "audio stays silent");
                        }
                        self.state = State::Closed {
                            retry_at: self.retry.after_failure(),
                            reason: Some(reason),
                        };
                    }
                }
            }
            State::Open(open) => {
                let shared = open.playout.shared();
                shared.set_muted(self.muted.load(Ordering::Relaxed));
                let requests = shared.requests();
                let failure = if shared.failed() {
                    Some("the output failed")
                } else if requests != open.requests {
                    open.requests = requests;
                    open.last_request = now;
                    None
                } else if now.duration_since(open.last_request) >= STALLED {
                    Some("the output stopped")
                } else {
                    None
                };
                if let Some(reason) = failure {
                    tracing::warn!(output = %open.name, reason, "reopening the audio output");
                    self.close(Some(reason.into()), now);
                    return;
                }
                if now.duration_since(open.logged) >= LOG_INTERVAL {
                    open.logged = now;
                    let counts = open.playout.counts();
                    tracing::debug!(
                        target_ms = open.playout.target().as_millis(),
                        level_ms = open.playout.level().as_millis(),
                        ?counts,
                        "audio"
                    );
                }
            }
        }
    }

    /// Finds the default output and starts playing on it; returns why the audio stays silent
    /// otherwise.
    fn open(&self, now: Instant, target: Target, codec: AudioCodec) -> Result<Open, String> {
        let system = System::connect().map_err(|err| format!("{err:#}"))?;
        let Some(endpoint) = system.default_output().map_err(|err| format!("{err:#}"))? else {
            return Err("there is no default output".into());
        };
        let muted = self.muted.load(Ordering::Relaxed);
        let (playout, mut feed) = Playout::new(codec, endpoint.rate, muted, now)
            .map_err(|err| format!("could not set up audio conversion: {err}"))?;
        if matches!(target, Target::Computer) {
            feed.gain = 1.0;
        }
        let stream = system
            .open(&endpoint, feed)
            .map_err(|err| format!("{err:#}"))?;
        Ok(Open {
            stream,
            system,
            playout,
            name: endpoint.name,
            requests: 0,
            last_request: now,
            logged: now,
        })
    }

    /// Sends the window the player's state when it changed.
    fn publish(&mut self) {
        let output = match (self.blocked, &self.state) {
            (Some(reason), _) => Output::Off(reason.into()),
            (
                None,
                State::Closed {
                    reason: Some(reason),
                    ..
                },
            ) => Output::Silent(reason.clone()),
            _ => Output::Ready,
        };
        let status = AudioStatus {
            enabled: self.settings.as_ref().and_then(|settings| settings.enabled),
            codec: self.codec,
            output,
        };
        let changed = self.shared.status.send_if_modified(|published| {
            if published.as_ref() == Some(&status) {
                return false;
            }
            *published = Some(status);
            true
        });
        if changed && self.window.send_event(UserEvent::Audio).is_err() {
            tracing::debug!("audio status after the window closed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// The wait counts from the failure, and doubles up to its longest.
    #[test]
    fn retries_wait_from_the_failure_and_back_off() {
        let mut backoff = Backoff::new();
        // An attempt that took a while to fail
        std::thread::sleep(Duration::from_millis(20));
        let failed = Instant::now();
        assert_that!(backoff.after_failure(), ge(failed + FIRST_RETRY));
        for _ in 0..10 {
            backoff.after_failure();
        }
        assert_that!(backoff.delay, eq(LAST_RETRY));
        backoff.reset();
        assert_that!(backoff.delay, eq(FIRST_RETRY));
    }
}
