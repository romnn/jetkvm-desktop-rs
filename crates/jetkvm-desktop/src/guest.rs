//! The target's OS Services in the windows: a shared clipboard, dropped files, and what is wrong.
//!
//! The clipboard is shared the way virtual machine tools share it: the local clipboard
//! goes to the target while the window has the focus, and what was copied on the target
//! meanwhile comes back when the window loses it, so each side pastes with its own shortcut.

use std::future::ready;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use color_eyre::eyre;
use jetkvm_desktop_client::guest::{self, ClipboardStatus, Progress, VideoRate};
use jetkvm_desktop_client::session::{CallError, Session};
use jetkvm_desktop_client::state::{GuestClipboard, GuestInput, VideoState};
use tokio::sync::{Semaphore, watch};
use tokio::task::block_in_place;
use winit::event_loop::EventLoopProxy;

use crate::UserEvent;
use crate::clipboard::{Held, Reader};
use crate::notices::Message;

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

    /// Returns what keeps OS Services from doing anything, or `None` while it is connected.
    pub fn problem(&self) -> Option<String> {
        match self {
            Self::Off => Some("OS Services is off in the device's settings".into()),
            Self::AwaitingApproval { fingerprint } => Some(format!(
                "OS Services waits for approval on the target, for the device with the \
                 fingerprint {fingerprint}"
            )),
            Self::NotConnected => Some("OS Services is not connected to the device".into()),
            Self::Connected => None,
        }
    }
}

/// Checks that the target takes files as of `state`; returns why not otherwise.
fn takes_files(state: &VideoState) -> Result<(), String> {
    if state.guest_file.is_some_and(|file| file.receive) {
        return Ok(());
    }
    if *state == VideoState::default() {
        return Err("the target has not said yet whether it takes files".into());
    }
    let problem = Services::of(state).problem();
    Err(problem.unwrap_or_else(|| "OS Services on the target takes no files".into()))
}

/// Files that are dropped together, for the target `T` that took them as they were dropped.
///
/// The user can answer a question or lose the connection before all of them are known, which changes
/// nothing for them.
#[derive(Debug)]
pub struct FileDrop<T> {
    pub to: Result<T, Refusal>,
    pub paths: Vec<PathBuf>,
}

/// Why no files are taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub reason: String,
    /// What the viewer says.
    pub message: Message,
}

impl<T: Clone> FileDrop<T> {
    /// Begins a drop on the viewer, while it has this `target` with this `state` or `is_asking` the
    /// user something.
    pub fn new(target: Option<&T>, state: &VideoState, is_asking: bool) -> Self {
        let refuse = |reason: &str, message| Refusal {
            reason: reason.into(),
            message,
        };
        let to = match target {
            _ if is_asking => Err(refuse(
                "the viewer was waiting for your answer",
                Message::FILE_FAILED,
            )),
            None => Err(refuse("there is no connection", Message::FILE_FAILED)),
            Some(target) => match takes_files(state) {
                Ok(()) => Ok(target.clone()),
                Err(reason) => Err(refuse(&reason, Message::FILE_NOT_SENT)),
            },
        };
        Self {
            to,
            paths: Vec::new(),
        }
    }
}

/// Something that does not work for a while.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// What the side window says for as long as it lasts, with what helps.
    pub reason: &'static str,
    /// What the viewer says when it begins.
    pub message: Message,
}

/// Returns what is wrong with the `input` that OS Services takes, if anything is.
pub fn input_problem(input: GuestInput) -> Option<Problem> {
    match input {
        GuestInput {
            keyboard: true,
            mouse: true,
            ..
        } => None,
        GuestInput { keyboard: true, .. } => Some(Problem {
            reason: "The mouse does not work on this display. On Linux, OS Services cannot move it \
                     on one that is rotated.",
            message: Message::NO_MOUSE,
        }),
        GuestInput {
            keyboard: false, ..
        } => Some(Problem {
            reason: "The target takes no keyboard or mouse yet. On Linux, run OS Services there \
                     with sudo and --install-linux-input-access, then restart the target. On a \
                     Mac, allow it under Privacy & Security: System & App Protection Override, \
                     which is Device Control and Data Access before macOS 27.3 and Accessibility \
                     before macOS 27.",
            message: Message::NO_INPUT,
        }),
    }
}

