//! The player of one connection attempt: one thread that decodes the session's audio into
//! the playback buffer, and opens, watches and reopens the output.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use jetkvm_client::audio::{AudioCodec, EncodedAudio};
use winit::event_loop::EventLoopProxy;

use super::playout::{Playout, Shared};
use super::safety::{self, Identities, Mute};
use super::system::{self, Stream};
use super::usb::Usb;
use super::{AudioStatus, Control, DeviceSettings, Output};
use crate::UserEvent;

/// How long the player waits for a packet before it looks after the output.
const TICK: Duration = Duration::from_millis(20);

/// The gain of playback, about −12 dB, so the target's audio starts at a moderate volume.
const GAIN: f32 = 0.25;

/// How long after a failure the output is tried again first, doubling up to
/// [`LAST_RETRY`].
const FIRST_RETRY: Duration = Duration::from_secs(1);
const LAST_RETRY: Duration = Duration::from_secs(30);

/// How long an open output may go without asking for audio before it counts as failed.
const STALLED: Duration = Duration::from_secs(1);

/// How often the playback buffer's state is logged while it plays.
const LOG_INTERVAL: Duration = Duration::from_secs(10);

/// The output while it plays.
struct Open {
    #[expect(dead_code, reason = "the output plays until the stream is dropped")]
    stream: Stream,
    playout: Playout,
    shared: Arc<Shared>,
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
    identities: Identities,
    /// Whether playback is muted, decided once the device's settings are read.
    mute: Option<Mute>,
    /// The codec the device sends, once a packet arrived.
    codec: Option<AudioCodec>,
    state: State,
    retry: Duration,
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
        identities: Identities::default(),
        mute: None,
        codec: None,
        state: State::Closed {
            retry_at: Instant::now(),
            reason: None,
        },
        retry: FIRST_RETRY,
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
                if let Some(identity) = &settings.identity {
                    self.identities = Identities::with_configured(identity);
                }
                let descriptors = self.descriptors();
                let identities = settings.identity.as_ref().map(|_| &self.identities);
                self.mute = Some(Mute::start(
                    descriptors.as_deref().map_err(String::as_str),
                    identities,
                ));
                self.settings = Some(settings);
            }
            Control::SetMuted(muted) => {
                if let Some(mute) = &mut self.mute {
                    mute.set_by_user(muted);
                }
            }
        }
        self.apply_mute();
    }

    /// Mutes playback when a JetKVM is attached while it runs.
    fn watch_usb(&mut self) {
        let attached = self.usb.poll();
        if let Some(mute) = &mut self.mute {
            for device in &attached {
                mute.on_attached(device, &self.identities);
            }
        }
        if !attached.is_empty() {
            self.apply_mute();
        }
    }

    /// Opens the output once the device's settings are known and audio arrives, and
    /// reopens it after it failed.
    fn look_after_output(&mut self) {
        let now = Instant::now();
        match &mut self.state {
            State::Closed { retry_at, reason } => {
                if self.mute.is_none() || self.codec.is_none() || now < *retry_at {
                    return;
                }
                let previous = reason.take();
                match self.open(now) {
                    Ok(open) => {
                        tracing::info!(output = %open.name, "audio output opened");
                        self.retry = FIRST_RETRY;
                        self.state = State::Open(Box::new(open));
                    }
                    Err(reason) => {
                        // A retry that fails alike is not news.
                        if previous.as_ref() != Some(&reason) {
                            tracing::info!(%reason, "audio stays silent");
                        }
                        self.state = State::Closed {
                            retry_at: now + self.retry,
                            reason: Some(reason),
                        };
                        self.retry = (self.retry * 2).min(LAST_RETRY);
                    }
                }
            }
            State::Open(open) => {
                let played = open.shared.played();
                if played != open.played {
                    open.played = played;
                    open.played_at = now;
                } else if now.duration_since(open.played_at) >= STALLED {
                    tracing::warn!(output = %open.name, "the audio output stopped; reopening it");
                    self.state = State::Closed {
                        retry_at: now,
                        reason: Some("the output stopped".into()),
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

    /// Finds the default output, checks that it is safe, and starts playing on it; returns
    /// why the audio stays silent otherwise.
    fn open(&self, now: Instant) -> Result<Open, String> {
        // Without the attached USB devices, no output can be traced safely.
        let devices = self
            .usb
            .devices()
            .map_err(|reason| format!("whether a JetKVM is attached cannot be told: {reason}"))?;
        let default = system::default_output(&devices).map_err(|err| format!("{err:#}"))?;
        let endpoint = safety::select(default, &self.identities)?;
        let muted = self.mute.as_ref().is_none_or(|mute| mute.muted);
        let shared = Arc::new(Shared::new(muted, GAIN));
        let (playout, feed) = Playout::new(endpoint.endpoint().rate, Arc::clone(&shared), now);
        let stream = system::open(&endpoint, feed).map_err(|err| format!("{err:#}"))?;
        Ok(Open {
            stream,
            playout,
            shared,
            name: endpoint.endpoint().name.clone(),
            played: 0,
            played_at: now,
            logged: now,
        })
    }

    fn apply_mute(&self) {
        if let (State::Open(open), Some(mute)) = (&self.state, &self.mute) {
            open.shared.set_muted(mute.muted);
        }
    }

    /// The attached USB devices' descriptors, or why they are not known.
    fn descriptors(&self) -> Result<Vec<safety::Descriptor>, String> {
        self.usb
            .devices()
            .map(|devices| {
                devices
                    .iter()
                    .map(|device| device.descriptor.clone())
                    .collect()
            })
            .map_err(Into::into)
    }

    /// Sends the window the player's state when it changed.
    fn publish(&mut self) {
        let output = match &self.state {
            State::Open(open) => Output::Playing {
                name: open.name.clone(),
                buffer: open.playout.target(),
            },
            State::Closed { reason, .. } => match reason {
                Some(reason) => Output::Silent(reason.clone()),
                None => Output::Waiting,
            },
        };
        let status = AudioStatus {
            enabled: self.settings.as_ref().and_then(|settings| settings.enabled),
            codec: self.codec,
            output,
            mute: self.mute.clone(),
        };
        if self.published.as_ref() != Some(&status) {
            self.published = Some(status.clone());
            if self.proxy.send_event(UserEvent::Audio(status)).is_err() {
                tracing::debug!("audio status after the window closed");
            }
        }
    }
}
