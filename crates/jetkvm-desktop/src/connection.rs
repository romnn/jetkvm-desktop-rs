//! Keeps a session to the device: connects, reconnects after network failures, logs in
//! when the device asks for its password, and stops when another client takes over.

use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use jetkvm_desktop_client::address::DeviceAddress;
use jetkvm_desktop_client::audio::{self, UsbIdentity};
use jetkvm_desktop_client::auth::{self, Login, LoginError};
use jetkvm_desktop_client::guest;
use jetkvm_desktop_client::power::{Power, Reading};
use jetkvm_desktop_client::session::{
    Cipher, CloseReason, ConnectError, Session, SessionEvent, SessionOptions, Tap, VideoCodecs,
};
use jetkvm_desktop_client::system_state::{self, Broker, Feed};
use jetkvm_desktop_video::VideoContext;
use tokio::sync::{oneshot, watch};
use winit::event_loop::EventLoopProxy;

use crate::UserEvent;
use crate::audio::{AudioControl, Control, DeviceSettings};
use crate::pipeline::{DecoderAttempt, DecoderOutput, DecoderWorker, VIDEO_QUEUE};
use crate::tv::Link;

const FIRST_RETRY: Duration = Duration::from_millis(500);
const LAST_RETRY: Duration = Duration::from_secs(10);

/// How long a session must stay connected before a disconnect resets the reconnect backoff.
const STABLE_SESSION: Duration = Duration::from_secs(5);

/// What the connection is doing, for the status display.
#[derive(Debug)]
pub enum Status {
    /// Connecting for the first time or after a failure.
    Connecting,
    /// Connected and streaming.
    Connected,
    /// Waiting before the next attempt.
    Retrying { after: Duration, reason: String },
    /// Not reconnecting until the user answers `reconnect`.
    Stopped {
        reason: String,
        reconnect: Answer<()>,
    },
    /// Waiting for the device's password as the answer to `password`; `reason` says why the
    /// last login did not do.
    ///
    /// Without `password`, the device refuses logins for now, and the connection asks again
    /// once it accepts them.
    PasswordRequired {
        reason: Option<String>,
        password: Answer<String>,
    },
}

/// The user's answer to what a [`Status`] asks, which the window takes once.
///
/// Each prompt has its own, so an answer can never reach a later prompt.
pub type Answer<T> = Option<oneshot::Sender<T>>;

/// The window went away while the connection waited for it.
struct WindowGone;

/// What follows a connection attempt.
enum Next {
    /// Connect again after the backoff.
    Retry(String),
    /// Wait for the user to ask for a reconnect.
    Stop(String),
    /// Wait for the user's password.
    LogIn(Option<String>),
}

/// Runs the connection on the current tokio runtime until the event loop goes away.
///
/// Every session asks the device to encrypt its media with `cipher` first, and follows the
/// device's state on `broker`.
/// The login lives only here, in memory, and is used again for every reconnect until the
/// device refuses it.
/// With `audio`, every session asks for the target's audio and plays it.
/// Every session hands its media to `tv` too, and is limited to H.264 while that needs it, for
/// which the one underway ends early.
pub async fn run(
    address: DeviceAddress,
    cipher: Cipher,
    video_context: VideoContext,
    proxy: EventLoopProxy<UserEvent>,
    broker: Broker,
    audio: bool,
    tv: Link,
) {
    // One decoder thread serves every attempt, so a decoder stuck in a driver call never
    // keeps the connection from reconnecting.
    let decoder = match DecoderWorker::spawn(video_context, proxy.clone()) {
        Ok(decoder) => decoder,
        Err(err) => {
            tracing::error!(%err, "failed to start the decoder thread");
            let status = Status::Stopped {
                reason: format!("the decoder thread did not start: {err}"),
                reconnect: None,
            };
            if proxy.send_event(UserEvent::Status(status)).is_err() {
                tracing::debug!("the window closed before the decoder failed");
            }
            return;
        }
    };
    let connector = Connector {
        address,
        cipher,
        decoder,
        proxy: proxy.clone(),
        device_state_waiting: Arc::default(),
        broker,
        audio,
        tap: tv.outlet,
    };
    let mut needs_h264 = tv.needs_h264;
    let mut retry = FIRST_RETRY;
    let mut login: Option<Login> = None;
    loop {
        if proxy
            .send_event(UserEvent::Status(Status::Connecting))
            .is_err()
        {
            return;
        }
        let (next, stable) = match attempt(&connector, login.clone(), &mut needs_h264).await {
            // Not a failure, so the next one starts at once.
            Attempt::Replaced => continue,
            Attempt::Ended { stable, reason } => (next_after(reason), stable),
            // A login the device refuses expired, or a login elsewhere replaced it; either
            // way only a new password helps.
            Attempt::Failed(ConnectError::PasswordRequired) => (
                Next::LogIn(
                    login
                        .take()
                        .map(|_| "the device no longer accepts the login".to_owned()),
                ),
                false,
            ),
            Attempt::Failed(err) => {
                let reason = error_chain(&err);
                tracing::warn!(%reason, "connecting failed");
                (Next::Retry(reason), false)
            }
        };
        match next {
            Next::Retry(reason) => {
                // A session that held long enough starts the backoff over.
                if stable {
                    retry = FIRST_RETRY;
                }
                let status = Status::Retrying {
                    after: retry,
                    reason,
                };
                if proxy.send_event(UserEvent::Status(status)).is_err() {
                    return;
                }
                tokio::time::sleep(retry).await;
                retry = (retry * 2).min(LAST_RETRY);
            }
            Next::Stop(reason) => {
                let (reconnect, answer) = oneshot::channel();
                let status = Status::Stopped {
                    reason,
                    reconnect: Some(reconnect),
                };
                if show(&proxy, status).is_err() || answer.await.is_err() {
                    return;
                }
                retry = FIRST_RETRY;
            }
            Next::LogIn(reason) => {
                if log_in(&connector.address, reason, &proxy, &mut login)
                    .await
                    .is_err()
                {
                    return;
                }
                retry = FIRST_RETRY;
            }
        }
    }
}