/// Why a text that was copied here does not reach the target.
const TOO_LONG_HERE: Problem = Problem {
    reason: "The text copied on this computer is too long to share, so the target keeps its own. \
             About 64 KB fit.",
    message: Message::TEXT_TOO_LONG,
};
/// Why a password that was copied here does not reach the target.
const PASSWORD_HERE: Problem = Problem {
    reason: "The text copied on this computer may be a password, so the target keeps its own. To \
             share passwords too, set share-clipboard-passwords in your settings file.",
    message: Message::PASSWORD,
};
/// Why a text that was copied on the target does not come back.
pub const TOO_LONG_THERE: Problem = Problem {
    reason: "The text copied on the target is too long to share, so this computer keeps its own. \
             About 64 KB fit.",
    message: Message::TEXT_TOO_LONG,
};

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
#[derive(Clone, PartialEq)]
struct Usage<T> {
    focused: bool,
    /// How often the viewer got the focus so far, which tells one use from the next even where the
    /// change between them goes unseen.
    uses: u64,
    target: Option<T>,
    /// While the viewer asks something, neither side gets anything.
    paused: bool,
    /// How many questions the viewer has closed so far, which tells of one also where it goes unseen.
    questions: u64,
}

impl<T: PartialEq> Usage<T> {
    fn channel() -> watch::Sender<Self> {
        watch::Sender::new(Self {
            focused: false,
            uses: 0,
            target: None,
            paused: false,
            questions: 0,
        })
    }

    /// Tells `usage` how things stand, if it differs from the last time.
    fn update(usage: &watch::Sender<Self>, focused: bool, target: Option<T>, paused: bool) {
        usage.send_if_modified(|usage| {
            let now = (focused, &target, paused);
            let changed = (usage.focused, &usage.target, usage.paused) != now;
            usage.uses += u64::from(focused && !usage.focused);
            usage.questions += u64::from(usage.paused && !paused);
            usage.focused = focused;
            usage.target = target;
            usage.paused = paused;
            changed
        });
    }
}

impl ClipboardSync {
    /// Starts sharing, of the texts that a password manager marked as secret too if `passwords`.
    pub fn new(
        runtime: &tokio::runtime::Handle,
        proxy: EventLoopProxy<UserEvent>,
        passwords: bool,
    ) -> Self {
        let usage = Usage::channel();
        match LocalClipboard::open(passwords) {
            Ok(local) => {
                let tell = move |problem| {
                    if proxy.send_event(UserEvent::Clipboard(problem)).is_err() {
                        tracing::debug!("a clipboard exchange after the window closed");
                    }
                };
                runtime.spawn(share_clipboard(local, usage.subscribe(), tell));
            }
            Err(err) => tracing::warn!("no local clipboard; sharing is off: {err:#}"),
        }
        Self { usage }
    }

    /// Keeps what the clipboard holds now from every target, until the user copies something else.
    pub fn withhold(&self) {
        self.usage.send_modify(|usage| usage.questions += 1);
    }

    /// Takes how things stand, which exchanges the clipboards when it differs from the last time, unless
    /// that is `paused`.
    pub fn update(
        &self,
        focused: bool,
        session: Option<&Session>,
        allows: Option<GuestClipboard>,
        paused: bool,
    ) {
        let target = session
            .zip(allows)
            .map(|(session, allows)| TargetClipboard {
                session: session.clone(),
                allows,
            });
        Usage::update(&self.usage, focused, target, paused);
    }
}

/// Exchanges the clipboards as `usage` changes, and tells `tell` why a text was not shared, until one
/// is again.
async fn share_clipboard<T: Clipboard + Clone + PartialEq>(
    mut local: impl Clipboard,
    mut usage: watch::Receiver<Usage<T>>,
    tell: impl Fn(Option<Problem>),
) {
    let mut exchange = Exchange::new();
    let mut was_focused = false;
    while usage.changed().await.is_ok() {
        let Usage {
            focused,
            uses,
            target,
            paused,
            questions,
        } = usage.borrow_and_update().clone();
        // A target that comes back only later must not replace what was copied here since.
        let left = was_focused && !focused;
        was_focused = focused;
        let target = target.filter(|_| !paused);
        let begins = focused && target.is_some();
        // One look tells both what a question leaves here and what to share.
        let held = if begins || questions != exchange.questions {
            local.read().await
        } else {
            None
        };
        exchange.withhold(held.as_ref(), questions);
        let Some(mut target) = target else {
            continue;
        };
        let told = exchange.problem.clone();
        if focused {
            let moot = || usage.has_changed().unwrap_or(true);
            exchange.begin(uses, held, &mut target, moot).await;
        } else if left {
            let mut newer = usage.clone();
            tokio::select! {
                biased;
                _ = newer.changed() => {}
                () = exchange.end(uses, &mut local, &mut target) => {}
            }
        }
        if exchange.problem != told {
            tell(exchange.problem.clone());
        }
    }
}

