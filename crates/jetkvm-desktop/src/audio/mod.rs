//! Plays the target's audio, which the device captures from its USB sound card, or which a
//! computer the app is connected to directly captures itself, and sends the user's [`microphone`].
//!
//! One thread plays the audio of one session after the other, each from a bounded queue of its
//! own, so nothing of one session's audio reaches the next.
//! [`safety`] decides whether and where audio may play, so it never loops back through a
//! JetKVM.
//! See [ADR 13](../../../../adr/0013-audio-plays-only-where-it-cannot-loop.md).

pub mod codec;
pub mod controls;
mod echo;
#[cfg(any(windows, test))]
mod instance;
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

use jetkvm_desktop_client::audio::{self, AudioCodec, EncodedAudio, UsbIdentity};
use jetkvm_desktop_client::session::Session;
use tokio::sync::{oneshot, watch};

use crate::WindowProxy;
use crate::connection::error_chain;
use crate::pipeline::NextAttempt;

/// How many encoded packets wait for the player at most: 160 ms from a JetKVM, and 80 ms of the
/// shorter packets of Opus.
const PACKET_QUEUE: usize = 8;

/// The computer can lose contact for four seconds while packets still reach us.
const REPORT_INTERVAL: Duration = Duration::from_secs(1);

const CLAIM_INTERVAL: Duration = Duration::from_secs(2);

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
    /// The output has yet to run past its initial buffer fill.
    Waiting,
    /// Playing on this output, with this much buffered against jitter.
    Playing { name: String, buffer: Duration },
    /// Silent, for this reason; the player tries again later.
    Silent(String),
    /// Off for the rest of the session, for this reason.
    Off(String),
}

impl Output {
    fn open(name: &str, playout: &playout::Playout) -> Self {
        // Even a suspended output can ask for its initial buffer.
        // A running output asks for more even while muted.
        if playout.shared().requests() < 2 {
            return Self::Waiting;
        }
        Self::Playing {
            name: name.into(),
            buffer: playout.target(),
        }
    }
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

/// The microphone switch can ask the target only after a claim has answered.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum MicrophoneClaim {
    /// A JetKVM or a service that manages its microphone separately.
    #[default]
    Independent,
    Pending,
    Ready(u64),
    Unavailable,
    Ended,
}

/// What the player shares with the window for one session.
#[derive(Debug, Default)]
pub struct SessionAudio {
    status: watch::Sender<Option<AudioStatus>>,
    microphone: watch::Sender<MicrophoneClaim>,
    speakers_playing: AtomicBool,
    echo: echo::Reference,
    /// Whether the viewer can still play sound during this session.
    may_play: AtomicBool,
    /// Whether the session is over, which ends its audio at the player's next step.
    ended: AtomicBool,
}

impl SessionAudio {
    /// Returns the last report while the player handles this session.
    pub fn status(&self) -> Option<AudioStatus> {
        self.status.borrow().clone()
    }

    /// Marks that the player will handle sound for this session.
    pub fn enable_playback(&self) {
        self.may_play.store(true, Ordering::Relaxed);
    }

    /// Marks that the viewer will play no more sound for this session.
    pub(super) fn disable_playback(&self) {
        self.may_play.store(false, Ordering::Relaxed);
    }

    /// Whether the viewer can still play sound during this session.
    pub(super) fn may_play(&self) -> bool {
        self.may_play.load(Ordering::Relaxed)
            && !matches!(
                self.status.borrow().as_ref(),
                Some(AudioStatus {
                    output: Output::Off(_),
                    ..
                })
            )
    }

    pub fn speakers_playing(&self) -> bool {
        self.speakers_playing.load(Ordering::Relaxed)
    }

    fn set_speakers(&self, playing: bool, window: &WindowProxy) {
        if self.speakers_playing.swap(playing, Ordering::Relaxed) != playing {
            window.tell(crate::UserEvent::Audio);
        }
    }

    pub fn awaits_claim(&self) {
        self.microphone.send_replace(MicrophoneClaim::Pending);
    }

    /// Holds the computer's audio from selection until the session closes.
    pub async fn own(&self, session: &Session, window: &WindowProxy) {
        session.release_audio_on_close(audio::Release::Claim {
            independent_microphone: false,
        });
        tokio::select! {
            biased;
            () = session.closed() => {},
            () = self.renew(session, window) => {
                let playback = session.supports_playback_reports();
                session.release_audio_on_close(audio::Release::Legacy {
                    playback,
                    microphone: session.voice_codec().is_some(),
                });
                self.microphone.send_replace(MicrophoneClaim::Independent);
                if playback {
                    self.tell(session).await;
                }
                session.closed().await;
            },
        }
        self.microphone.send_replace(MicrophoneClaim::Ended);
        self.set_speakers(false, window);
    }

