//! The target's OS Services in the window: a shared clipboard and dropped files.
//!
//! The clipboard is shared the way virtual machine tools share it: the local clipboard
//! goes to the target while the window has the focus, and what was copied on the target
//! meanwhile comes back when the window loses it, so each side pastes with its own shortcut.

use std::future::ready;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use jetkvm_desktop_client::guest::{self, CLIPBOARD_MAX_BYTES, ClipboardStatus, VideoRate};
use jetkvm_desktop_client::session::Session;
use jetkvm_desktop_client::state::{GuestClipboard, VideoState};
use tokio::sync::{Semaphore, watch};
use tokio::task::block_in_place;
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

/// Shares the clipboard between this computer and the target, as the viewer comes into use and
/// goes out of it; the latest change makes what is still being read moot.
///
/// The local clipboard waits for the app that owns it, for seconds if that hangs, so a task of
/// the runtime owns it, never the thread that draws.
pub struct ClipboardSync {
    usage: watch::Sender<Usage>,
}

/// Whether the viewer has the focus, and what its session offers of the target's clipboard.
#[derive(Clone, Default)]
struct Usage {
    focused: bool,
    session: Option<Session>,
    /// Nothing while the target's OS Services are not connected.
    allows: GuestClipboard,
}

impl ClipboardSync {
    pub fn new(runtime: &tokio::runtime::Handle) -> Self {
        let usage = watch::Sender::default();
        match arboard::Clipboard::new() {
            Ok(local) => {
                runtime.spawn(share_clipboard(local, usage.subscribe()));
            }
            Err(err) => tracing::warn!(%err, "no local clipboard; sharing is off"),
        }
        Self { usage }
    }

    /// Takes how things stand, which exchanges the clipboards when it differs from the last time.
    pub fn update(&self, focused: bool, session: Option<&Session>, allows: GuestClipboard) {
        self.usage.send_if_modified(|usage| {
            // A session ends before the next one starts, so two in a row are the same one.
            let same = usage.focused == focused
                && usage.session.is_some() == session.is_some()
                && usage.allows == allows;
            if !same {
                *usage = Usage {
                    focused,
                    session: session.cloned(),
                    allows,
                };
            }
            !same
        });
    }
}

async fn share_clipboard(mut local: arboard::Clipboard, mut usage: watch::Receiver<Usage>) {
    let mut exchange = Exchange::default();
    // Whether the target's clipboard could be used in the current session before.
    let mut offered = false;
    while usage.changed().await.is_ok() {
        let Usage {
            focused,
            session,
            allows,
        } = usage.borrow_and_update().clone();
        let Some(session) = session else {
            offered = false;
            continue;
        };
        if allows == GuestClipboard::default() {
            exchange.restarted |= offered;
            continue;
        }
        offered = true;
        let mut target = TargetClipboard { session, allows };
        if focused {
            let moot = || usage.has_changed().unwrap_or(true);
            exchange.begin(&mut local, &mut target, moot).await;
        } else {
            let mut newer = usage.clone();
            tokio::select! {
                biased;
                _ = newer.changed() => {}
                () = exchange.end(&mut local, &mut target) => {}
            }
        }
    }
}

/// One side's clipboard.
trait Clipboard {
    /// Returns its text, empty while it holds none it gives away, or `None` when it cannot be
    /// read.
    async fn text(&mut self) -> Option<String>;

    /// Puts `text` on it, and returns whether it took it.
    async fn put(&mut self, text: &str) -> bool;
}

impl Clipboard for arboard::Clipboard {
    fn text(&mut self) -> impl Future<Output = Option<String>> {
        ready(block_in_place(|| self.get_text()).ok())
    }

    fn put(&mut self, text: &str) -> impl Future<Output = bool> {
        let set = block_in_place(|| self.set_text(text));
        ready(
            set.inspect_err(|err| tracing::warn!(%err, "setting the local clipboard failed"))
                .is_ok(),
        )
    }
}

/// The target's clipboard, as far as it `allows` its use.
struct TargetClipboard {
    session: Session,
    allows: GuestClipboard,
}

impl Clipboard for TargetClipboard {
    async fn text(&mut self) -> Option<String> {
        if !self.allows.read {
            return None;
        }
        let content = guest::clipboard_get(&self.session)
            .await
            .inspect_err(|err| tracing::warn!(%err, "reading the target's clipboard failed"))
            .ok()?;
        match content.status {
            ClipboardStatus::Ok | ClipboardStatus::Empty | ClipboardStatus::Denied => {
                Some(content.text)
            }
            status => {
                tracing::debug!(?status, "no clipboard text");
                None
            }
        }
    }

