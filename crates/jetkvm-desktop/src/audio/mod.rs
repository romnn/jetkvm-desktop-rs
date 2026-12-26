//! Plays the target's audio, which the device captures from its USB sound card, or which a
//! computer the app is connected to directly captures itself.
//!
//! Each connection attempt has a player thread of its own, fed by the session through a
//! bounded queue of encoded packets, so nothing of one attempt's audio reaches the next.
//! [`safety`] decides whether and where audio may play, so it never loops back through a
//! JetKVM.
//! See [ADR 13](../../../../adr/0013-audio-plays-only-where-it-cannot-loop.md).

pub mod codec;
mod player;
mod playout;
pub mod resample;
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

use crate::WindowProxy;

/// How many encoded packets wait for the player at most, 80 ms of the shortest.
const PACKET_QUEUE: usize = 8;

/// How many controls wait for the player at most; it takes them every 20 ms.
const CONTROL_QUEUE: usize = 8;

/// What the connected device's settings say about its audio, as read once per session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceSettings {
    /// Whether the device sends audio, `None` when that could not be read.
    pub enabled: Option<bool>,
    pub identity: Identity,
}

/// What the connected device presents to the computer it is plugged into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Identity {
    /// The USB identity of a JetKVM.
    Usb(UsbIdentity),
    /// Nothing: it is a computer without a JetKVM.
    NoJetkvm,
    /// That could not be read.
    Unknown,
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

/// The state of a connection attempt's audio, for the settings.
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
    /// Why the target's audio is not heard, unless it plays or is about to.
    pub fn problem(&self) -> Option<String> {
        if self.enabled == Some(false) && self.codec.is_none() {
            return Some(
                "Audio is off on the device. Turn it on in the JetKVM web interface, under \
                 Audio & Camera."
                    .into(),
            );
        }
        match &self.output {
            Output::Off(reason) => Some(format!("Audio is off for this connection: {reason}.")),
            Output::Silent(reason) => Some(format!("Audio is silent: {reason}.")),
            Output::Waiting | Output::Playing { .. } => None,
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
    thread: std::thread::JoinHandle<()>,
}

impl Queues {
    /// Starts the player on a thread of its own, which plays until the session drops its
    /// packet sender, and reports to the `window`; returns `None` when the
    /// thread cannot start, which leaves the audio silent.
    ///
    /// It waits for the player `before` to end, so that no two ever play at once.
    pub fn spawn(self, window: WindowProxy, before: Option<Player>) -> Option<Player> {
        let Self {
            packets, controls, ..
        } = self;
        // The Linux backend waits for the sound server's answers on the runtime.
        let runtime = tokio::runtime::Handle::current();
        let thread = std::thread::Builder::new()
            .name("audio".into())
            .spawn(move || {
                let _entered = runtime.enter();
                if let Some(before) = before {
                    before.join();
                }
                // What arrived until now is too old to play.
                while packets.try_recv().is_ok() {}
                player::run(&packets, &controls, window);
            })
            .inspect_err(|err| tracing::error!(%err, "failed to start the audio thread"))
            .ok()?;
        Some(Player { thread })
    }
}

impl Player {
    /// Waits for the player to end, which it does once the session ended, silencing its
    /// output.
    fn join(self) {
        let Self { thread } = self;
        if let Err(panic) = thread.join() {
            let message = panic
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("no message");
            tracing::error!(message, "the audio thread panicked");
        }
    }
}
