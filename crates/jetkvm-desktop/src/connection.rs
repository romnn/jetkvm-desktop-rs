//! Keeps a session to the device: connects, reconnects after network failures, and stops
//! when another client takes over or the login ends.

use std::sync::Arc;
use std::time::Duration;

use jetkvm_client::session::{
    CloseReason, ConnectError, Session, SessionEvent, SessionOptions, VideoCodecs,
};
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
        let stop_reason = match attempt(&address, &slot, &proxy).await {
            Attempt::Ended { connected, reason } => {
                if connected {
                    retry = FIRST_RETRY;
                }
                reason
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
    /// The session ran and ended; `reason` is set when it must not reconnect on its own.
    Ended {
        connected: bool,
        reason: Option<String>,
    },
    Failed(ConnectError),
}

async fn attempt(
    address: &str,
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
    let (session, mut events) = match Session::connect(options, video_sender).await {
        Ok(connected) => connected,
        Err(err) => return Attempt::Failed(err),
    };
    if let Err(err) = spawn_decoder(video, Arc::clone(slot), proxy.clone()) {
        tracing::error!(%err, "failed to start the decoder thread");
        session.close();
    }
    if proxy
        .send_event(UserEvent::Session(session.clone()))
        .is_err()
    {
        session.close();
    }

    let mut connected = false;
    let mut taken_over = false;
    while let Some(event) = events.recv().await {
        match &event {
            SessionEvent::Connected => {
                connected = true;
                if proxy
                    .send_event(UserEvent::Status(Status::Connected))
                    .is_err()
                {
                    session.close();
                }
            }
            SessionEvent::Rpc { method, .. } if method == "otherSessionConnected" => {
                taken_over = true;
                session.close();
            }
            SessionEvent::Closed(reason) => {
                let reason = if taken_over {
                    Some("another client took over the device".into())
                } else if *reason == CloseReason::SessionExpired {
                    Some("the login expired".into())
                } else {
                    None
                };
                return Attempt::Ended { connected, reason };
            }
            _ => {}
        }
        if proxy.send_event(UserEvent::SessionEvent(event)).is_err() {
            session.close();
        }
    }
    Attempt::Ended {
        connected,
        reason: None,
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