/// Asks for the device's password until a login succeeds, and puts the new login in
/// `login`.
///
/// It stays empty when the device turns out to have no password any more.
async fn log_in(
    address: &DeviceAddress,
    mut reason: Option<String>,
    proxy: &EventLoopProxy<UserEvent>,
    login: &mut Option<Login>,
) -> Result<(), WindowGone> {
    // The device refused the old login, so it goes before the prompt waits for the user.
    *login = None;
    loop {
        let (password, answer) = oneshot::channel();
        let status = Status::PasswordRequired {
            reason: reason.take(),
            password: Some(password),
        };
        show(proxy, status)?;
        // The password lives only for its one login, not through the waits that follow.
        let outcome = {
            let password = answer.await.map_err(|_| WindowGone)?;
            show(proxy, Status::Connecting)?;
            auth::login(address, &password).await
        };
        let refused = match outcome {
            Ok(new) => {
                *login = Some(new);
                return Ok(());
            }
            // A device whose password was removed needs no login.
            Err(LoginError::NoPassword) => return Ok(()),
            Err(LoginError::LockedOut {
                retry_after: Some(after),
            }) => {
                // The device refuses every login until then, so none is asked for.
                let status = Status::PasswordRequired {
                    reason: Some(format!(
                        "too many failed attempts; the device accepts logins again in {} s",
                        after.as_secs()
                    )),
                    password: None,
                };
                show(proxy, status)?;
                tokio::time::sleep(after).await;
                "too many failed attempts".to_owned()
            }
            Err(err) => error_chain(&err),
        };
        reason = Some(refused);
    }
}

/// Shows `status` in the window.
fn show(proxy: &EventLoopProxy<UserEvent>, status: Status) -> Result<(), WindowGone> {
    proxy
        .send_event(UserEvent::Status(status))
        .map_err(|_| WindowGone)
}

/// Decides from how a session ended whether to connect again on its own.
fn next_after(reason: CloseReason) -> Next {
    match reason {
        CloseReason::Disconnected(detail) => Next::Retry(detail),
        CloseReason::TakenOver => Next::Stop("another client took over the device".into()),
        CloseReason::SessionExpired => Next::LogIn(Some("the login expired".into())),
        CloseReason::Closed => Next::Stop("closed".into()),
    }
}

enum Attempt {
    /// The session ran and ended; `stable` says it stayed connected long enough to reset
    /// the backoff.
    Ended {
        stable: bool,
        reason: CloseReason,
    },
    Failed(ConnectError),
    /// The session ended early, as the next one has to have H.264.
    Replaced,
}

