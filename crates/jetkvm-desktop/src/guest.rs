//! The target's OS Services in the window: a shared clipboard and dropped files.
//!
//! The clipboard is shared the way virtual machine tools share it: the local clipboard
//! goes to the target when the window gains focus, and the target's comes back when the
//! window loses it, so each side pastes with its own shortcut.

use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use jetkvm_desktop_client::guest::{self, CLIPBOARD_MAX_BYTES, ClipboardStatus, VideoRate};
use jetkvm_desktop_client::session::Session;
use jetkvm_desktop_client::state::VideoState;
use parking_lot::Mutex;
use tokio::sync::Semaphore;
use winit::event_loop::EventLoopProxy;

use crate::UserEvent;

/// How far OS Services on the target can be used, as the device reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Services {
    /// Off in the device's settings, or not part of its firmware.
    Off,
    /// Waiting for the target's user to allow the device with this fingerprint.
    AwaitingApproval {
        fingerprint: String,
    },
    NotConnected,
    Connected,
}

impl Services {
    pub fn of(state: &VideoState) -> Self {
        match &state.os_services {
            Some(services) if services.enabled && services.approval_pending => {
                Self::AwaitingApproval {
                    fingerprint: services.fingerprint.clone(),
                }
            }
            Some(services) if services.enabled && services.connected => Self::Connected,
            Some(services) if services.enabled => Self::NotConnected,
            _ => Self::Off,
        }
    }
}

/// How often a running transfer reports progress.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// Shares the clipboard between this computer and the target.
///
/// Using the local clipboard waits for the app that owns it, for seconds if that hangs, so it
/// happens on a thread of the runtime that may block, never on the one that draws.
pub struct ClipboardSync {
    local: Arc<Mutex<LocalClipboard>>,
}

struct LocalClipboard {
    clipboard: Option<arboard::Clipboard>,
    /// The text both sides last held, so an unchanged clipboard is not sent again.
    shared: Option<String>,
}

impl LocalClipboard {
    /// Returns the clipboard's text if it changed since it was last shared, and counts it as
    /// shared.
    fn take_changed(&mut self) -> Option<String> {
        let text = self.clipboard.as_mut()?.get_text().ok()?;
        if self.shared.as_ref() == Some(&text) || text.len() > CLIPBOARD_MAX_BYTES {
            return None;
        }
        self.shared = Some(text.clone());
        Some(text)
    }

    fn accept(&mut self, text: String) {
        if text.is_empty() || self.shared.as_ref() == Some(&text) {
            return;
        }
        let Some(clipboard) = self.clipboard.as_mut() else {
            return;
        };
        match clipboard.set_text(text.clone()) {
            Ok(()) => self.shared = Some(text),
            Err(err) => tracing::warn!(%err, "setting the local clipboard failed"),
        }
    }
}

impl ClipboardSync {
    pub fn new() -> Self {
        let clipboard = arboard::Clipboard::new()
            .inspect_err(|err| tracing::warn!(%err, "no local clipboard; sharing is off"))
            .ok();
        Self {
            local: Arc::new(Mutex::new(LocalClipboard {
                clipboard,
                shared: None,
            })),
        }
    }

    /// Sends the local clipboard to the target, if it changed since it was last shared.
    pub fn push(&self, session: &Session, runtime: &tokio::runtime::Handle) {
        let local = Arc::clone(&self.local);
        let session = session.clone();
        runtime.spawn(async move {
            let changed = tokio::task::spawn_blocking(move || local.lock().take_changed()).await;
            let Ok(Some(text)) = changed else {
                return;
            };
            match guest::clipboard_set(&session, &text).await {
                Ok(ClipboardStatus::Ok) => tracing::debug!("clipboard sent to the target"),
                Ok(status) => tracing::info!(?status, "the target did not take the clipboard"),
                Err(err) => tracing::warn!(%err, "sending the clipboard failed"),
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
    pub fn accept(&self, text: String, runtime: &tokio::runtime::Handle) {
        let local = Arc::clone(&self.local);
        runtime.spawn_blocking(move || local.lock().accept(text));
    }
}

/// The fixed rate the settings offer for the target's video, over a path too slow for the
/// automatic one.
///
/// At 2.5 Mbit/s and 30 fps, a device sending 4K video over its own Tailscale kept up with the
/// pointer, which it did not at its automatic rate.
pub const LOW_VIDEO_RATE: VideoRate = VideoRate::Fixed {
    kilobits_per_second: NonZeroU32::new(2500).unwrap(),
    frames_per_second: NonZeroU32::new(30).unwrap(),
};

/// Names `rate` for the settings.
pub fn video_rate_name(rate: &VideoRate) -> String {
    match rate {
        VideoRate::Automatic => "automatic".into(),
        VideoRate::Fixed {
            kilobits_per_second,
            frames_per_second,
        } => format!(
            "{} Mbit/s, {frames_per_second} fps",
            f64::from(kilobits_per_second.get()) / 1000.0
        ),
        VideoRate::Other(setting) => setting.clone(),
    }
}

/// Asks the device for `rate`, which the settings show once the device reports it.
pub fn set_video_rate(rate: VideoRate, session: &Session, runtime: &tokio::runtime::Handle) {
    runtime.spawn({
        let session = session.clone();
        async move {
            if let Err(err) = guest::set_video_rate(&session, &rate).await {
                tracing::warn!(
                    reason = %crate::connection::error_chain(&err),
                    "setting the rate of the target's video failed"
                );
            }
        }
    });
}

/// A file on its way to the target, as the viewer shows it.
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

/// Starts copying the file at `path` to the target and returns its entry for the viewer.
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
