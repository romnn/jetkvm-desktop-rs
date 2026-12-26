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

/// What a clipboard says it holds.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Content {
    /// Nothing at all, so that nothing is lost when a text takes its place.
    Nothing,
    /// This text, or something it gives none of, such as a picture or a password, when that is
    /// empty.
    Text(String),
}

impl Content {
    fn into_text(self) -> String {
        match self {
            Self::Nothing => String::new(),
            Self::Text(text) => text,
        }
    }
}

/// One side's clipboard.
trait Clipboard {
    /// Returns what it holds, or `None` when it cannot be read.
    async fn read(&mut self) -> Option<Content>;

    /// Puts `text` on it, and returns whether it took it.
    async fn put(&mut self, text: &str) -> bool;
}

impl Clipboard for arboard::Clipboard {
    fn read(&mut self) -> impl Future<Output = Option<Content>> {
        ready(block_in_place(|| self.get_text()).ok().map(Content::Text))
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
    async fn read(&mut self) -> Option<Content> {
        if !self.allows.read {
            return None;
        }
        let content = guest::clipboard_get(&self.session)
            .await
            .inspect_err(|err| tracing::warn!(%err, "reading the target's clipboard failed"))
            .ok()?;
        if content.nothing {
            return Some(Content::Nothing);
        }
        match content.status {
            ClipboardStatus::Ok | ClipboardStatus::Empty | ClipboardStatus::Denied => {
                Some(Content::Text(content.text))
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
}

impl Exchange {
    /// Sends the local clipboard to the target as the viewer comes into use, unless it is the
    /// shared one or `moot` tells of a newer change by the time it is read.
    ///
    /// A target that holds nothing gets the shared one again, which it lost, as in a restart.
    async fn begin(
        &mut self,
        local: &mut impl Clipboard,
        target: &mut impl Clipboard,
        moot: impl Fn() -> bool,
    ) {
        let text = local.read().await.map(Content::into_text);
        let text = text.filter(|text| !text.is_empty());
        if moot() {
            return;
        }
        if let Some(new) = text.as_ref().filter(|text| **text != self.shared)
            && self.send(new, target).await
        {
            return;
        }
        let Some(held) = target.read().await else {
            return;
        };
        if held == Content::Nothing
            && let Some(text) = &text
            && self.send(text, target).await
        {
            return;
        }
        self.before.get_or_insert(held.into_text());
    }

    /// Puts `text` on the target, and returns whether it took it.
    ///
    /// Once sent, the target may take the text, so even a newer change waits for the answer.
    /// Without it, the text would later pass for the target's own and replace what was copied
    /// here meanwhile.
    async fn send(&mut self, text: &str, target: &mut impl Clipboard) -> bool {
        let sent = target.put(text).await;
        if sent {
            self.before = Some(text.into());
            self.shared = text.into();
        }
        sent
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
        let Some(text) = target.read().await.map(Content::into_text) else {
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
    use jetkvm_desktop_client::session::{Cipher, SessionOptions, VideoCodecs};
    use jetkvm_desktop_device::{Device, DeviceOptions, Event};
    use parking_lot::Mutex;
    use serde_json::json;
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
    use tokio::task::JoinSet;

    /// A clipboard with a text, which is empty while it holds something else, or `None` while it
    /// cannot be read.
    #[derive(Clone)]
    struct Text(Arc<Mutex<Option<String>>>);

    impl Text {
        fn new(text: &str) -> Self {
            Self(Arc::new(Mutex::new(Some(text.into()))))
        }

        fn copy(&self, text: &str) {
            *self.0.lock() = Some(text.into());
        }

        fn get(&self) -> Option<String> {
            self.0.lock().clone()
        }
    }

    impl Clipboard for Text {
        fn read(&mut self) -> impl Future<Output = Option<Content>> {
            ready(self.get().map(Content::Text))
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
            self.usage.send_replace(Usage {
                focused,
                target: connected.then(|| self.target.clone()),
            });
            // The exchange runs to its end meanwhile, as nothing in it waits.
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

    /// What could not be read when the focus left comes back the next time.
    #[tokio::test]
    async fn an_unreadable_text_comes_back_later() {
        let shared = Shared::new("here", "old");
        shared.set(true, true).await;
        *shared.target.0.lock() = None;
        shared.set(false, true).await;
        shared.target.copy("copied");
        shared.set(true, true).await;
        shared.set(false, true).await;
        shared.assert("copied", "copied");
    }

    /// How long a step of a test with a session may take before it counts as failed.
    const STEP_LIMIT: Duration = Duration::from_secs(10);

    /// What is on the clipboard of a [`Computer`].
    #[derive(Debug, Clone, PartialEq)]
    enum Held {
        Nothing,
        Picture,
        Text(String),
    }

    /// Who answers for a [`Computer`].
    #[derive(Debug, Clone, Copy)]
    enum Through {
        OsServices,
        JetKvm,
    }

    /// A stand-in for a computer that is connected to, until it is dropped.
    struct Computer {
        clipboard: TargetClipboard,
        held: Arc<Mutex<Held>>,
        /// The calls it has answered.
        calls: UnboundedReceiver<String>,
        #[expect(
            dead_code,
            reason = "held, never read: dropping the set ends the stand-in"
        )]
        playing: JoinSet<()>,
    }

    impl Computer {
        async fn start(through: Through, held: Held) -> googletest::Result<Self> {
            let mut device = Device::start(DeviceOptions::default()).await?;
            let options = SessionOptions {
                address: device.address().to_string().parse()?,
                codecs: VideoCodecs {
                    h265: true,
                    h264: true,
                },
                video_from_computer: true,
                cipher: Cipher::default(),
                login: None,
                statistics: false,
                tap: None,
                silence_limit: None,
            };
            let (video, _) = std::sync::mpsc::sync_channel(1);
            let (session, _) = Session::connect(options, video, None).await?;
            let mut viewer = device.accept().await.or_fail()?;
            let held = Arc::new(Mutex::new(held));
            let (answered, calls) = unbounded_channel();
            let mut playing = JoinSet::new();
            playing.spawn({
                let held = Arc::clone(&held);
                async move {
                    // It lives as long as this task.
                    let _device = device;
                    while let Some(event) = viewer.next().await {
                        let Event::Call(call) = event else { continue };
                        let answer = match (call.method(), &mut *held.lock()) {
                            ("guestClipboardSet", held) => {
                                let text = call.params()["text"].as_str().unwrap_or_default();
                                *held = Held::Text(text.into());
                                json!({"status": "ok"})
                            }
                            (_, Held::Text(text)) => json!({"status": "ok", "text": text}),
                            (_, held) => match through {
                                Through::OsServices => {
                                    json!({"status": "empty", "nothing": *held == Held::Nothing})
                                }
                                Through::JetKvm => json!({"status": "empty"}),
                            },
                        };
                        let method = call.method().to_owned();
                        call.succeed(&answer);
                        if answered.send(method).is_err() {
                            return;
                        }
                    }
                }
            });
            let allows = GuestClipboard {
                read: true,
                write: true,
            };
            Ok(Self {
                clipboard: TargetClipboard { session, allows },
                held,
                calls,
                playing,
            })
        }

        /// Waits until it was asked for its clipboard.
        async fn asked(&mut self) -> googletest::Result<()> {
            self.answered("guestClipboardGet").await
        }

        /// Waits until it was given a text.
        async fn given(&mut self) -> googletest::Result<()> {
            self.answered("guestClipboardSet").await
        }

        async fn answered(&mut self, method: &str) -> googletest::Result<()> {
            loop {
                let call = tokio::time::timeout(STEP_LIMIT, self.calls.recv()).await?;
                if call.or_fail()? == method {
                    return Ok(());
                }
            }
        }

        fn held(&self) -> Held {
            self.held.lock().clone()
        }
    }

    /// The viewer, which shares `local`, with a [`Computer`] or without one.
    struct Viewer {
        local: Text,
        usage: watch::Sender<Usage<TargetClipboard>>,
    }

    impl Viewer {
        fn new(local: &str) -> Self {
            let local = Text::new(local);
            let usage = watch::Sender::new(Usage {
                focused: false,
                target: None,
            });
            tokio::spawn(share_clipboard(local.clone(), usage.subscribe()));
            Self { local, usage }
        }

        fn set(&self, focused: bool, computer: Option<&Computer>) {
            self.usage.send_replace(Usage {
                focused,
                target: computer.map(|computer| computer.clipboard.clone()),
            });
        }
    }

    /// The local text reaches the computer as the viewer gets the focus, and what was copied there
    /// comes back as it loses it.
    #[gtest]
    #[tokio::test]
    async fn the_clipboard_follows_the_focus() -> googletest::Result<()> {
        let viewer = Viewer::new("here");
        let mut computer = Computer::start(Through::OsServices, Held::Nothing).await?;
        viewer.set(true, Some(&computer));
        computer.given().await?;
        assert_that!(computer.held(), eq(&Held::Text("here".into())));

        *computer.held.lock() = Held::Text("there".into());
        viewer.set(false, Some(&computer));
        let came_back = async {
            while viewer.local.get().as_deref() != Some("there") {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        };
        tokio::time::timeout(STEP_LIMIT, came_back).await?;
        Ok(())
    }

    /// A computer that restarted gets the text again that both shared before, unless something was
    /// copied there since, or a JetKVM leaves open whether there was.
    #[gtest]
    #[tokio::test]
    async fn a_restart_does_not_lose_the_shared_text() -> googletest::Result<()> {
        use Through::{JetKvm, OsServices};
        let here = Held::Text("here".into());
        let theirs = Held::Text("theirs".into());
        for (through, held, after) in [
            (OsServices, Held::Nothing, &here),
            (OsServices, Held::Picture, &Held::Picture),
            (OsServices, theirs.clone(), &theirs),
            (JetKvm, Held::Nothing, &Held::Nothing),
        ] {
            let viewer = Viewer::new("here");
            let mut computer = Computer::start(through, Held::Nothing).await?;
            viewer.set(true, Some(&computer));
            computer.given().await?;

            // The computer restarts while the viewer keeps the focus.
            viewer.set(true, None);
            let case = format!("{through:?} {held:?}");
            let mut computer = Computer::start(through, held).await?;
            viewer.set(true, Some(&computer));
            computer.asked().await?;
            // What the exchange still does comes before what the next one asks.
            viewer.set(false, Some(&computer));
            computer.asked().await?;
            expect_that!(computer.held(), eq(after), "{case}");
            expect_that!(viewer.local.get(), some(eq("here")), "{case}");
        }
        Ok(())
    }
}
