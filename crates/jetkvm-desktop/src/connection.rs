//! Keeps a session to the device: connects, reconnects after network failures, and stops
//! when another client takes over or the login ends.

use std::sync::Arc;
use std::time::{Duration, Instant};

use jetkvm_client::session::{
    CloseReason, ConnectError, Session, SessionEvent, SessionOptions, VideoCodecs,
};
use jetkvm_video::VideoContext;
use tokio::sync::Notify;
use winit::event_loop::EventLoopProxy;

use crate::UserEvent;
use crate::pipeline::{FrameSlot, spawn_decoder};

/// Encoded frames the decoder may fall behind by before the session resynchronises.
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
#[derive(Debug, Clone)]
pub enum Status {
    /// Connecting for the first time or after a failure.
    Connecting,
    /// Connected and streaming.
    Connected,
    /// Waiting before the next attempt.
    Retrying { after: Duration, reason: String },
    /// Not reconnecting until the user asks to.
    Stopped { reason: String },
}

/// Runs the connection on the current tokio runtime until the event loop goes away.
///
/// `resume` wakes a stopped connection when the user asks to reconnect.
pub async fn run(
    address: String,
    video_context: VideoContext,
    slot: Arc<FrameSlot>,
    proxy: EventLoopProxy<UserEvent>,
    resume: Arc<Notify>,
) {
    let mut retry = FIRST_RETRY;
    loop {
        if proxy
            .send_event(UserEvent::Status(Status::Connecting))
            .is_err()
        {
            return;
        }
        let stop_reason = match attempt(&address, &video_context, &slot, &proxy).await {
            Attempt::Ended {
                stable,
                stop_reason: Some(reason),
                ..
            } => {
                if stable {
                    retry = FIRST_RETRY;
                }
                Some(reason)
            }
            Attempt::Ended {
                stable,
                stop_reason: None,
                disconnect_reason,
            } => {
                if stable {
                    retry = FIRST_RETRY;
                }
                let status = Status::Retrying {
                    after: retry,
                    reason: disconnect_reason,
                };
                if proxy.send_event(UserEvent::Status(status)).is_err() {
                    return;
                }
                tokio::time::sleep(retry).await;
                retry = (retry * 2).min(LAST_RETRY);
                continue;
            }
            Attempt::Failed(err) => match err {
                ConnectError::PasswordRequired => {
                    Some("the device requires a password, which is not supported yet".into())
                }
                other => {
                    let reason = error_chain(&other);
                    tracing::warn!(%reason, "connecting failed");
                    let status = Status::Retrying {
                        after: retry,
                        reason,
                    };
                    if proxy.send_event(UserEvent::Status(status)).is_err() {
                        return;
                    }
                    tokio::time::sleep(retry).await;
                    retry = (retry * 2).min(LAST_RETRY);
                    continue;
                }
            },
        };
        if let Some(reason) = stop_reason {
            if proxy
                .send_event(UserEvent::Status(Status::Stopped { reason }))
                .is_err()
            {
                return;
            }
            resume.notified().await;
            retry = FIRST_RETRY;
        }
    }
}

enum Attempt {
    /// The session ran and ended; `stop_reason` is set when it must not reconnect on its own.
    Ended {
        stable: bool,
        stop_reason: Option<String>,
        disconnect_reason: String,
    },
    Failed(ConnectError),
}

async fn attempt(
    address: &str,
    video_context: &VideoContext,
    slot: &Arc<FrameSlot>,
    proxy: &EventLoopProxy<UserEvent>,
) -> Attempt {
    let (video_sender, video) = std::sync::mpsc::sync_channel(VIDEO_QUEUE);
    let options = SessionOptions {
        address: address.into(),
        codecs: VideoCodecs {
            h265: true,
            h264: true,
        },
    };
    let mut connected_at: Option<Instant> = None;
    let mut stop_reason = None;
    let mut disconnect_reason = String::from("session ended");
    let decoder = {
        let (session, mut events) = match Session::connect(options, video_sender).await {
            Ok(connected) => connected,
            Err(err) => return Attempt::Failed(err),
        };
        let decoder = match spawn_decoder(
            video,
            video_context.clone(),
            Arc::clone(slot),
            proxy.clone(),
        ) {
            Ok(handle) => Some(handle),
            Err(err) => {
                tracing::error!(%err, "failed to start the decoder thread");
                session.close();
                None
            }
        };
        if proxy
            .send_event(UserEvent::Session(session.clone()))
            .is_err()
        {
            session.close();
        }

        let mut taken_over = false;
        while let Some(event) = events.recv().await {
            let closed = match &event {
                SessionEvent::Connected => {
                    connected_at.get_or_insert_with(Instant::now);
                    if proxy
                        .send_event(UserEvent::Status(Status::Connected))
                        .is_err()
                    {
                        session.close();
                    }
                    false
                }
                SessionEvent::Rpc { method, .. } if method == "otherSessionConnected" => {
                    taken_over = true;
                    session.close();
                    false
                }
                SessionEvent::Closed(reason) => {
                    stop_reason = if taken_over {
                        Some("another client took over the device".into())
                    } else if *reason == CloseReason::SessionExpired {
                        Some("the login expired".into())
                    } else {
                        None
                    };
                    disconnect_reason = match reason {
                        CloseReason::Closed => "closed".into(),
                        CloseReason::Disconnected(detail) => detail.clone(),
                        CloseReason::SessionExpired => "the login expired".into(),
                    };
                    true
                }
                _ => false,
            };
            if proxy.send_event(UserEvent::SessionEvent(event)).is_err() {
                session.close();
            }
            if closed {
                break;
            }
        }
        // `session` drops at the end of this scope so the video channel closes before
        // joining the decoder thread; two decoders therefore never overlap across reconnects.
        decoder
    };
    if let Some(handle) = decoder
        && let Err(err) = tokio::task::spawn_blocking(move || handle.join()).await
    {
        tracing::warn!(%err, "failed to join the decoder thread");
    }
    let stable = connected_at.is_some_and(|at| at.elapsed() >= STABLE_SESSION);
    Attempt::Ended {
        stable,
        stop_reason,
        disconnect_reason,
    }
}

fn error_chain(err: &dyn std::error::Error) -> String {
    let mut text = err.to_string();
    let mut source = err.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}