    /// Renews a claim until the computer says it has no such call.
    async fn renew(&self, session: &Session, window: &WindowProxy) {
        let mut report = session.audio_report();
        let mut expirations = report.borrow().expirations;
        let mut next = tokio::time::Instant::now();
        loop {
            let at = next;
            let renew = async move {
                tokio::time::sleep_until(at).await;
                let refresh = tokio::time::Instant::now() + CLAIM_INTERVAL;
                (
                    refresh,
                    tokio::time::timeout_at(refresh, audio::claim(session)).await,
                )
            };
            tokio::pin!(renew);
            loop {
                tokio::select! {
                    biased;
                    changed = report.changed() => {
                        if changed.is_err() {
                            return;
                        }
                        let report = *report.borrow_and_update();
                        self.set_speakers(report.speakers_playing, window);
                        if report.expirations != expirations {
                            expirations = report.expirations;
                            self.microphone.send_if_modified(|claim| {
                                if *claim == MicrophoneClaim::Independent {
                                    return false;
                                }
                                std::mem::replace(claim, MicrophoneClaim::Pending) != MicrophoneClaim::Pending
                            });
                            next = tokio::time::Instant::now();
                            break;
                        }
                    }
                    (refresh, answer) = &mut renew => {
                        next = refresh;
                        match answer {
                            Ok(Ok(None)) => return,
                            Ok(Ok(Some(claim))) => {
                                let claim = match claim.microphone {
                                    Some(false) => MicrophoneClaim::Unavailable,
                                    Some(true) => MicrophoneClaim::Ready(expirations),
                                    None => MicrophoneClaim::Independent,
                                };
                                if claim == MicrophoneClaim::Independent
                                    && *self.microphone.borrow() != claim
                                    && session.voice_codec().is_some()
                                {
                                    session.release_audio_on_close(audio::Release::Claim {
                                        independent_microphone: true,
                                    });
                                }
                                self.microphone.send_if_modified(|previous| {
                                    std::mem::replace(previous, claim) != claim
                                });
                            }
                            Ok(Err(err)) => tracing::warn!(%err, "could not claim the computer's audio"),
                            Err(_) => {}
                        }
                        break;
                    }
                }
            }
        }
    }

    /// Reports playback to the computer while the session is in use.
    async fn tell(&self, session: &Session) {
        let mut status = self.status.subscribe();
        let mut played = false;
        let mut next = None;
        loop {
            let report = async {
                let Some(at) = next else {
                    return std::future::pending().await;
                };
                tokio::time::sleep_until(at).await;
                let refresh = tokio::time::Instant::now() + REPORT_INTERVAL;
                let call = audio::set_played(session, played);
                (refresh, tokio::time::timeout_at(refresh, call).await)
            };
            // A change cancels even a call still waiting for its reply.
            tokio::select! {
                () = session.closed() => return,
                _ = status.wait_for(|current| {
                    let output = current.as_ref().map(|s| &s.output);
                    matches!(output, Some(Output::Playing { .. })) != played
                }) => {
                    played = !played;
                    next = Some(tokio::time::Instant::now());
                }
                (refresh, answer) = report => {
                    next = match answer {
                        Ok(Ok(false)) => return,
                        Ok(Ok(true)) => played.then_some(refresh),
                        Ok(Err(err)) => {
                            tracing::warn!(%err, "could not report audio playback");
                            Some(refresh)
                        }
                        Err(_) => Some(refresh),
                    };
                }
            }
        }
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
        shared.disable_playback();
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
    use jetkvm_desktop_client::pairing::KeyPair;
    use jetkvm_desktop_client::session::{
        Acquaintance, Audio, Cipher, Destination, SessionOptions, VideoCodecs,
    };
    use jetkvm_desktop_device::{Call, Computer, Device, DeviceOptions, Event, Viewer};
    use serde_json::json;

    /// How long a step of a test may take before it counts as failed.
    const STEP_LIMIT: Duration = Duration::from_secs(10);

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
            let mut status = shared.status.subscribe();
            tokio::time::timeout(within, status.wait_for(Option::is_some))
                .await
                .is_ok()
        };
        let a_while = Duration::from_millis(200);

        let (_first_session, first) = play();
        expect_that!(reports(&first, STEP_LIMIT).await, eq(true));
        let (_second_session, second) = play();
        let (_third_session, third) = play();
        expect_that!(reports(&third, a_while).await, eq(false));

