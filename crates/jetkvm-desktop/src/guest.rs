//! The target's OS Services in the window: a shared clipboard and dropped files.
//!
//! The clipboard is shared the way virtual machine tools share it: the local clipboard
//! goes to the target when the window gains focus, and the target's comes back when the
//! window loses it, so each side pastes with its own shortcut.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use jetkvm_desktop_client::guest::{self, CLIPBOARD_MAX_BYTES, ClipboardStatus};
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
    ///
    /// It counts as shared from then on, until [`UserEvent::ClipboardNotShared`] says that the
    /// target did not take it.
    pub fn push(
        &mut self,
        session: &Session,
        runtime: &tokio::runtime::Handle,
        proxy: &EventLoopProxy<UserEvent>,
    ) {
        let Some(text) = self.local.as_mut().and_then(|local| local.get_text().ok()) else {
            return;
        };
        if self.shared.as_ref() == Some(&text) || text.len() > CLIPBOARD_MAX_BYTES {
            return;
        }
        self.shared = Some(text.clone());
        runtime.spawn({
            let session = session.clone();
            let proxy = proxy.clone();
            async move {
                match guest::clipboard_set(&session, &text).await {
                    Ok(ClipboardStatus::Ok) => {
                        tracing::debug!("clipboard sent to the target");
                        return;
                    }
                    Ok(status) => tracing::info!(?status, "the target did not take the clipboard"),
                    Err(err) => tracing::warn!(%err, "sending the clipboard failed"),
                }
                if proxy
                    .send_event(UserEvent::ClipboardNotShared(text))
                    .is_err()
                {
                    tracing::debug!("the window closed before the clipboard failed");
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

    /// Forgets that `text` was shared, so the next focus sends it again; text shared since
    /// then stays.
    pub fn not_shared(&mut self, text: &str) {
        self.shared.take_if(|shared| shared == text);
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

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// Text the target did not take is sent again, unless other text was shared meanwhile, whose
    /// place the late failure must not take.
    #[test]
    fn a_failed_push_forgets_only_its_own_text() {
        let mut clipboard = ClipboardSync {
            local: None,
            shared: Some("newer".into()),
        };
        clipboard.not_shared("older");
        assert_that!(clipboard.shared, some(eq("newer")));
        clipboard.not_shared("newer");
        assert_that!(clipboard.shared, none());
    }
}
