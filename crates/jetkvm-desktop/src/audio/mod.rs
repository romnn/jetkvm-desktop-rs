//! Plays the target's audio, which the device captures from its USB sound card, or which a
//! computer the app is connected to directly captures itself.
//!
//! One thread plays the audio of one session after the other, each from a bounded queue of its
//! own, so nothing of one session's audio reaches the next.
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

use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, Sender, SyncSender};
use std::time::Duration;

use jetkvm_desktop_client::audio::{AudioCodec, EncodedAudio, UsbIdentity};
use tokio::sync::oneshot;

use crate::WindowProxy;

/// How many encoded packets wait for the player at most: 160 ms from a JetKVM, and 80 ms of the
/// shorter packets of Opus.
const PACKET_QUEUE: usize = 8;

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
    /// Nothing, as it says: it is a computer the app is connected to directly.
    NoJetkvm,
    /// That could not be read.
    Unknown,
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

/// The state of a session's audio, for the settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioStatus {
    /// Whether the device sends audio, as its settings say.
    pub enabled: Option<bool>,
    /// The codec the device sends, once audio arrived.
    pub codec: Option<AudioCodec>,
    pub output: Output,
}

impl AudioStatus {
    /// Why the target's audio is not heard, unless it plays or is about to.
    pub fn problem(&self) -> Option<String> {
        if self.enabled == Some(false) && self.codec.is_none() {
            return Some(
                "The target sends no audio. A JetKVM does once that is on in its web interface, \
                 under Audio & Camera."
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

/// Creates the queue of one session's packets.
///
/// The session gets the only sender, so its audio ends with it.
pub fn packets() -> (SyncSender<EncodedAudio>, Receiver<EncodedAudio>) {
    std::sync::mpsc::sync_channel(PACKET_QUEUE)
}

/// One session's audio, for the [`AudioWorker`].
pub struct Sound {
    pub packets: Receiver<EncodedAudio>,
    /// The device's settings, once they are read.
    pub settings: oneshot::Receiver<DeviceSettings>,
}

/// The thread that plays each session's audio in turn, so that no two ever play at once.
///
/// Dropping the worker ends the thread once its session ended.
pub struct AudioWorker {
    sessions: Sender<Sound>,
}

impl AudioWorker {
    /// Starts the thread, which is silent while `muted` and reports to the `window`.
    ///
    /// # Errors
    ///
    /// Returns the error of starting the thread.
    pub fn spawn(muted: Arc<AtomicBool>, window: WindowProxy) -> std::io::Result<Self> {
        let (sessions, queued) = std::sync::mpsc::channel();
        // The Linux backend waits for the sound server's answers on the runtime.
        let runtime = tokio::runtime::Handle::current();
        std::thread::Builder::new()
            .name("audio".into())
            .spawn(move || {
                let _entered = runtime.enter();
                for sound in queued {
                    // A panic costs its session, not the thread.
                    let played = std::panic::catch_unwind(AssertUnwindSafe(|| {
                        player::run(sound, &muted, &window);
                    }));
                    if played.is_err() {
                        tracing::error!("the audio player panicked");
                    }
                }
            })?;
        Ok(Self { sessions })
    }

    /// Plays `sound` until its session ends, once the sessions before it have ended.
    pub fn play(&self, sound: Sound) {
        if self.sessions.send(sound).is_err() {
            tracing::error!("the audio thread is gone");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{UserEvent, WindowGone};
    use googletest::prelude::*;
    use std::time::Instant;

    /// The next session is played once the one before has ended, and nothing said of that one
    /// comes after.
    #[gtest]
    #[tokio::test(flavor = "multi_thread")]
    async fn sessions_are_played_one_after_the_other() -> googletest::Result<()> {
        let (reports, reported) = std::sync::mpsc::channel();
        let window = WindowProxy::new(move |event| match event {
            UserEvent::Audio(status) => reports.send(status).map_err(|_| WindowGone),
            _ => Ok(()),
        });
        let worker = AudioWorker::spawn(Arc::default(), window)?;
        let play = |enabled: bool| {
            let (session, packets) = packets();
            let (read, settings) = oneshot::channel();
            // With an unknown identity, no output is opened.
            read.send(DeviceSettings {
                enabled: Some(enabled),
                identity: Identity::Unknown,
            })
            .ok();
            worker.play(Sound { packets, settings });
            session
        };
        // Until the session's settings are in, its status says nothing of them.
        let settled = || -> googletest::Result<bool> {
            let limit = Instant::now() + Duration::from_secs(10);
            loop {
                let left = limit.saturating_duration_since(Instant::now());
                let status: AudioStatus = reported.recv_timeout(left)?;
                if let Some(enabled) = status.enabled {
                    return Ok(enabled);
                }
            }
        };

        let _second = {
            let _first = play(true);
            let second = play(false);
            expect_that!(settled()?, eq(true));
            expect_that!(
                reported.recv_timeout(Duration::from_millis(200)),
                err(anything())
            );
            second
        };
        expect_that!(settled()?, eq(false));
        Ok(())
    }
}
