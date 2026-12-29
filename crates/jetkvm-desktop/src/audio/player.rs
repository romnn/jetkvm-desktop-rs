//! The player of one session: decodes its audio into the playback buffer, and opens, watches and
//! reopens the output.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use jetkvm_desktop_client::audio::{AudioCodec, EncodedAudio};

use super::playout::Playout;
use super::safety::{self, Guard};
use super::system::{Stream, System};
use super::usb::Usb;
use super::{AudioStatus, DeviceSettings, Output, SessionAudio, Sound};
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
    usb: Usb,
    /// The connected device's settings, once read.
    settings: Option<DeviceSettings>,
    /// Whether the session may have audio, once the settings are read: what to watch for, or
    /// why not.
    allowed: Option<Result<Guard, String>>,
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
        usb: Usb::open(),
        settings: None,
        allowed: None,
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
        self.shared.disable_playback();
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
        let allowed = Guard::check(settings.identity, self.usb.devices());
        if let Err(reason) = &allowed {
            tracing::info!(%reason, "audio is off for this session");
        }
        self.allowed = Some(allowed);
        self.settings = Some(settings);
    }

    /// Ends audio for the session when the connected JetKVM may have been attached.
    fn watch_usb(&mut self) {
        let Some(Ok(Guard::JetKvm(identities))) = self.allowed else {
            return;
        };
        let attached = self.usb.poll();
        if !attached.iter().any(|device| identities.matches(device)) {
            return;
        }
        tracing::warn!("a JetKVM was attached to this computer; audio is off for this session");
        if let State::Open(open) = &self.state {
            // The callback plays silence from its next period on, before the output closes.
            open.playout.shared().set_muted(true);
        }
        self.allowed = Some(Err(safety::ATTACHED.into()));
        self.close(None, Instant::now());
    }

    fn close(&mut self, reason: Option<String>, retry_at: Instant) {
        let closed = State::Closed { retry_at, reason };
        // The driver can block while dropping the stream, so report the stop first.
        let _previous = std::mem::replace(&mut self.state, closed);
        self.publish();
    }

    /// Opens the output once the session may have audio and audio arrives, and reopens it
    /// after it failed.
    fn look_after_output(&mut self) {
        let now = Instant::now();
        match &mut self.state {
            State::Closed { retry_at, reason } => {
                let (Some(Ok(guard)), Some(codec)) = (self.allowed.as_ref(), self.codec) else {
                    return;
                };
                if now < *retry_at {
                    return;
                }
                let previous = reason.take();
                match self.open(now, *guard, codec) {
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

    /// Finds the default output, checks that it is safe under the `guard`, and starts playing on
    /// it; returns why the audio stays silent otherwise.
    fn open(&self, now: Instant, guard: Guard, codec: AudioCodec) -> Result<Open, String> {
        let system = System::connect().map_err(|err| format!("{err:#}"))?;
        let default = system.default_output().map_err(|err| format!("{err:#}"))?;
        let muted = self.muted.load(Ordering::Relaxed);
        let endpoint = safety::select(default, guard)?;
        let (playout, feed) = Playout::new(codec, endpoint.endpoint().rate, muted, now)
            .map_err(|err| format!("could not set up audio conversion: {err}"))?;
        let feed = if endpoint.endpoint().hardware.is_physical() {
            feed.with_reference(Arc::clone(&self.shared), endpoint.endpoint().rate, now)
        } else {
            feed
        };
        let stream = system
            .open(&endpoint, feed)
            .map_err(|err| format!("{err:#}"))?;
        Ok(Open {
            stream,
            system,
            playout,
            name: endpoint.endpoint().name.clone(),
            requests: 0,
            last_request: now,
            logged: now,
        })
    }

    /// Sends the window the player's state when it changed.
    fn publish(&mut self) {
        let output = match (&self.allowed, &self.state) {
            (Some(Err(reason)), _) => Output::Off(reason.clone()),
            (_, State::Open(open)) => Output::open(&open.name, &open.playout),
            (_, State::Closed { reason, .. }) => match reason {
                Some(reason) => Output::Silent(reason.clone()),
                None => Output::Waiting,
            },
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