/// What became of a text for a clipboard.
enum Put {
    Taken,
    TooLong,
    Failed,
}

/// One side's clipboard.
trait Clipboard {
    /// Returns what it holds, or `None` when it cannot be read.
    async fn read(&mut self) -> Option<Held>;

    async fn put(&mut self, text: &str) -> Put;
}

/// This computer's clipboard.
struct LocalClipboard {
    reader: Reader,
    writer: arboard::Clipboard,
    /// Whether it gives away the texts that a password manager marked as secret.
    passwords: bool,
}

impl LocalClipboard {
    fn open(passwords: bool) -> eyre::Result<Self> {
        Ok(Self {
            reader: Reader::open()?,
            writer: arboard::Clipboard::new()?,
            passwords,
        })
    }
}

impl Clipboard for LocalClipboard {
    async fn read(&mut self) -> Option<Held> {
        match self.reader.read(self.passwords).await {
            Ok(held) => Some(held),
            Err(err) => {
                tracing::warn!("reading the local clipboard failed: {err:#}");
                (!self.passwords).then_some(Held::Unknown)
            }
        }
    }

    fn put(&mut self, text: &str) -> impl Future<Output = Put> {
        let set = block_in_place(|| self.writer.set_text(text));
        ready(match set {
            Ok(()) => Put::Taken,
            Err(err) => {
                tracing::warn!(%err, "setting the local clipboard failed");
                Put::Failed
            }
        })
    }
}

/// The target's clipboard, as far as it `allows` its use.
#[derive(Clone, PartialEq)]
struct TargetClipboard {
    session: Session,
    allows: GuestClipboard,
}

impl Clipboard for TargetClipboard {
    async fn read(&mut self) -> Option<Held> {
        if !self.allows.read {
            return None;
        }
        let content = guest::clipboard_get(&self.session)
            .await
            .inspect_err(|err| tracing::warn!(%err, "reading the target's clipboard failed"))
            .ok()?;
        match content.status {
            ClipboardStatus::Empty if content.holds_nothing() => Some(Held::Nothing),
            ClipboardStatus::Ok if content.truncated => Some(Held::TooLong),
            ClipboardStatus::Ok | ClipboardStatus::Empty | ClipboardStatus::Denied => {
                Some(Held::Text(content.text))
            }
            status => {
                tracing::debug!(?status, "no clipboard text");
                None
            }
        }
    }

    async fn put(&mut self, text: &str) -> Put {
        if !self.allows.write {
            return Put::Failed;
        }
        match guest::clipboard_set(&self.session, text).await {
            Ok(ClipboardStatus::Ok) => {
                tracing::debug!("clipboard sent to the target");
                return Put::Taken;
            }
            Err(CallError::TooLarge { .. }) => return Put::TooLong,
            Ok(status) => tracing::info!(?status, "the target did not take the clipboard"),
            Err(err) => tracing::warn!(%err, "sending the clipboard failed"),
        }
        Put::Failed
    }
}

/// What the exchanges so far left on the two clipboards.
struct Exchange<T> {
    /// The text that one side took from the other last, so an unchanged clipboard is not sent
    /// again.
    shared: String,
    /// What the target held as the viewer came into use, until what was copied there since has
    /// come back.
    before: Option<String>,
    /// The use of the viewer in which the local clipboard was read last.
    ///
    /// Until it is in a new one, it may hold something newer than what was copied on the target.
    looked: u64,
    /// The target of the last use, from which one with a new session differs.
    last: Option<T>,
    /// Why the last text that was copied is not on both, if it is not.
    problem: Option<Problem>,
    /// How many questions had closed as the local clipboard was last read.
    questions: u64,
    /// The text that it held after the last of them, for as long as it does.
    withheld: Option<String>,
}

impl<T: Clipboard + Clone + PartialEq> Exchange<T> {
    fn new() -> Self {
        Self {
            shared: String::new(),
            before: None,
            looked: 0,
            last: None,
            problem: None,
            questions: 0,
            withheld: None,
        }
    }

    /// Keeps what the local clipboard `held` here if one of so many `questions` has closed since the last
    /// look, as the user may have copied a code or a password for it, whatever else is in the text.
    ///
    /// Where it could not be read, the next look decides that.
    fn withhold(&mut self, held: Option<&Held>, questions: u64) {
        let text = match held {
            None | Some(Held::Unknown) => return,
            Some(held) => held.text(),
        };
        if std::mem::replace(&mut self.questions, questions) != questions {
            self.withheld = text.map(str::to_owned);
        } else if self.withheld.as_deref() != text {
            self.withheld = None;
        }
    }

