//! The player of one connection attempt: one thread that decodes the session's audio into
//! the playback buffer, and opens, watches and reopens the output.

use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use jetkvm_desktop_client::audio::{AudioCodec, EncodedAudio};
use winit::event_loop::EventLoopProxy;

use super::playout::Playout;
use super::safety::{self, Identities};
use super::system::{Stream, System};
use super::usb::Usb;
use super::{AudioStatus, Control, DeviceSettings, Output};
use crate::UserEvent;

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
    /// The frames the output had asked for when last looked at.
    played: u64,
    /// When the output last asked for more.
    played_at: Instant,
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
struct Player {
    proxy: EventLoopProxy<UserEvent>,
    usb: Usb,
    /// The connected device's settings, once read.
    settings: Option<DeviceSettings>,
    /// Whether the session may have audio, once the settings are read: the identities to
    /// watch for, or why not.
    allowed: Option<Result<Identities, String>>,
    muted: bool,
    /// The codec the device sends, once a packet arrived.
    codec: Option<AudioCodec>,
    state: State,
    retry: Backoff,
    published: Option<AudioStatus>,
}

/// Plays the session's `packets` until the session ends, taking `controls` from the
/// connection and the window, and reporting its state to the window.
pub fn run(
    packets: &Receiver<EncodedAudio>,
    controls: &Receiver<Control>,
    proxy: EventLoopProxy<UserEvent>,
) {
    let mut player = Player {
        proxy,
        usb: Usb::open(),
        settings: None,
        allowed: None,
        // The window says so with every session, and nothing may be heard before.
        muted: true,
        codec: None,
        state: State::Closed {
            retry_at: Instant::now(),
            reason: None,
        },
        retry: Backoff::new(),
        published: None,
    };
    loop {
        match packets.recv_timeout(TICK) {
            Ok(packet) => player.on_packet(&packet),
            Err(RecvTimeoutError::Timeout) => {}
            // The session ended; dropping the player silences the output.
            Err(RecvTimeoutError::Disconnected) => break,
        }
        while let Ok(control) = controls.try_recv() {
            player.on_control(control);
        }
        player.watch_usb();
        player.look_after_output();
        player.publish();
    }
}

impl Player {
    fn on_packet(&mut self, packet: &EncodedAudio) {
        self.codec = Some(packet.codec);
        if let State::Open(open) = &mut self.state {
            open.playout.push(packet, Instant::now());
        }
    }

    fn on_control(&mut self, control: Control) {
        match control {
            Control::Settings(settings) => {
                let allowed = Identities::check(settings.identity, self.usb.devices());
                if let Err(reason) = &allowed {
                    tracing::info!(%reason, "audio is off for this session");
                }
                self.allowed = Some(allowed);
                self.settings = Some(settings);
            }
            Control::SetMuted(muted) => {
                self.muted = muted;
                if let State::Open(open) = &self.state {
                    open.playout.shared().set_muted(muted);
                }
            }
        }
    }

    /// Ends audio for the session when the connected JetKVM may have been attached.
    fn watch_usb(&mut self) {
        let attached = self.usb.poll();
        let Some(Ok(identities)) = &self.allowed else {
            return;
        };
        if !attached.iter().any(|device| identities.matches(device)) {
            return;
        }
        tracing::warn!("a JetKVM was attached to this computer; audio is off for this session");
        if let State::Open(open) = &self.state {
            // The callback plays silence from its next period on, before the output closes.
            open.playout.shared().set_muted(true);
        }
        self.allowed = Some(Err(safety::ATTACHED.into()));
        self.state = State::Closed {
            retry_at: Instant::now(),
            reason: None,
        };
    }

    /// Opens the output once the session may have audio and audio arrives, and reopens it
    /// after it failed.
    fn look_after_output(&mut self) {
        let now = Instant::now();
        match &mut self.state {
            State::Closed { retry_at, reason } => {
                let Some(Ok(identities)) = self.allowed else {
                    return;
                };
                if self.codec.is_none() || now < *retry_at {
                    return;
                }
                let previous = reason.take();
                match self.open(now, identities) {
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
                let played = shared.played();
                let failure = if shared.failed() {
                    Some("the output failed")
                } else if played != open.played {
                    open.played = played;
                    open.played_at = now;
                    None
                } else if now.duration_since(open.played_at) >= STALLED {
                    Some("the output stopped")
                } else {
                    None
                };
                if let Some(reason) = failure {
                    tracing::warn!(output = %open.name, reason, "reopening the audio output");
                    self.state = State::Closed {
                        retry_at: now,
                        reason: Some(reason.into()),
                    };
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

    /// Finds the default output, checks that it is safe and no device with one of the
    /// connected JetKVM's `identities`, and starts playing on it; returns why the audio stays
    /// silent otherwise.
    fn open(&self, now: Instant, identities: Identities) -> Result<Open, String> {
        let system = System::connect().map_err(|err| format!("{err:#}"))?;
        let default = system.default_output().map_err(|err| format!("{err:#}"))?;
        let endpoint = safety::select(default, identities)?;
        let (playout, feed) = Playout::new(endpoint.endpoint().rate, self.muted, now);
        let stream = system
            .open(&endpoint, feed)
            .map_err(|err| format!("{err:#}"))?;
        Ok(Open {
            stream,
            system,
            playout,
            name: endpoint.endpoint().name.clone(),
            played: 0,
            played_at: now,
            logged: now,
        })
    }

    /// Sends the window the player's state when it changed.
    fn publish(&mut self) {
        let output = match (&self.allowed, &self.state) {
            (Some(Err(reason)), _) => Output::Off(reason.clone()),
            (_, State::Open(open)) => Output::Playing {
                name: open.name.clone(),
                buffer: open.playout.target(),
            },
            (_, State::Closed { reason, .. }) => match reason {
                Some(reason) => Output::Silent(reason.clone()),
                None => Output::Waiting,
            },
        };
        let status = AudioStatus {
            enabled: self.settings.as_ref().and_then(|settings| settings.enabled),
            codec: self.codec,
            output,
            muted: self.muted,
        };
        if self.published.as_ref() != Some(&status) {
            self.published = Some(status.clone());
            if self.proxy.send_event(UserEvent::Audio(status)).is_err() {
                tracing::debug!("audio status after the window closed");
            }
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