        // Its session is still there, but not in use any more.
        worker.end(&first);
        expect_that!(reports(&third, STEP_LIMIT).await, eq(true));
        expect_that!(first.status(), none());
        expect_that!(reports(&second, a_while).await, eq(false));
        Ok(())
    }

    async fn connect(
        computer: Option<Computer>,
        version: &str,
    ) -> googletest::Result<(Device, Session)> {
        let device = Device::start(DeviceOptions {
            computer,
            version: version.into(),
            ..DeviceOptions::default()
        })
        .await?;
        let acquaintance = Acquaintance {
            own: Some(Arc::new(KeyPair::generate())),
            known: device.key().into_iter().collect(),
            ..Acquaintance::default()
        };
        let mut options = SessionOptions {
            destination: Destination::any(device.address().to_string().parse()?),
            acquaintance,
            codecs: VideoCodecs {
                h265: true,
                h264: true,
            },
            video_from_computer: false,
            cipher: Cipher::default(),
            login: None,
            statistics: false,
            tap: None,
        };
        let (frames, _) = std::sync::mpsc::sync_channel(1);
        let (sender, _) = packets();
        let (session, _events) =
            Session::connect_in_standby(&mut options, frames, Some(Audio::Sound(sender))).await?;
        assert_that!(session.open_voice(), none());
        Ok((device, session))
    }

    fn status(output: Output) -> AudioStatus {
        AudioStatus {
            enabled: Some(true),
            codec: Some(AudioCodec::Opus),
            output,
        }
    }

    #[gtest]
    #[tokio::test]
    async fn a_jetkvm_and_an_older_computer_get_no_playback_reports() -> googletest::Result<()> {
        for (computer, version) in [(None, "1.1.0"), (Some(Computer::default()), "1.0.0")] {
            let (_device, session) = connect(computer, version).await?;
            expect_that!(session.supports_playback_reports(), eq(false));
            session.close();
        }
        Ok(())
    }

    async fn audio_call(viewer: &mut Viewer) -> googletest::Result<Call> {
        let call = async {
            while let Some(event) = viewer.next().await {
                if let Event::Call(call) = event
                    && matches!(call.method(), "guestAudioSet" | "guestSoundSet")
                {
                    return Some(call);
                }
            }
            None
        };
        tokio::time::timeout(STEP_LIMIT, call).await?.or_fail()
    }

    /// Selection claims audio even before the computer sends a packet.
    #[gtest]
    #[tokio::test]
    async fn a_selected_computer_keeps_audio_until_released() -> googletest::Result<()> {
        let (mut device, session) = connect(Some(Computer::default()), "1.0.1").await?;
        let mut viewer = tokio::time::timeout(STEP_LIMIT, device.accept())
            .await?
            .or_fail()?;
        let shared: Arc<SessionAudio> = Arc::default();
        shared.awaits_claim();
        let mut microphone = shared.microphone.subscribe();
        let (audio_news, mut heard) = tokio::sync::mpsc::unbounded_channel();
        let window = WindowProxy::new(move |event| {
            if matches!(event, crate::UserEvent::Audio) {
                let _ = audio_news.send(());
            }
            Ok(())
        });
        let owner = tokio::spawn({
            let (session, shared) = (session.clone(), Arc::clone(&shared));
            async move { shared.own(&session, &window).await }
        });
        let first = audio_call(&mut viewer).await?;
        assert_that!(first.method(), eq("guestAudioSet"));
        assert_that!(first.params(), eq(&json!({"active": true})));
        assert_that!(*microphone.borrow(), eq(MicrophoneClaim::Pending));
        first.succeed(&json!({"sound": true, "microphone": true}));
        tokio::time::timeout(
            STEP_LIMIT,
            microphone.wait_for(|claim| *claim == MicrophoneClaim::Ready(0)),
        )
        .await??;

        viewer.notify("guestSpeakers", &json!({"playing": true}));
        tokio::time::timeout(STEP_LIMIT, heard.recv())
            .await?
            .or_fail()?;
        assert_that!(shared.speakers_playing(), eq(true));

        let renewal = audio_call(&mut viewer).await?;
        assert_that!(renewal.params(), eq(&json!({"active": true})));
        viewer.notify("guestAudioExpired", &json!({}));
        let fresh = audio_call(&mut viewer).await?;
        assert_that!(fresh.params(), eq(&json!({"active": true})));
        assert_that!(*microphone.borrow(), eq(MicrophoneClaim::Pending));
        assert_that!(shared.speakers_playing(), eq(false));
        fresh.succeed(&json!({"sound": true, "microphone": true}));
        tokio::time::timeout(
            STEP_LIMIT,
            microphone.wait_for(|claim| *claim == MicrophoneClaim::Ready(1)),
        )
        .await??;

        session.close();
        let release = audio_call(&mut viewer).await?;
        assert_that!(release.method(), eq("guestAudioSet"));
        assert_that!(release.params(), eq(&json!({"active": false})));
        // The session finishes its graceful close even if the release goes unanswered.
        tokio::time::timeout(STEP_LIMIT, owner).await??;
        assert_that!(*microphone.borrow(), eq(MicrophoneClaim::Ended));
        Ok(())
    }

    /// The computer can forget playback while the viewer still has a working output.
    #[gtest]
    #[tokio::test]
    async fn a_computer_knows_whether_its_audio_plays() -> googletest::Result<()> {
        let (mut device, session) = connect(Some(Computer::default()), "1.0.1").await?;
        let mut viewer = tokio::time::timeout(STEP_LIMIT, device.accept())
            .await?
            .or_fail()?;
        // A suspended output can fill its initial buffer without ever consuming it.
        let (playout, mut feed) =
            playout::Playout::new(AudioCodec::Opus, 48_000, true, std::time::Instant::now())?;
        let output = || status(Output::open("Headphones", &playout));
        feed.fill(&mut [0.0; 1920], 2, |sample| sample);
        expect_that!(output().output, matches_pattern!(Output::Waiting));
        let shared: Arc<SessionAudio> = Arc::default();
        shared.status.send_replace(Some(output()));
        let teller = tokio::spawn({
            let (session, shared) = (session.clone(), Arc::clone(&shared));
            async move {
                shared.own(&session, &WindowProxy::new(|_| Ok(()))).await;
            }
        });
        let claim = audio_call(&mut viewer).await?;
        assert_that!(claim.method(), eq("guestAudioSet"));
        claim.fail(-32601, "method not found");

        let shortly = Duration::from_millis(200);
        expect_that!(
            tokio::time::timeout(shortly, audio_call(&mut viewer))
                .await
                .is_err(),
            eq(true)
        );

        // The next request counts even though the viewer is muted.
        feed.fill(&mut [0.0; 2], 2, |sample| sample);
        shared.status.send_replace(Some(output()));
        let first = audio_call(&mut viewer).await?;
        expect_that!(*first.params(), eq(&json!({"played": true})));
        first.fail(-32603, "not now");
        let retry = audio_call(&mut viewer).await?;
        expect_that!(*retry.params(), eq(&json!({"played": true})));
        retry.succeed(&json!(null));

        // An unanswered report must allow both a refresh and an immediate stop.
        let refresh = audio_call(&mut viewer).await?;
        expect_that!(*refresh.params(), eq(&json!({"played": true})));
        let repeated = tokio::time::timeout(REPORT_INTERVAL * 3, audio_call(&mut viewer)).await??;
        expect_that!(*repeated.params(), eq(&json!({"played": true})));

        for (report, played) in [
            (Some(status(Output::Silent("stopped".into()))), false),
            (Some(output()), true),
            (None, false),
        ] {
            shared.status.send_replace(report);
            let call = audio_call(&mut viewer).await?;
            expect_that!(*call.params(), eq(&json!({"played": played})));
            call.succeed(&json!(null));
        }

        session.close();
        let release = audio_call(&mut viewer).await?;
        expect_that!(release.method(), eq("guestSoundSet"));
        expect_that!(release.params(), eq(&json!({"played": false})));
        release.succeed(&json!(null));
        tokio::time::timeout(STEP_LIMIT, teller).await??;
        Ok(())
    }

    /// Playback is ineligible by default, once the output is off for the session, or once
    /// playback ends.
    #[test]
    fn playback_eligibility_stops_when_output_is_off_or_disabled() {
        let shared = SessionAudio::default();
        assert_that!(shared.may_play(), eq(false));
        shared.enable_playback();
        assert_that!(shared.may_play(), eq(true));
        shared.status.send_replace(Some(status(Output::Waiting)));
        assert_that!(shared.may_play(), eq(true));
        shared
            .status
            .send_replace(Some(status(Output::Off("attached".into()))));
        assert_that!(shared.may_play(), eq(false));
        shared.status.send_replace(Some(status(Output::Waiting)));
        assert_that!(shared.may_play(), eq(true));
        shared.disable_playback();
        assert_that!(shared.may_play(), eq(false));
    }
}