    /// Sends what the local clipboard `held` to the target as the viewer comes into use, unless it is the
    /// shared one or `moot` tells of a newer change since it was read.
    ///
    /// A target that restarted has lost the shared one, so it goes there again.
    /// Only with a new session can the target have restarted, so the first use of each asks for
    /// that, once: a clipboard that is emptied later stays empty.
    async fn begin(
        &mut self,
        uses: u64,
        held: Option<Held>,
        target: &mut T,
        moot: impl Fn() -> bool,
    ) {
        if moot() {
            return;
        }
        let new_use = std::mem::replace(&mut self.looked, uses) != uses;
        let new_session = self.last.replace(target.clone()).as_ref() != Some(&*target);
        let mut may_be_lost = false;
        let stays = match held {
            None | Some(Held::Nothing) => false,
            Some(Held::Text(text)) if text.is_empty() => false,
            // It may be one that both sides have already.
            Some(Held::Text(text)) if self.withheld.is_some() => text != self.shared,
            Some(Held::Text(text)) if text == self.shared => {
                may_be_lost = new_session;
                false
            }
            Some(Held::Text(text)) => {
                if self.send(&text, target).await {
                    return;
                }
                true
            }
            Some(Held::TooLong) => {
                self.problem = Some(TOO_LONG_HERE);
                true
            }
            Some(Held::Withheld | Held::Unknown) => {
                self.problem = Some(PASSWORD_HERE);
                true
            }
        };
        // Nothing that was copied on the target before may replace what stays only here.
        if stays && new_use {
            self.before = None;
        }
        if !may_be_lost && self.before.is_some() {
            return;
        }
        let held = match target.read().await {
            None => return,
            Some(Held::Nothing) if may_be_lost && !moot() => {
                if self.send(&self.shared.clone(), target).await {
                    return;
                }
                String::new()
            }
            Some(Held::Text(text)) => text,
            Some(Held::Nothing | Held::TooLong | Held::Withheld | Held::Unknown) => String::new(),
        };
        self.before.get_or_insert(held);
    }

    /// Puts `text` on the target, and returns whether it took it.
    ///
    /// Once sent, the target may take the text, so even a newer change waits for the answer.
    /// Without it, the text would later pass for the target's own and replace what was copied
    /// here meanwhile.
    async fn send(&mut self, text: &str, target: &mut T) -> bool {
        match target.put(text).await {
            Put::Taken => {
                self.before = Some(text.into());
                self.shared = text.into();
                self.problem = None;
                return true;
            }
            Put::TooLong => self.problem = Some(TOO_LONG_HERE),
            Put::Failed => {}
        }
        false
    }

