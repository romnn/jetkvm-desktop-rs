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
            // OS Services itself, without a JetKVM in between, reports nothing of the kind.
            None if state.source == "guest" => Self::Connected,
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
    usage: watch::Sender<Usage<TargetClipboard>>,
}

/// Whether the viewer has the focus, and the target's clipboard while a session can use it.
#[derive(Clone)]
struct Usage<T> {
    focused: bool,
    target: Option<T>,
}

impl ClipboardSync {
    pub fn new(runtime: &tokio::runtime::Handle) -> Self {
        let usage = watch::Sender::new(Usage {
            focused: false,
            target: None,
        });
        match arboard::Clipboard::new() {
            Ok(local) => {
                runtime.spawn(share_clipboard(local, usage.subscribe()));
            }
            Err(err) => tracing::warn!(%err, "no local clipboard; sharing is off"),
        }
        Self { usage }
    }

    /// Takes how things stand, which exchanges the clipboards when it differs from the last time.
    pub fn update(&self, focused: bool, session: Option<&Session>, allows: Option<GuestClipboard>) {
        let target = session
            .zip(allows)
            .map(|(session, allows)| TargetClipboard {
                session: session.clone(),
                allows,
            });
        self.usage.send_if_modified(|usage| {
            // A session ends before the next one starts, so two in a row are the same one.
            let allowed = |target: &Option<TargetClipboard>| target.as_ref().map(|it| it.allows);
            let same = usage.focused == focused && allowed(&usage.target) == allowed(&target);
            *usage = Usage { focused, target };
            !same
        });
    }
}