/// What every connection attempt shares.
struct Connector {
    address: DeviceAddress,
    cipher: Cipher,
    decoder: DecoderWorker,
    proxy: EventLoopProxy<UserEvent>,
    /// Whether a [`UserEvent::DeviceState`] waits for the window, of which every session
    /// together queues one at most.
    device_state_waiting: Arc<AtomicBool>,
    broker: Broker,
    audio: bool,
    tap: Arc<dyn Tap>,
}

impl Connector {
    /// What a session with this `login` asks the device for, which is H.265 too unless it may
    /// have `only_h264`.
    fn options(&self, login: Option<Login>, only_h264: bool) -> SessionOptions {
        SessionOptions {
            address: self.address.clone(),
            codecs: VideoCodecs {
                h265: !only_h264,
                h264: true,
            },
            cipher: self.cipher,
            login,
            statistics: true,
            tap: Some(Arc::clone(&self.tap)),
        }
    }
}

/// Runs one session, from connecting until it ends.
async fn attempt(
    connector: &Connector,
    login: Option<Login>,
    needs_h264: &mut watch::Receiver<bool>,
) -> Attempt {
    let proxy = &connector.proxy;
    let (video_sender, video) = std::sync::mpsc::sync_channel(VIDEO_QUEUE);
    let (audio_sender, audio_queues) = connector.audio.then(crate::audio::queues).unzip();
    let only_h264 = *needs_h264.borrow_and_update();
    let options = connector.options(login, only_h264);
    let mut connected_at: Option<Instant> = None;
    let mut reason = CloseReason::Closed;
    let (session, mut events) = match Session::connect(options, video_sender, audio_sender).await {
        Ok(connected) => connected,
        Err(err) => return Attempt::Failed(err),
    };
    // Each attempt has its own, so no picture of one session can reach another's window.
    let output = Arc::new(DecoderOutput::default());
    // The decoder takes the attempt once the session connected, which the device marks with a
    // keyframe that the decoder's first wait is measured from.
    let mut video = Some(video);
    let device_feed = watch::Sender::new(Feed::Waiting);
    if proxy
        .send_event(UserEvent::Session {
            session: session.clone(),
            output: Arc::clone(&output),
            device: device_feed.subscribe(),
            audio: audio_queues.as_ref().map(|queues| queues.control.clone()),
        })
        .is_err()
    {
        session.close();
    }
    // Each attempt has its own player, which starts after the window knows the session, so
    // its reports follow the session's, and no audio of one session plays in another.
    let player = audio_queues.and_then(|queues| queues.spawn(proxy.clone()));

    // The power controls and the audio settings are read once input is ready, beside the
    // events, so what they report reaches the window before its session's end.
    // The device's state is followed from then on, until the session ends.
    let mut settings_read = None;
    let mut device_follow = None;
    let mut device_state = Some(Box::pin(announce_device_state(connector, &session)));
    let mut statistics = Some(Box::pin(announce_statistics(proxy, &session)));
    let mut replaced = false;
    loop {
        let event = tokio::select! {
            biased;
            event = events.recv() => event,
            () = finished(&mut settings_read) => continue,
            () = finished(&mut device_follow) => continue,
            () = finished(&mut device_state) => continue,
            () = finished(&mut statistics) => continue,
            Ok(_) = needs_h264.wait_for(|needed| *needed), if !only_h264 && !replaced => {
                tracing::info!("connecting anew for H.264, which the TV needs");
                replaced = true;
                session.close();
                continue;
            }
        };
        let Some(event) = event else {
            break;
        };
        match &event {
            SessionEvent::Connected => {
                let connected = *connected_at.get_or_insert_with(Instant::now);
                if let Some(video) = video.take() {
                    connector.decoder.attach(DecoderAttempt {
                        video,
                        session: session.clone(),
                        output: Arc::clone(&output),
                        connected,
                    });
                }
                if proxy
                    .send_event(UserEvent::Status(Status::Connected))
                    .is_err()
                {
                    session.close();
                }
            }
            SessionEvent::InputReady => {
                let audio = player.as_ref().map(|player| player.control.clone());
                settings_read
                    .get_or_insert_with(|| Box::pin(read_settings(&session, proxy, audio)));
                device_follow.get_or_insert_with(|| {
                    Box::pin(system_state::follow(
                        &session,
                        connector.broker.clone(),
                        &device_feed,
                    ))
                });
            }
            SessionEvent::Closed(closed) => reason = closed.clone(),
        }
        let closed = matches!(event, SessionEvent::Closed(_));
        if proxy.send_event(UserEvent::SessionEvent(event)).is_err() {
            session.close();
        }
        if closed {
            break;
        }
    }
    // The decoder stops this attempt's work at its next step, or never starts it.
    connector.decoder.end(&output);
    // Joining the player keeps two from overlapping across reconnects.
    if let Some(player) = player {
        player.join().await;
    }
    // Another client may have taken the device over first, which is not to be undone.
    if replaced && matches!(reason, CloseReason::Closed) {
        return Attempt::Replaced;
    }
    let stable = connected_at.is_some_and(|at| at.elapsed() >= STABLE_SESSION);
    Attempt::Ended { stable, reason }
}