    /// Brings back what was copied on the target since the viewer came into use, as the focus
    /// leaves it.
    ///
    /// What cannot be read or put here now comes back the next time, and what is too long never does.
    async fn end(&mut self, uses: u64, local: &mut impl Clipboard, target: &mut T) {
        // Without knowing what was there before, nothing tells whether the text is new.
        let Some(before) = self.before.as_ref().filter(|_| self.looked == uses) else {
            return;
        };
        match target.read().await {
            None => return,
            // Of one that is too long, nothing tells whether it is new.
            Some(Held::TooLong) => self.problem = Some(TOO_LONG_THERE),
            Some(Held::Text(text)) if !text.is_empty() && text != *before => {
                let Put::Taken = local.put(&text).await else {
                    return;
                };
                self.shared = text;
                self.problem = None;
            }
            Some(Held::Nothing | Held::Text(_) | Held::Withheld | Held::Unknown) => {}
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

/// A file on its way to the target, as the side window shows it.
#[derive(Debug, Clone)]
pub struct Transfer {
    pub id: u64,
    pub name: String,
    pub progress: Progress,
    /// `None` while running; then where the target saved it, or why it failed.
    pub outcome: Option<Result<String, String>>,
}

/// Progress of one transfer, sent from its task to the window.
#[derive(Debug)]
pub struct TransferUpdate {
    pub id: u64,
    pub progress: Progress,
    pub outcome: Option<Result<String, String>>,
}

impl Transfer {
    /// Returns one of the file at `path` that ended for this `reason` before it began.
    pub fn refused(id: u64, path: &Path, reason: String) -> Self {
        Self {
            id,
            name: file_name(path),
            progress: Progress::default(),
            outcome: Some(Err(reason)),
        }
    }
}

/// Takes in how far one of `transfers` is, and returns what became of them all once that ends the
/// last one.
pub fn update(transfers: &mut [Transfer], update: TransferUpdate) -> Option<Message> {
    let transfer = transfers.iter_mut().find(|file| file.id == update.id)?;
    transfer.progress = update.progress;
    transfer.outcome = update.outcome;
    outcome(transfers)
}

/// Returns what became of `transfers`, once none of them is on its way.
fn outcome(transfers: &[Transfer]) -> Option<Message> {
    let mut failed = 0;
    for transfer in transfers {
        if transfer.outcome.as_ref()?.is_err() {
            failed += 1;
        }
    }
    Some(match (failed, transfers.len()) {
        (0, _) => Message::SENT,
        (1, 1) => Message::FILE_FAILED,
        (failed, all) if failed == all => Message::FILES_FAILED,
        _ => Message::SOME_FAILED,
    })
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// Starts copying the file at `path` to the target and returns its entry for the side window.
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
    let name = file_name(&path);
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
            let send = |progress, outcome| {
                let update = TransferUpdate {
                    id,
                    progress,
                    outcome,
                };
                if proxy.send_event(UserEvent::Transfer(update)).is_err() {
                    tracing::debug!("transfer progress after the window closed");
                }
            };
            let mut reported = Instant::now();
            let mut last = Progress::default();
            let result = guest::drop_file(&session, &path, |progress| {
                last = progress;
                if reported.elapsed() >= PROGRESS_INTERVAL {
                    reported = Instant::now();
                    send(progress, None);
                }
            })
            .await;
            let outcome = match result {
                Ok(outcome) if outcome.status == "ok" => Ok(outcome
                    .path
                    .unwrap_or_else(|| "the Downloads folder".into())),
                Ok(outcome) => Err(outcome.status),
                Err(err) => Err(err.to_string()),
            };
            send(last, Some(outcome));
        }
    });
    Transfer {
        id,
        name,
        progress: Progress::default(),
        outcome: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use jetkvm_desktop_client::state::{GuestFile, OsServices};
    use parking_lot::Mutex;
    use std::cell::Cell;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// A clipboard with a text, which is empty while it holds something else, or `None` while it
    /// cannot be read.
    #[derive(Clone)]
    struct Text {
        content: Arc<Mutex<Option<String>>>,
        /// Whether it says that it holds nothing.
        nothing: Arc<AtomicBool>,
        /// Whether the text is a password that it keeps to itself.
        secret: Arc<AtomicBool>,
        /// Whether it says that what cannot be read may be a password.
        wary: Arc<AtomicBool>,
        /// The longest text that gets there and back.
        limit: usize,
        /// Held while it takes its time to answer that it took a text.
        slow: Arc<tokio::sync::Mutex<()>>,
        /// The number of its session.
        session: u32,
    }

    impl PartialEq for Text {
        fn eq(&self, other: &Self) -> bool {
            self.session == other.session
        }
    }

    impl Text {
        fn new(text: &str) -> Self {
            Self {
                content: Arc::new(Mutex::new(Some(text.into()))),
                nothing: Arc::default(),
                secret: Arc::default(),
                wary: Arc::default(),
                limit: usize::MAX,
                slow: Arc::default(),
                session: 0,
            }
        }

        fn copy(&self, text: &str) {
            *self.content.lock() = Some(text.into());
            self.nothing.store(false, Ordering::Relaxed);
            self.secret.store(false, Ordering::Relaxed);
        }

        fn copy_password(&self, text: &str) {
            self.copy(text);
            self.secret.store(true, Ordering::Relaxed);
        }

        fn empty(&self) {
            self.copy("");
            self.nothing.store(true, Ordering::Relaxed);
        }

        fn get(&self) -> Option<String> {
            self.content.lock().clone()
        }
    }

    impl Clipboard for Text {
        fn read(&mut self) -> impl Future<Output = Option<Held>> {
            let unread = || self.wary.load(Ordering::Relaxed).then_some(Held::Unknown);
            let held = self.get().map(|text| {
                if self.secret.load(Ordering::Relaxed) {
                    Held::Withheld
                } else if self.nothing.load(Ordering::Relaxed) {
                    Held::Nothing
                } else if text.len() > self.limit {
                    Held::TooLong
                } else {
                    Held::Text(text)
                }
            });
            ready(held.or_else(unread))
        }

        async fn put(&mut self, text: &str) -> Put {
            if text.len() > self.limit {
                return Put::TooLong;
            }
            self.copy(text);
            let _answered = self.slow.lock().await;
            Put::Taken
        }
    }

    /// Both clipboards, and the viewer that shares them.
    struct Shared {
        local: Text,
        target: Text,
        usage: watch::Sender<Usage<Text>>,
        /// What the user was told last.
        problem: Arc<Mutex<Option<Problem>>>,
    }

    impl Shared {
        /// Starts sharing without a session, and with the viewer not in use.
        fn new(local: &str, target: &str) -> Self {
            let (local, target) = (Text::new(local), Text::new(target));
            let usage = Usage::channel();
            let problem = Arc::<Mutex<_>>::default();
            let told = Arc::clone(&problem);
            let tell = move |problem| *told.lock() = problem;
            tokio::spawn(share_clipboard(local.clone(), usage.subscribe(), tell));
            Self {
                local,
                target,
                usage,
                problem,
            }
        }

        /// Gives the viewer the focus or takes it, with a session or without one.
        async fn set(&self, focused: bool, connected: bool) {
            self.ask(focused, connected, false).await;
        }

        /// The same, while the viewer asks something if `paused`.
        async fn ask(&self, focused: bool, connected: bool, paused: bool) {
            let target = connected.then(|| self.target.clone());
            Usage::update(&self.usage, focused, target, paused);
            // The exchange runs to its end meanwhile, as nothing in it waits.
            tokio::task::yield_now().await;
        }

        fn assert(&self, local: &str, target: &str) {
            assert_that!(self.local.get(), some(eq(local)));
            assert_that!(self.target.get(), some(eq(target)));
        }
    }

    /// Files that are dropped together get one word at their end, which tells whether all, some or none
    /// of them arrived, and none about how far each is.
    #[gtest]
    fn files_that_are_dropped_together_end_as_one() {
        let saved = || Ok("/home/max/Downloads/report.pdf".to_owned());
        let failed = || Err("the disk is full".to_owned());
        for (outcomes, word) in [
            (vec![saved(), saved(), saved()], Message::SENT),
            (vec![failed(), saved(), saved()], Message::SOME_FAILED),
            (vec![failed(), failed()], Message::FILES_FAILED),
            (vec![failed()], Message::FILE_FAILED),
        ] {
            let transfer = |id| Transfer {
                id,
                name: "report.pdf".into(),
                progress: Progress::default(),
                outcome: None,
            };
            let mut transfers: Vec<_> = (0..).map(transfer).take(outcomes.len()).collect();
            let mut said = Vec::new();
            for (id, outcome) in (0..).zip(outcomes) {
                for outcome in [None, Some(outcome)] {
                    let progress = Progress::default();
                    let update = TransferUpdate {
                        id,
                        progress,
                        outcome,
                    };
                    said.push(super::update(&mut transfers, update));
                }
            }
            let last = said.pop().flatten();
            expect_that!(last, some(eq(&word)));
            expect_that!(said, each(none()), "{word:?}");
        }
    }

    /// Files that are dropped while a question stands are refused, which is settled as they are dropped.
    #[gtest]
    fn files_are_refused_while_a_question_stands() {
        let takes = VideoState {
            guest_file: Some(GuestFile { receive: true }),
            ..VideoState::default()
        };
        let drop = |is_asking| FileDrop::new(Some(&"target"), &takes, is_asking).to;
        let refusal = drop(true).map_err(|refusal| refusal.message);
        expect_that!(refusal, err(eq(&Message::FILE_FAILED)));
        expect_that!(drop(false), ok(eq(&"target")));
    }

    /// Files go to a target that says so, and every other one has a reason for the user.
    #[gtest]
    fn a_target_that_takes_no_files_has_a_reason() {
        let services = |connected| OsServices {
            enabled: true,
            connected,
            ..OsServices::default()
        };
        let direct = |receive| VideoState {
            source: "guest".into(),
            guest_file: Some(GuestFile { receive }),
            ..VideoState::default()
        };
        let jetkvm = |os_services| VideoState {
            os_services: Some(os_services),
            ..VideoState::default()
        };
        for (state, reason) in [
            (
                VideoState::default(),
                Some("the target has not said yet whether it takes files"),
            ),
            (direct(true), None),
            (
                direct(false),
                Some("OS Services on the target takes no files"),
            ),
            (
                jetkvm(OsServices::default()),
                Some("OS Services is off in the device's settings"),
            ),
            (
                jetkvm(services(false)),
                Some("OS Services is not connected to the device"),
            ),
            (
                jetkvm(services(true)),
                Some("OS Services on the target takes no files"),
            ),
        ] {
            expect_that!(
                takes_files(&state).err().as_deref(),
                eq(reason),
                "{state:?}"
            );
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

    /// A text that is too long stays where it was copied, on either side, and the user is told why until
    /// one is shared again.
    #[tokio::test]
    async fn a_text_that_is_too_long_stays_where_it_is() {
        let mut shared = Shared::new("", "a long one there");
        shared.target.limit = 8;
        shared.set(true, true).await;
        assert_that!(*shared.problem.lock(), none());
        // It begins like the one before.
        shared.target.copy("a long one again");
        shared.set(false, true).await;
        shared.assert("", "a long one again");
        assert_that!(*shared.problem.lock(), some(eq(&TOO_LONG_THERE)));

        shared.local.copy("a long one here");
        shared.set(true, true).await;
        shared.assert("a long one here", "a long one again");
        assert_that!(*shared.problem.lock(), some(eq(&TOO_LONG_HERE)));

        shared.set(false, true).await;
        shared.local.copy("short");
        shared.set(true, true).await;
        shared.assert("short", "short");
        assert_that!(*shared.problem.lock(), none());
    }

    /// A password stays here, and the user is told why until a text is shared again.
    ///
    /// What the target held before does not replace it, and what is copied there later does.
    #[tokio::test]
    async fn a_password_stays_here() {
        let shared = Shared::new("", "old");
        shared.local.copy_password("password");
        shared.set(true, true).await;
        shared.set(false, true).await;
        shared.assert("password", "old");
        assert_that!(*shared.problem.lock(), some(eq(&PASSWORD_HERE)));

        // The session is lost and comes back within one use.
        shared.set(true, true).await;
        shared.target.copy("copied");
        shared.set(true, false).await;
        shared.set(true, true).await;
        shared.set(false, true).await;
        shared.assert("copied", "copied");
        assert_that!(*shared.problem.lock(), none());

        shared.local.copy_password("password");
        shared.set(true, true).await;
        assert_that!(*shared.problem.lock(), some(eq(&PASSWORD_HERE)));
        shared.set(false, true).await;
        shared.local.copy("here");
        shared.set(true, true).await;
        shared.assert("here", "here");
        assert_that!(*shared.problem.lock(), none());
    }

    /// What was copied for a question goes nowhere, neither while it stands nor afterwards, whether the
    /// user entered it or not, and the next text that is copied does.
    #[tokio::test]
    async fn what_was_copied_for_a_question_stays_here() {
        for copied in [
            "4821 5093",
            "The code is 48215093, until 14:30.",
            "open sesame",
        ] {
            let shared = Shared::new("here", "old");
            shared.set(true, true).await;
            shared.assert("here", "here");
            shared.ask(true, true, true).await;
            shared.ask(false, true, true).await;
            shared.local.copy(copied);
            shared.ask(true, true, true).await;
            shared.assert(copied, "here");

            shared.set(true, true).await;
            shared.set(false, true).await;
            shared.set(true, true).await;
            shared.assert(copied, "here");
            assert_that!(*shared.problem.lock(), none());

            shared.set(false, true).await;
            shared.local.copy("next");
            shared.set(true, true).await;
            shared.assert("next", "next");
        }
    }

    /// The same where the question was one of the window before, so nobody saw it stand.
    #[tokio::test]
    async fn a_question_that_goes_unseen_keeps_its_text_here() {
        let shared = Shared::new("4821 5093", "old");
        shared.usage.send_modify(|usage| usage.questions += 1);
        shared.set(true, true).await;
        shared.assert("4821 5093", "old");
    }

    /// A text that cannot be read as the question closes, as while another program has the clipboard open,
    /// is not sent once it can.
    #[tokio::test]
    async fn an_unreadable_text_stays_here_after_a_question() {
        for wary in [false, true] {
            let shared = Shared::new("4821 5093", "old");
            shared.local.wary.store(wary, Ordering::Relaxed);
            let copied = shared.local.content.lock().take();
            shared.ask(true, true, true).await;
            shared.set(true, true).await;
            *shared.local.content.lock() = copied;
            for focused in [false, true, false, true] {
                shared.set(focused, true).await;
                shared.assert("4821 5093", "old");
            }
            shared.local.copy("next");
            shared.set(false, true).await;
            shared.set(true, true).await;
            shared.assert("next", "next");
        }
    }

    /// A new session does not get what a question leaves here either, also where the last one had it.
    #[tokio::test]
    async fn a_new_session_does_not_get_the_text_of_a_question() {
        let mut shared = Shared::new("4821 5093", "old");
        shared.set(true, true).await;
        shared.assert("4821 5093", "4821 5093");
        shared.ask(true, true, true).await;
        shared.target.session += 1;
        shared.target.empty();
        shared.set(true, true).await;
        shared.assert("4821 5093", "");
        shared.set(false, true).await;
        shared.set(true, true).await;
        shared.assert("4821 5093", "");
    }

    /// What was copied here since does not give way to an older text of the target that could not be
    /// read when the focus left, even if the target cannot have it.
    #[tokio::test]
    async fn a_late_text_replaces_nothing_newer() {
        for password in [true, false] {
            let mut shared = Shared::new("here", "old");
            shared.target.limit = 8;
            shared.set(true, true).await;
            shared.target.copy("copied");
            shared.set(true, false).await;
            shared.set(false, false).await;
            let newer = "newer, and too long";
            if password {
                shared.local.copy_password(newer);
            } else {
                shared.local.copy(newer);
            }
            // The first use ends before the session is back and the next one uses it.
            shared.set(true, false).await;
            shared.set(false, true).await;
            shared.assert(newer, "copied");
            shared.set(true, true).await;
            shared.set(false, true).await;
            shared.assert(newer, "copied");
        }
    }

    /// Neither does it if the viewer loses the focus and gets it back while the target still takes
    /// the last text.
    #[tokio::test]
    async fn a_use_that_goes_unseen_replaces_nothing_newer() {
        let shared = Shared::new("here", "old");
        let slow = Arc::clone(&shared.target.slow).lock_owned().await;
        shared.set(true, true).await;
        shared.target.copy("copied");
        shared.set(false, true).await;
        shared.local.copy_password("password");
        shared.set(true, true).await;
        drop(slow);
        tokio::task::yield_now().await;
        assert_that!(*shared.problem.lock(), some(eq(&PASSWORD_HERE)));
        shared.set(false, true).await;
        shared.assert("password", "copied");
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
    ///
    /// Its new session alone tells of the restart, since the time without one can go unseen.
    #[tokio::test]
    async fn a_restart_does_not_lose_the_shared_text() {
        for (held, nothing, after) in [
            ("", true, "here"),
            ("theirs", false, "theirs"),
            ("", false, ""),
        ] {
            let mut shared = Shared::new("here", "old");
            shared.set(true, true).await;
            shared.target.session += 1;
            shared.target.copy(held);
            shared.target.nothing.store(nothing, Ordering::Relaxed);
            shared.set(true, true).await;
            shared.assert("here", after);
        }
    }

    /// A clipboard that is emptied while the session goes on stays empty.
    #[tokio::test]
    async fn an_emptied_clipboard_stays_empty() {
        let mut shared = Shared::new("here", "old");
        shared.set(true, true).await;
        // The first use of the new session finds the text there.
        shared.target.session += 1;
        shared.set(true, true).await;
        shared.target.empty();
        shared.set(false, true).await;
        shared.set(true, true).await;
        shared.assert("here", "");
    }

    /// The first use of a session that ends before the target has answered sends nothing, and
    /// neither does the next one; a use that ends before the target is asked leaves it to that.
    #[tokio::test]
    async fn the_target_is_asked_once_for_the_lost_text() {
        for (asks, after) in [(true, ""), (false, "here")] {
            let (mut local, mut target) = (Text::new("here"), Text::new(""));
            target.empty();
            let mut exchange = Exchange::new();
            exchange.shared = "here".into();
            // It is looked at before the question, and again after the answer.
            let ended = Cell::new(!asks);
            exchange
                .begin(1, local.read().await, &mut target, || ended.replace(true))
                .await;
            assert_that!(target.get(), some(eq("")));
            let held = local.read().await;
            exchange.begin(1, held, &mut target, || false).await;
            assert_that!(target.get(), some(eq(after)));
        }
    }

    /// What could not be read when the focus left comes back the next time.
    #[tokio::test]
    async fn an_unreadable_text_comes_back_later() {
        let shared = Shared::new("here", "old");
        shared.set(true, true).await;
        *shared.target.content.lock() = None;
        shared.set(false, true).await;
        shared.target.copy("copied");
        shared.set(true, true).await;
        shared.set(false, true).await;
        shared.assert("copied", "copied");
    }
}
