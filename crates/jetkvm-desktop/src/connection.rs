//! Keeps a session to the device: connects, reconnects after network failures, logs in
//! when the device asks for its password, and stops when another client takes over.

use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use jetkvm_client::auth::{self, Login, LoginError};
use jetkvm_client::power::{Power, Reading};
use jetkvm_client::session::{
    CloseReason, ConnectError, Session, SessionEvent, SessionOptions, VideoCodecs,
};
use jetkvm_client::system_state::{self, Broker, Feed};
use jetkvm_video::VideoContext;
use tokio::sync::{oneshot, watch};
use winit::event_loop::EventLoopProxy;

use crate::UserEvent;
use crate::pipeline::{DecoderOutput, Fate, ReadyFrame, spawn_decoder};

/// Encoded frames the decoder may fall behind by before the session drops frames.
///
/// Half a second of video absorbs the bursts the network releases after a retransmission;
/// a decoder that falls further behind than that cannot catch up, and starts again at a
/// keyframe.
const VIDEO_QUEUE: usize = 30;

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
/// The login lives only here, in memory, and is used again for every reconnect until the
/// device refuses it.
/// With `hud`, every session collects the statistics the HUD shows and follows the
/// device's state on that broker.
pub async fn run(
    address: String,
    video_context: VideoContext,
    proxy: EventLoopProxy<UserEvent>,
    hud: Option<Broker>,
) {
    let mut retry = FIRST_RETRY;
    let mut login: Option<Login> = None;
    loop {
        if proxy
            .send_event(UserEvent::Status(Status::Connecting))
            .is_err()
        {
            return;
        }
        let attempted = attempt(
            &address,
            login.clone(),
            &video_context,
            &proxy,
            hud.as_ref(),
        )
        .await;
        let (next, stable) = match attempted {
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
                if log_in(&address, reason, &proxy, &mut login).await.is_err() {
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
    address: &str,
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
}

async fn attempt(
    address: &str,
    login: Option<Login>,
    video_context: &VideoContext,
    proxy: &EventLoopProxy<UserEvent>,
    hud: Option<&Broker>,
) -> Attempt {
    let statistics = hud.is_some();
    let (video_sender, video) = std::sync::mpsc::sync_channel(VIDEO_QUEUE);
    let options = SessionOptions {
        address: address.into(),
        codecs: VideoCodecs {
            h265: true,
            h264: true,
        },
        login,
        statistics,
    };
    let mut connected_at: Option<Instant> = None;
    let mut reason = CloseReason::Closed;
    let (session, mut events) = match Session::connect(options, video_sender).await {
        Ok(connected) => connected,
        Err(err) => return Attempt::Failed(err),
    };
    // Each attempt has its own, so no picture of one session can reach another's window.
    let output = Arc::new(DecoderOutput::default());
    let decoder = match spawn_decoder(
        video,
        video_context.clone(),
        session.clone(),
        Arc::clone(&output),
        proxy.clone(),
        statistics,
    ) {
        Ok(handle) => Some(handle),
        Err(err) => {
            tracing::error!(%err, "failed to start the decoder thread");
            session.close();
            None
        }
    };
    let device_feed = hud.map(|_| watch::Sender::new(Feed::Waiting));
    if proxy
        .send_event(UserEvent::Session {
            session: session.clone(),
            output: Arc::clone(&output),
            device: device_feed.as_ref().map(watch::Sender::subscribe),
        })
        .is_err()
    {
        session.close();
    }

    // The power controls are read once input is ready, beside the events, so what they
    // report reaches the window before its session's end.
    // The device's state is followed from then on for the HUD, until the session ends.
    let mut power_read = None;
    let mut device_follow = None;
    loop {
        let event = tokio::select! {
            biased;
            event = events.recv() => event,
            () = finished(&mut power_read) => continue,
            () = finished(&mut device_follow) => continue,
        };
        let Some(event) = event else {
            break;
        };
        match &event {
            SessionEvent::Connected => {
                connected_at.get_or_insert_with(Instant::now);
                if proxy
                    .send_event(UserEvent::Status(Status::Connected))
                    .is_err()
                {
                    session.close();
                }
            }
            SessionEvent::InputReady => {
                power_read.get_or_insert_with(|| Box::pin(read_power(&session, proxy)));
                if let Some((broker, feed)) = hud.zip(device_feed.as_ref()) {
                    device_follow.get_or_insert_with(|| {
                        Box::pin(system_state::follow(&session, broker.clone(), feed))
                    });
                }
            }
            SessionEvent::Closed(closed) => reason = closed.clone(),
            _ => {}
        }
        let closed = matches!(event, SessionEvent::Closed(_));
        if proxy.send_event(UserEvent::SessionEvent(event)).is_err() {
            session.close();
        }
        if closed {
            break;
        }
    }
    if let Some(handle) = decoder {
        end_decoder(handle, &output).await;
    }
    let stable = connected_at.is_some_and(|at| at.elapsed() >= STABLE_SESSION);
    Attempt::Ended { stable, reason }
}

/// Waits for the ended session's decoder thread, and ends the way of the picture it left
/// in `output`.
async fn end_decoder(handle: std::thread::JoinHandle<()>, output: &DecoderOutput) {
    // The ended session's task drops the video channel, which ends the decoder thread;
    // joining it here keeps two decoders from overlapping across reconnects.
    if let Err(err) = tokio::task::spawn_blocking(move || handle.join()).await {
        tracing::warn!(%err, "failed to join the decoder thread");
    }
    // The decoder has ended, so a picture still waiting in its slot is its last, and its
    // access unit's way ends here.
    if let Some(ReadyFrame {
        unit: Some(unit),
        handed_out,
        ..
    }) = output.slot.take()
    {
        unit.log(Fate::Discarded { handed_out });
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
