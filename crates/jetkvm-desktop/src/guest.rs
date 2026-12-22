//! The target's OS Services in the window: a shared clipboard and dropped files.
//!
//! The clipboard is shared the way virtual machine tools share it: the local clipboard
//! goes to the target when the window gains focus, and the target's comes back when the
//! window loses it, so each side pastes with its own shortcut.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use jetkvm_desktop_client::guest::{self, CLIPBOARD_MAX_BYTES, ClipboardStatus, VideoRate};
use jetkvm_desktop_client::session::Session;
use tokio::sync::Semaphore;
use winit::event_loop::EventLoopProxy;

use crate::UserEvent;

/// How often a running transfer reports progress.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// Shares the clipboard between this computer and the target.
pub struct ClipboardSync {
    local: Option<arboard::Clipboard>,
    /// The text both sides last held, so an unchanged clipboard is not sent again.
    shared: Option<String>,
}

impl ClipboardSync {
    pub fn new() -> Self {
        let local = arboard::Clipboard::new()
            .inspect_err(|err| tracing::warn!(%err, "no local clipboard; sharing is off"))
            .ok();
        Self {
            local,
            shared: None,
        }
    }

    /// Sends the local clipboard to the target, if it changed since it was last shared.
    pub fn push(&mut self, session: &Session, runtime: &tokio::runtime::Handle) {
        let Some(text) = self.local.as_mut().and_then(|local| local.get_text().ok()) else {
            return;
        };
        if self.shared.as_ref() == Some(&text) || text.len() > CLIPBOARD_MAX_BYTES {
            return;
        }
        self.shared = Some(text.clone());
        runtime.spawn({
            let session = session.clone();
            async move {
                match guest::clipboard_set(&session, &text).await {
                    Ok(ClipboardStatus::Ok) => tracing::debug!("clipboard sent to the target"),
                    Ok(status) => tracing::info!(?status, "the target did not take the clipboard"),
                    Err(err) => tracing::warn!(%err, "sending the clipboard failed"),
                }
            }
        });
    }

    /// Asks the target for its clipboard; the answer arrives as
    /// [`UserEvent::GuestClipboard`].
    pub fn pull(
        session: &Session,
        runtime: &tokio::runtime::Handle,
        proxy: &EventLoopProxy<UserEvent>,
    ) {
        runtime.spawn({
            let session = session.clone();
            let proxy = proxy.clone();
            async move {
                match guest::clipboard_get(&session).await {
                    Ok(content) if content.status == ClipboardStatus::Ok => {
                        if proxy
                            .send_event(UserEvent::GuestClipboard(content.text))
                            .is_err()
                        {
                            tracing::debug!("clipboard arrived after the window closed");
                        }
                    }
                    Ok(content) => tracing::debug!(status = ?content.status, "no clipboard text"),
                    Err(err) => tracing::warn!(%err, "reading the target's clipboard failed"),
                }
            }
        });
    }

    /// Puts text from the target on the local clipboard.
    pub fn accept(&mut self, text: String) {
        if text.is_empty() || self.shared.as_ref() == Some(&text) {
            return;
        }
        let Some(local) = self.local.as_mut() else {
            return;
        };
        match local.set_text(text.clone()) {
            Ok(()) => self.shared = Some(text),
            Err(err) => tracing::warn!(%err, "setting the local clipboard failed"),
        }
    }
}

/// The rates of the target's video the panel offers.
///
/// The device's own sending runs out of CPU near 13 Mbit/s, which full-screen motion reaches at
/// the automatic rate, and sooner over its own VPN, where 2.5 Mbit/s at 30 fps kept up.
pub const VIDEO_RATES: [VideoRate; 3] = [
    VideoRate::Automatic,
    VideoRate::Fixed {
        kilobits_per_second: 5000,
        frames_per_second: 30,
    },
    VideoRate::Fixed {
        kilobits_per_second: 2500,
        frames_per_second: 30,
    },
];