async fn share_clipboard<T: Clipboard + Clone>(
    mut local: impl Clipboard,
    mut usage: watch::Receiver<Usage<T>>,
) {
    let mut exchange = Exchange::default();
    let mut was_focused = false;
    while usage.changed().await.is_ok() {
        let Usage { focused, target } = usage.borrow_and_update().clone();
        // A target that comes back only later must not replace what was copied here since.
        let left = was_focused && !focused;
        was_focused = focused;
        let Some(mut target) = target else {
            exchange.reconnected = true;
            continue;
        };
        if focused {
            let moot = || usage.has_changed().unwrap_or(true);
            exchange.begin(&mut local, &mut target, moot).await;
        } else if left {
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

    /// Returns whether it says that it holds nothing at all, not even a picture or files.
    async fn holds_nothing(&mut self) -> bool {
        false
    }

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
#[derive(Clone)]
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

    async fn holds_nothing(&mut self) -> bool {
        self.allows.read
            && guest::clipboard_get(&self.session)
                .await
                .is_ok_and(|content| content.holds_nothing())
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
    /// Whether the session was lost since the viewer last came into use, as when the target
    /// restarts.
    reconnected: bool,
}

impl Exchange {
    /// Sends the local clipboard to the target as the viewer comes into use, unless it is the
    /// shared one or `moot` tells of a newer change by the time it is read.
    ///
    /// A target that restarted has lost the shared one, so it goes there again.
    /// Only after a reconnect can the target have restarted: a clipboard that is emptied during a
    /// session stays empty.
    async fn begin(
        &mut self,
        local: &mut impl Clipboard,
        target: &mut impl Clipboard,
        moot: impl Fn() -> bool,
    ) {
        let text = local.text().await.filter(|text| !text.is_empty());
        let lost =
            self.reconnected && text.as_ref() == Some(&self.shared) && target.holds_nothing().await;
        if moot() {
            return;
        }
        self.reconnected = false;
        // Once sent, the target may take the text, so even a newer change waits for the answer.
        // Without it, the text would later pass for the target's own and replace what was copied
        // here meanwhile.
        if let Some(text) = text.filter(|text| lost || *text != self.shared)
            && target.put(&text).await
        {
            self.before = Some(text.clone());
            self.shared = text;
        } else if self.before.is_none() {
            self.before = target.text().await;
        }
    }

    /// Brings back what was copied on the target since the viewer came into use, as the focus
    /// leaves it.
    ///
    /// What cannot be read or put here now comes back the next time.
    async fn end(&mut self, local: &mut impl Clipboard, target: &mut impl Clipboard) {
        // Without knowing what was there before, nothing tells whether the text is new.
        let Some(before) = &self.before else {
            return;
        };
        let Some(text) = target.text().await else {
            return;
        };
        if !text.is_empty() && text != *before {
            if !local.put(&text).await {
                return;
            }
            self.shared = text;
        }
        self.before = None;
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
    use parking_lot::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// A clipboard with a text, which is empty while it holds something else, or `None` while it
    /// cannot be read.
    #[derive(Clone)]
    struct Text {
        text: Arc<Mutex<Option<String>>>,
        /// Whether it says that it holds nothing.
        nothing: Arc<AtomicBool>,
    }

    impl Text {
        fn new(text: &str) -> Self {
            Self {
                text: Arc::new(Mutex::new(Some(text.into()))),
                nothing: Arc::default(),
            }
        }

        fn copy(&self, text: &str) {
            *self.text.lock() = Some(text.into());
            self.nothing.store(false, Ordering::Relaxed);
        }

        fn empty(&self) {
            self.copy("");
            self.nothing.store(true, Ordering::Relaxed);
        }

        fn get(&self) -> Option<String> {
            self.text.lock().clone()
        }
    }

    impl Clipboard for Text {
        fn text(&mut self) -> impl Future<Output = Option<String>> {
            ready(self.get())
        }

        async fn holds_nothing(&mut self) -> bool {
            tokio::task::yield_now().await;
            self.nothing.load(Ordering::Relaxed)
        }

        fn put(&mut self, text: &str) -> impl Future<Output = bool> {
            self.copy(text);
            ready(true)
        }
    }

    /// Both clipboards, and the viewer that shares them.
    struct Shared {
        local: Text,
        target: Text,
        usage: watch::Sender<Usage<Text>>,
    }

    impl Shared {
        /// Starts sharing without a session, and with the viewer not in use.
        fn new(local: &str, target: &str) -> Self {
            let (local, target) = (Text::new(local), Text::new(target));
            let usage = watch::Sender::new(Usage {
                focused: false,
                target: None,
            });
            tokio::spawn(share_clipboard(local.clone(), usage.subscribe()));
            Self {
                local,
                target,
                usage,
            }
        }

        /// Gives the viewer the focus or takes it, with a session or without one.
        async fn set(&self, focused: bool, connected: bool) {
            self.begin_to_set(focused, connected).await;
            // The exchange runs to its end meanwhile, as it waits only once.
            tokio::task::yield_now().await;
        }

        /// Does the same, but returns while the target is still asked whether it holds nothing.
        async fn begin_to_set(&self, focused: bool, connected: bool) {
            self.usage.send_replace(Usage {
                focused,
                target: connected.then(|| self.target.clone()),
            });
            tokio::task::yield_now().await;
        }

        fn assert(&self, local: &str, target: &str) {
            assert_that!(self.local.get(), some(eq(local)));
            assert_that!(self.target.get(), some(eq(target)));
        }
    }

    /// The local text goes to a target that comes up while the viewer has the focus, and none of
    /// what the target held before comes back, even when there is no text here to send.
    #[tokio::test]
    async fn the_first_use_brings_nothing_back() {
        for (local, sent) in [("here", "here"), ("", "old")] {
            let shared = Shared::new(local, "old");
            shared.set(true, false).await;
            shared.set(true, true).await;
            shared.set(false, true).await;
            shared.assert(local, sent);
        }
    }

    /// Only what was copied on the target during a use comes back at its end, also when the
    /// session was lost in between, and it is not sent over a later text there.
    #[tokio::test]
    async fn what_was_copied_meanwhile_comes_back() {
        let shared = Shared::new("here", "old");
        shared.set(true, true).await;
        shared.target.copy("copied");
        shared.set(true, false).await;
        shared.set(true, true).await;
        shared.assert("here", "copied");
        shared.set(false, true).await;
        shared.assert("copied", "copied");

        // Copied while the viewer was not in use
        shared.target.copy("later");
        shared.set(true, true).await;
        shared.set(false, true).await;
        shared.assert("copied", "later");
    }

    /// A session that comes back while the viewer is not in use leaves the local clipboard alone.
    #[tokio::test]
    async fn a_reconnect_brings_nothing_back() {
        let shared = Shared::new("here", "old");
        shared.set(true, true).await;
        shared.target.copy("copied");
        shared.set(true, false).await;
        shared.set(false, false).await;
        shared.local.copy("newer");
        shared.set(false, true).await;
        shared.assert("newer", "copied");
    }

    /// A target that restarted gets the shared text again, unless it holds something else by then.
    #[tokio::test]
    async fn a_restart_does_not_lose_the_shared_text() {
        let restarted = async || {
            let shared = Shared::new("here", "old");
            shared.set(true, true).await;
            shared.set(true, false).await;
            shared.target.empty();
            shared
        };
        let shared = restarted().await;
        shared.set(true, true).await;
        shared.assert("here", "here");

        for (held, text) in [("a text", "theirs"), ("a picture", "")] {
            let shared = restarted().await;
            shared.target.copy(text);
            shared.set(true, true).await;
            assert_that!(shared.target.get(), some(eq(text)), "{held}");
        }

        // The viewer loses the focus before the target has answered, and a picture is copied there.
        let shared = restarted().await;
        shared.begin_to_set(true, true).await;
        shared.set(false, true).await;
        shared.assert("here", "");
        shared.target.copy("");
        shared.set(true, true).await;
        shared.assert("here", "");
    }

    /// A clipboard that is emptied while the session goes on stays empty.
    #[tokio::test]
    async fn an_emptied_clipboard_stays_empty() {
        let shared = Shared::new("here", "old");
        shared.set(true, true).await;
        // The first use after a reconnect finds the text there.
        shared.set(true, false).await;
        shared.set(true, true).await;
        shared.target.empty();
        shared.set(false, true).await;
        shared.set(true, true).await;
        shared.assert("here", "");
    }

    /// What could not be read when the focus left comes back the next time.
    #[tokio::test]
    async fn an_unreadable_text_comes_back_later() {
        let shared = Shared::new("here", "old");
        shared.set(true, true).await;
        *shared.target.text.lock() = None;
        shared.set(false, true).await;
        shared.target.copy("copied");
        shared.set(true, true).await;
        shared.set(false, true).await;
        shared.assert("copied", "copied");
    }
}
