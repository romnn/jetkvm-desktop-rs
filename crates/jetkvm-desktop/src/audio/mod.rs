//! Plays the target's audio, which the device captures from its USB sound card, or which a
//! computer the app is connected to directly captures itself, and sends the user's [`microphone`].
//!
//! One thread plays the audio of one session after the other, each from a bounded queue of its
//! own, so nothing of one session's audio reaches the next.
//! [`safety`] decides whether and where audio may play, so it never loops back through a
//! JetKVM.
//! See [ADR 13](../../../../adr/0013-audio-plays-only-where-it-cannot-loop.md).

pub mod codec;
pub mod microphone;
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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender};
use std::time::Duration;

use jetkvm_desktop_client::audio::{AudioCodec, EncodedAudio, UsbIdentity};
use jetkvm_desktop_client::session::Session;
use parking_lot::Mutex;
use tokio::sync::oneshot;

use crate::WindowProxy;
use crate::connection::error_chain;
use crate::pipeline::NextAttempt;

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

/// Asks the device what it presents to the computer it is plugged into.
///
/// A device that cannot answer leaves that unknown.
pub async fn identity(session: &Session) -> Identity {
    UsbIdentity::fetch(session)
        .await
        .inspect_err(
            |err| tracing::warn!(reason = %error_chain(err), "reading the USB identity failed"),
        )
        .map_or(Identity::Unknown, |usb| {
            usb.map_or(Identity::NoJetkvm, Identity::Usb)
        })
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
    pub shared: Arc<SessionAudio>,
}

/// What the player shares with the window for one session.
#[derive(Debug, Default)]
pub struct SessionAudio {
    status: Mutex<Option<AudioStatus>>,
    /// Whether the session is over, which ends its audio at the player's next step.
    ended: AtomicBool,
}

impl SessionAudio {
    /// Returns what the player last reported, `None` until it plays the session.
    pub fn status(&self) -> Option<AudioStatus> {
        self.status.lock().clone()
    }
}

/// The thread that plays each session's audio in turn, so that no two ever play at once.
///
/// The newest session waits for the thread in place of any that waited before it, as an attempt
/// does for the [`DecoderWorker`](crate::pipeline::DecoderWorker).
/// Dropping the worker ends the thread once its session ended.
pub struct AudioWorker {
    next: Arc<NextAttempt<Sound>>,
}

impl AudioWorker {
    /// Starts the thread, which is silent while `muted` and reports to the `window`.
    ///
    /// # Errors
    ///
    /// Returns the error of starting the thread.
    pub fn spawn(muted: Arc<AtomicBool>, window: WindowProxy) -> std::io::Result<Self> {
        let next: Arc<NextAttempt<Sound>> = Arc::default();
        // The Linux backend waits for the sound server's answers on the runtime.
        let runtime = tokio::runtime::Handle::current();
        std::thread::Builder::new().name("audio".into()).spawn({
            let next = Arc::clone(&next);
            move || {
                let _entered = runtime.enter();
                while let Some(sound) = next.take() {
                    // A panic costs its session, not the thread.
                    let played = std::panic::catch_unwind(AssertUnwindSafe(|| {
                        player::run(sound, &muted, &window);
                    }));
                    if played.is_err() {
                        tracing::error!("the audio player panicked");
                    }
                }
            }
        })?;
        Ok(Self { next })
    }

    /// Plays `sound` until its session ends, once the one that plays now has ended.
    pub fn play(&self, sound: Sound) {
        self.next.put(sound);
    }

    /// Ends the audio of the session that shares `shared`, whether it plays or still waits.
    pub fn end(&self, shared: &Arc<SessionAudio>) {
        shared.ended.store(true, Ordering::Relaxed);
        self.next
            .remove_if(|sound| Arc::ptr_eq(&sound.shared, shared));
    }
}

impl Drop for AudioWorker {
    fn drop(&mut self) {
        self.next.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// A session is played once the one before has ended, the newest in place of one that waited,
    /// and each reports for itself.
    #[gtest]
    #[tokio::test(flavor = "multi_thread")]
    async fn sessions_are_played_one_after_the_other() -> googletest::Result<()> {
        let worker = AudioWorker::spawn(Arc::default(), WindowProxy::new(|_| Ok(())))?;
        let play = || {
            let (session, packets) = packets();
            let (read, settings) = oneshot::channel();
            // With an unknown identity, no output is opened.
            read.send(DeviceSettings {
                enabled: Some(true),
                identity: Identity::Unknown,
            })
            .ok();
            let shared: Arc<SessionAudio> = Arc::default();
            worker.play(Sound {
                packets,
                settings,
                shared: Arc::clone(&shared),
            });
            (session, shared)
        };
        let reports = async |shared: &SessionAudio, within: Duration| {
            let report = async {
                while shared.status().is_none() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            tokio::time::timeout(within, report).await.is_ok()
        };
        let soon = Duration::from_secs(10);
        let a_while = Duration::from_millis(200);

        let (_first_session, first) = play();
        expect_that!(reports(&first, soon).await, eq(true));
        let (_second_session, second) = play();
        let (_third_session, third) = play();
        expect_that!(reports(&third, a_while).await, eq(false));

        // Its session is still there, but not in use any more.
        worker.end(&first);
        expect_that!(reports(&third, soon).await, eq(true));
        expect_that!(reports(&second, a_while).await, eq(false));
        Ok(())
    }
}