    async fn put(&mut self, text: &str) -> bool {
        if !self.allows.write || text.len() > CLIPBOARD_MAX_BYTES {
            return false;
        }
        match guest::clipboard_set(&self.session, text).await {
            Ok(ClipboardStatus::Ok) => {
                tracing::debug!("clipboard sent to the target");
                return true;
            }
            Ok(status) => tracing::info!(?status, "the target did not take the clipboard"),
            Err(err) => tracing::warn!(%err, "sending the clipboard failed"),
        }
        false
    }
}

/// What the exchanges so far left on the two clipboards.
#[derive(Default)]
struct Exchange {
    /// The text that one side took from the other last, so an unchanged clipboard is not sent
    /// again.
    shared: String,
    /// What the target held as the viewer came into use, until what was copied there since has
    /// come back.
    before: Option<String>,
    /// Whether the target's clipboard went away while the session went on, as when the target
    /// restarts, which empties it.
    restarted: bool,
}

impl Exchange {
    /// Sends the local clipboard to the target as the viewer comes into use, unless it is the
    /// shared one or `moot` tells of a newer change by the time it is read.
    async fn begin(
        &mut self,
        local: &mut impl Clipboard,
        target: &mut impl Clipboard,
        moot: impl Fn() -> bool,
    ) {
        // A target with a text kept its clipboard or got a new one, neither of which is replaced.
        if self.restarted && target.text().await.is_some_and(|text| text.is_empty()) {
            self.shared.clear();
        }
        self.restarted = false;
        let text = local.text().await.filter(|text| !text.is_empty());
        if moot() {
            return;
        }
        // Once sent, the target may take the text, so even a newer change waits for the answer.
        // Without it, the text would later pass for the target's own and replace what was copied
        // here meanwhile.
        if let Some(text) = text.filter(|text| *text != self.shared)
            && target.put(&text).await
        {
            self.before = Some(text.clone());
            self.shared = text;
        } else if self.before.is_none() {
            self.before = target.text().await;
        }
    }

    /// Brings back what was copied on the target since the viewer came into use, as it goes out
    /// of use.
    async fn end(&mut self, local: &mut impl Clipboard, target: &mut impl Clipboard) {
        // Without knowing what was there before, nothing tells whether the text is new.
        let Some(before) = &self.before else {
            return;
        };
        let text = target.text().await;
        let new = text.filter(|text| !text.is_empty() && text != before);
        self.before = None;
        if let Some(text) = new
            && local.put(&text).await
        {
            self.shared = text;
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// A clipboard that holds a text, or none while that is empty.
    #[derive(Debug, PartialEq)]
    struct Text(String);

    impl Clipboard for Text {
        fn text(&mut self) -> impl Future<Output = Option<String>> {
            ready(Some(self.0.clone()))
        }

        fn put(&mut self, text: &str) -> impl Future<Output = bool> {
            self.0 = text.to_owned();
            ready(true)
        }
    }

    /// The first text goes to the target, and none of what the target held before comes back,
    /// even when there is no text here to send, as with a picture.
    #[tokio::test]
    async fn the_first_use_brings_nothing_back() {
        for (here, there) in [("here", "here"), ("", "old")] {
            let mut exchange = Exchange::default();
            let (mut local, mut target) = (Text(here.into()), Text("old".into()));
            exchange.begin(&mut local, &mut target, || false).await;
            exchange.end(&mut local, &mut target).await;
            assert_that!(local, eq(&Text(here.into())));
            assert_that!(target, eq(&Text(there.into())));
        }
    }

    /// Only what was copied on the target during a use comes back at its end, and it is not sent
    /// over a later text there.
    #[tokio::test]
    async fn what_was_copied_meanwhile_comes_back() {
        let mut exchange = Exchange::default();
        let (mut local, mut target) = (Text("here".into()), Text("old".into()));
        exchange.begin(&mut local, &mut target, || false).await;
        target.0 = "copied".into();
        // The session was lost and is back, with the viewer still in use.
        exchange.begin(&mut local, &mut target, || false).await;
        assert_that!(target, eq(&Text("copied".into())));
        exchange.end(&mut local, &mut target).await;
        assert_that!(local, eq(&Text("copied".into())));

        // Copied while the viewer was not in use
        target.0 = "later".into();
        exchange.begin(&mut local, &mut target, || false).await;
        exchange.end(&mut local, &mut target).await;
        assert_that!(local, eq(&Text("copied".into())));
        assert_that!(target, eq(&Text("later".into())));
    }

    /// A target that restarted gets the text it lost again, but keeps one it holds.
    #[tokio::test]
    async fn a_restarted_target_gets_the_text_again() {
        for (after_restart, expected) in [("", "here"), ("kept", "kept")] {
            let mut exchange = Exchange::default();
            let (mut local, mut target) = (Text("here".into()), Text(String::new()));
            exchange.begin(&mut local, &mut target, || false).await;
            exchange.restarted = true;
            target.0 = after_restart.into();
            exchange.begin(&mut local, &mut target, || false).await;
            assert_that!(target, eq(&Text(expected.into())));
        }
    }
}