/// Wakes the window whenever the device reports something new, unless a wake-up it has not
/// handled yet already lets it find the newest state.
async fn announce_device_state(connector: &Connector, session: &Session) {
    let waiting = &connector.device_state_waiting;
    let mut states = session.device_state();
    while states.changed().await.is_ok() {
        if waiting.swap(true, Ordering::AcqRel) {
            continue;
        }
        let event = UserEvent::DeviceState(Arc::clone(waiting));
        if connector.proxy.send_event(event).is_err() {
            return;
        }
    }
}

/// Wakes the window for every new statistics of the session, about one a second.
async fn announce_statistics(proxy: &EventLoopProxy<UserEvent>, session: &Session) {
    let mut statistics = session.statistics();
    while statistics.changed().await.is_ok() {
        if proxy.send_event(UserEvent::Statistics).is_err() {
            return;
        }
    }
}

/// Reads what the device offers to power the target with, then the one reading the
/// window shows until the device pushes another, and sends each to the window.
async fn read_power(session: &Session, proxy: &EventLoopProxy<UserEvent>) {
    let power = match Power::fetch(session).await {
        Ok(power) => power,
        Err(err) => {
            tracing::warn!(reason = %error_chain(&err), "reading the power controls failed");
            return;
        }
    };
    tracing::debug!(?power, "read the power controls");
    let extension = power.extension;
    if proxy.send_event(UserEvent::Power(power)).is_err() {
        return;
    }
    let Some(extension) = extension else {
        return;
    };
    match Reading::fetch(session, extension).await {
        Ok(reading) => {
            if proxy.send_event(UserEvent::PowerReading(reading)).is_err() {
                tracing::debug!("power reading after the window closed");
            }
        }
        Err(err) => tracing::warn!(reason = %error_chain(&err), "reading the power state failed"),
    }
}

/// Reads the power controls and the rate of the target's video for the window, and the audio
/// settings for the player, if there is one, side by side.
async fn read_settings(
    session: &Session,
    proxy: &EventLoopProxy<UserEvent>,
    audio: Option<AudioControl>,
) {
    let audio = async {
        if let Some(control) = audio {
            read_audio_settings(session, control).await;
        }
    };
    let video_rate = async {
        // A device without OS Services has none, and the settings then offer no choice.
        if let Err(err) = guest::read_video_rate(session).await {
            tracing::debug!(
                reason = %error_chain(&err),
                "reading the rate of the target's video failed"
            );
        }
    };
    tokio::join!(read_power(session, proxy), audio, video_rate);
}

/// Reads the device's audio settings and hands them to the player.
///
/// A device that cannot answer leaves a setting unknown, which never fails the session.
async fn read_audio_settings(session: &Session, control: AudioControl) {
    let enabled = audio::playback_enabled(session)
        .await
        .inspect_err(
            |err| tracing::warn!(reason = %error_chain(err), "reading the audio setting failed"),
        )
        .ok();
    let identity = UsbIdentity::fetch(session)
        .await
        .inspect_err(
            |err| tracing::warn!(reason = %error_chain(err), "reading the USB identity failed"),
        )
        .ok();
    tracing::debug!(?enabled, ?identity, "read the audio settings");
    control.send(Control::Settings(DeviceSettings { enabled, identity }));
}

/// Completes with the output of `future` once it is running and has finished, which
/// empties `future`; never completes while it is empty.
async fn finished<F: Future>(future: &mut Option<Pin<Box<F>>>) -> F::Output {
    let Some(running) = future else {
        return std::future::pending().await;
    };
    let output = running.as_mut().await;
    *future = None;
    output
}

pub fn error_chain(err: &dyn std::error::Error) -> String {
    let mut text = err.to_string();
    let mut source = err.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}