/// Names `rate` for the panel.
pub fn video_rate_name(rate: VideoRate) -> String {
    match rate {
        VideoRate::Automatic => "automatic".into(),
        VideoRate::Fixed {
            kilobits_per_second,
            frames_per_second,
        } => format!(
            "{} Mbit/s, {frames_per_second} fps",
            f64::from(kilobits_per_second) / 1000.0
        ),
    }
}

/// Reads the rate of the target's video from the device and tells the window.
///
/// A device without OS Services has none, and the window then offers no choice.
pub async fn read_video_rate(session: &Session, proxy: &EventLoopProxy<UserEvent>) {
    match guest::video_rate(session).await {
        Ok(rate) => {
            if proxy.send_event(UserEvent::GuestVideoRate(rate)).is_err() {
                tracing::debug!("video rate read after the window closed");
            }
        }
        Err(err) => tracing::debug!(
            reason = %crate::connection::error_chain(&err),
            "reading the rate of the target's video failed"
        ),
    }
}

/// Sets the rate of the target's video, then tells the window the one the device has, which is
/// the old one when it refused.
pub fn set_video_rate(
    rate: VideoRate,
    session: &Session,
    runtime: &tokio::runtime::Handle,
    proxy: &EventLoopProxy<UserEvent>,
) {
    runtime.spawn({
        let session = session.clone();
        let proxy = proxy.clone();
        async move {
            if let Err(err) = guest::set_video_rate(&session, rate).await {
                tracing::warn!(
                    reason = %crate::connection::error_chain(&err),
                    "setting the rate of the target's video failed"
                );
            }
            read_video_rate(&session, &proxy).await;
        }
    });
}

/// A file on its way to the target, as the status panel shows it.
pub struct Transfer {
    pub id: u64,
    pub name: String,
    pub size: u64,
    pub sent: u64,
    /// `None` while running; then where the target saved it, or why it failed.
    pub outcome: Option<Result<String, String>>,
}

/// Progress of one transfer, sent from its task to the window.
#[derive(Debug)]
pub struct TransferUpdate {
    pub id: u64,
    pub sent: u64,
    pub outcome: Option<Result<String, String>>,
}

impl Transfer {
    pub fn apply(&mut self, update: TransferUpdate) {
        self.sent = update.sent;
        if update.outcome.is_some() {
            self.outcome = update.outcome;
        }
    }
}

/// Starts copying the file at `path` to the target and returns its entry for the panel.
///
/// Files go one at a time, in the order of their permits from `turns`, a one-permit
/// semaphore: the device writes them over one USB link, and each running transfer holds
/// a data channel's share of the connection.
pub fn start_transfer(
    id: u64,
    path: PathBuf,
    turns: &Arc<Semaphore>,
    session: &Session,
    runtime: &tokio::runtime::Handle,
    proxy: &EventLoopProxy<UserEvent>,
) -> Transfer {
    let name = path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    );
    let size = std::fs::metadata(&path).map_or(0, |metadata| metadata.len());
    runtime.spawn({
        let turns = Arc::clone(turns);
        let session = session.clone();
        let proxy = proxy.clone();
        async move {
            // The permit is held until the task ends, so files go one at a time.
            // The semaphore is never closed, so a permit always comes.
            let Ok(_turn) = turns.acquire().await else {
                return;
            };
            let send = |sent, outcome| {
                let update = TransferUpdate { id, sent, outcome };
                if proxy.send_event(UserEvent::Transfer(update)).is_err() {
                    tracing::debug!("transfer progress after the window closed");
                }
            };
            let mut reported = Instant::now();
            let mut last_sent = 0;
            let result = guest::drop_file(&session, &path, |sent| {
                last_sent = sent;
                if reported.elapsed() >= PROGRESS_INTERVAL {
                    reported = Instant::now();
                    send(sent, None);
                }
            })
            .await;
            let outcome = match result {
                Ok(outcome) if outcome.status == "ok" => {
                    Ok(outcome.path.unwrap_or_else(|| "saved".into()))
                }
                Ok(outcome) => Err(outcome.status),
                Err(err) => Err(err.to_string()),
            };
            send(last_sent, Some(outcome));
        }
    });
    Transfer {
        id,
        name,
        size,
        sent: 0,
        outcome: None,
    }
}
