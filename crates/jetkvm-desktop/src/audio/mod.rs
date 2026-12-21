//! Plays the target's audio, which the device captures from its USB sound card.
//!
//! Each connection attempt has a player thread of its own, fed by the session through a
//! bounded queue of encoded packets, so nothing of one attempt's audio reaches the next.
//! [`safety`] decides whether and where audio may play, so it never loops back through a
//! JetKVM.
//! See [ADR 13](../../../../adr/0013-audio-plays-only-where-it-cannot-loop.md).

mod codec;
mod player;
mod playout;
mod resample;
mod safety;
mod usb;

cfg_select! {
    target_os = "linux" => {
        mod linux;
        use linux as system;
    }
    target_os = "macos" => {
        #[expect(unsafe_code, reason = "Core Audio is a C framework reached through raw FFI")]
        mod macos;
        use macos as system;
    }
    windows => {
        #[expect(
            unsafe_code,
            reason = "the device an endpoint belongs to is read through the Configuration Manager"
        )]
        mod windows;
        use windows as system;
    }
}

use std::sync::mpsc::{Receiver, SyncSender, TrySendError};
use std::time::Duration;

use jetkvm_desktop_client::audio::{AudioCodec, EncodedAudio, UsbIdentity};
use winit::event_loop::EventLoopProxy;

use crate::UserEvent;

/// How many encoded packets wait for the player at most, 80 ms of audio.
const PACKET_QUEUE: usize = 4;

/// How many controls wait for the player at most; it takes them every 20 ms.
const CONTROL_QUEUE: usize = 8;

/// What the connected device's settings say about its audio, as read once per session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceSettings {
    /// Whether the device sends audio, `None` when that could not be read.
    pub enabled: Option<bool>,
    /// The USB identity the device presents, `None` when it could not be read.
    pub identity: Option<UsbIdentity>,
}

/// What the player is told.
#[derive(Debug)]
pub enum Control {
    /// The device's settings were read.
    Settings(DeviceSettings),
    /// The user muted or unmuted playback.
    SetMuted(bool),
}

/// A handle to a connection attempt's player.
#[derive(Debug, Clone)]
pub struct AudioControl {
    controls: SyncSender<Control>,
}

impl AudioControl {
    /// Tells the player `control`, unless it ended, which leaves nothing to control.
    pub fn send(&self, control: Control) {
        if let Err(TrySendError::Full(control)) = self.controls.try_send(control) {
            tracing::warn!(?control, "the audio player is behind; dropped a control");
        }
    }
}

/// Where the audio goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Output {
    /// No output is open yet, until the device's settings are read and audio arrives.
    Waiting,
    /// Playing on this output, with this much buffered against jitter.
    Playing { name: String, buffer: Duration },
    /// Silent, for this reason; the player tries again later.
    Silent(String),
    /// Off for the rest of the session, for this reason.
    Off(String),
}

/// The state of a connection attempt's audio, for the status panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioStatus {
    /// Whether the device sends audio, as its settings say.
    pub enabled: Option<bool>,
    /// The codec the device sends, once audio arrived.
    pub codec: Option<AudioCodec>,
    pub output: Output,
    /// Whether the user muted playback.
    pub muted: bool,
}

impl AudioStatus {
    /// Describes the audio in one line.
    pub fn summary(&self) -> String {
        if let Output::Off(reason) = &self.output {
            return format!("Audio is off for this connection: {reason}");
        }
        if self.enabled == Some(false) && self.codec.is_none() {
            return "Audio is off on the device: turn it on in the JetKVM web interface, under \
                    Audio & Camera"
                .into();
        }
        let codec = match self.codec {
            Some(AudioCodec::G722) => "G.722",
            Some(AudioCodec::Pcmu) => "PCMU",
            None => return "Audio: waiting for the device".into(),
        };
        match &self.output {
            Output::Waiting => format!("Audio: {codec}, opening the output"),
            Output::Playing { name, buffer } => {
                format!(
                    "Audio: {codec} on {name}, {} ms buffered",
                    buffer.as_millis()
                )
            }
            Output::Silent(reason) | Output::Off(reason) => {
                format!("Audio: {codec}, silent: {reason}")
            }
        }
    }
}

/// Creates the queues of one connection attempt's audio: the session's sender of packets,
/// which is the only one, so the player ends with the session, and the player's queues.
pub fn queues() -> (SyncSender<EncodedAudio>, Queues) {
    let (packets, packet_receiver) = std::sync::mpsc::sync_channel(PACKET_QUEUE);
    let (controls, control_receiver) = std::sync::mpsc::sync_channel(CONTROL_QUEUE);
    let queues = Queues {
        control: AudioControl { controls },
        packets: packet_receiver,
        controls: control_receiver,
    };
    (packets, queues)
}

/// The queues of a player that has not started yet.
pub struct Queues {
    /// What the connection and the window control the player through.
    pub control: AudioControl,
    packets: Receiver<EncodedAudio>,
    controls: Receiver<Control>,
}

/// A running player.
pub struct Player {
    pub control: AudioControl,
    thread: std::thread::JoinHandle<()>,
}

impl Queues {
    /// Starts the player on a thread of its own, which plays until the session drops its
    /// packet sender, and reports to the window through `proxy`; returns `None` when the
    /// thread cannot start, which leaves the audio silent.
    pub fn spawn(self, proxy: EventLoopProxy<UserEvent>) -> Option<Player> {
        let Self {
            control,
            packets,
            controls,
        } = self;
        // The Linux backend waits for the sound server's answers on the runtime.
        let runtime = tokio::runtime::Handle::current();
        let thread = std::thread::Builder::new()
            .name("audio".into())
            .spawn(move || {
                let _entered = runtime.enter();
                player::run(&packets, &controls, proxy);
            })
            .inspect_err(|err| tracing::error!(%err, "failed to start the audio thread"))
            .ok()?;
        Some(Player { control, thread })
    }
}

impl Player {
    /// Waits for the player to end, which it does once the session ended, silencing its
    /// output.
    pub async fn join(self) {
        let Self { thread, .. } = self;
        match tokio::task::spawn_blocking(move || thread.join()).await {
            Ok(Ok(())) => {}
            Ok(Err(panic)) => {
                let message = panic
                    .downcast_ref::<&str>()
                    .copied()
                    .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
                    .unwrap_or("no message");
                tracing::error!(message, "the audio thread panicked");
            }
            Err(err) => tracing::warn!(%err, "failed to join the audio thread"),
        }
    }
}
