//! The viewer shares clipboard text and transfers files through OS Services.
//!
//! Text goes to the target when the viewer gets focus and comes back when it loses focus.
//! Files move only when the user drops them on the viewer or chooses Paste here.

use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use jetkvm_desktop_client::guest::{self, ClipboardStatus, FileDropError, Progress, VideoRate};
use jetkvm_desktop_client::session::{CallError, Session};
use jetkvm_desktop_client::state::{GuestClipboard, GuestInput, VideoState};
use tokio::sync::{Semaphore, watch};

use crate::clipboard::{Held, Questions, Share, System};
use crate::notices::Message;
use crate::tasks::Tasks;
use crate::{UserEvent, WindowProxy};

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

/// Why a JetKVM's mouse does nothing on a display of Windows or macOS that is not the main one.
pub const BEYOND_THE_MOUSE: Problem = Problem {
    reason: "The JetKVM mouse only reaches the main display. Set this display as main or connect directly.",
    message: Message::NO_MOUSE,
};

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
}

impl<T: PartialEq> Usage<T> {
    fn channel() -> watch::Sender<Self> {
        watch::Sender::new(Self {
            focused: false,
            uses: 0,
            target: None,
        })
    }

    /// Tells `usage` how things stand, if it differs from the last time.
    fn update(usage: &watch::Sender<Self>, focused: bool, target: Option<T>) {
        usage.send_if_modified(|usage| {
            let changed = (usage.focused, &usage.target) != (focused, &target);
            usage.uses += u64::from(focused && !usage.focused);
            usage.focused = focused;
            usage.target = target;
            changed
        });
    }
}

impl ClipboardSync {
    /// Starts sharing the `local` one.
    pub fn new(tasks: &mut Tasks, window: WindowProxy, local: Share) -> Self {
        let usage = Usage::channel();
        let tell = move |problem| window.tell(UserEvent::Clipboard(problem));
        let questions = local.questions();
        tasks.spawn(share_clipboard(local, questions, usage.subscribe(), tell));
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
        Usage::update(&self.usage, focused, target);
    }
}

/// Exchanges the clipboards as `usage` changes, unless one of the `questions` stands, and tells `tell` why a text was not shared, until one
/// is again.
async fn share_clipboard<T: Clipboard + Clone + PartialEq>(
    mut local: impl Clipboard,
    mut questions: Questions,
    mut usage: watch::Receiver<Usage<T>>,
    tell: impl Fn(Option<Problem>),
) {
    let mut exchange = Exchange::new();
    let mut was_focused = false;
    loop {
        tokio::select! {
            biased;
            changed = usage.changed() => if changed.is_err() {
                return;
            },
            () = questions.changed() => {}
        }
        let Usage {
            focused,
            uses,
            target,
        } = usage.borrow_and_update().clone();
        // A target that comes back only later must not replace what was copied here since.
        let left = was_focused && !focused;
        was_focused = focused;
        let asks = questions.stand();
        let Some(mut target) = target.filter(|_| !asks) else {
            continue;
        };
        let told = exchange.problem.clone();
        if focused {
            let held = local.read().await;
            let moot = || usage.has_changed().unwrap_or(true) || questions.has_changed();
            exchange.begin(uses, held, &mut target, moot).await;
        } else if left {
            let (mut newer, mut asked) = (usage.clone(), questions.clone());
            tokio::select! {
                biased;
                _ = newer.changed() => {}
                () = asked.changed() => {}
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

impl<S: System> Clipboard for Share<S> {
    async fn read(&mut self) -> Option<Held> {
        Self::read(self).await
    }

    async fn put(&mut self, text: &str) -> Put {
        match Self::put(self, text).await {
            Ok(()) => Put::Taken,
            Err(err) => {
                tracing::warn!("setting the local clipboard failed: {err:#}");
                Put::Failed
            }
        }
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
}

impl<T: Clipboard + Clone + PartialEq> Exchange<T> {
    fn new() -> Self {
        Self {
            shared: String::new(),
            before: None,
            looked: 0,
            last: None,
            problem: None,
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
            Some(Held::Kept(text)) => text != self.shared,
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
            Some(Held::Secret(_) | Held::Withheld | Held::Unknown) => {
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
            Some(_) => String::new(),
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
            Some(_) => {}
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
pub fn set_video_rate(rate: VideoRate, session: &Session, tasks: &mut Tasks) {
    tasks.spawn({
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

/// A closed channel can lose the answer after the file arrived.
#[derive(Debug, Clone)]
pub enum Delivery {
    Saved(String),
    Failed(String),
    Unknown(String),
}

fn downloads() -> std::io::Result<PathBuf> {
    let path = download_dir().ok_or_else(|| std::io::Error::other("no Downloads folder"))?;
    std::fs::create_dir_all(&path).map_err(|error| {
        std::io::Error::other(format!(
            "Cannot open Downloads at {} ({error})",
            path.display()
        ))
    })?;
    if let Some(home) = dirs::home_dir()
        && same_file::is_same_file(home, &path)?
    {
        return Err(std::io::Error::other("Downloads is the home folder"));
    }
    Ok(path)
}

cfg_select! {
    windows => {
        /// Ask Explorer for the configured path even when its disk or share is offline.
        fn download_dir() -> Option<PathBuf> {
            use std::ffi::OsString;
            use std::os::windows::ffi::OsStringExt as _;
            use windows::Win32::System::Com::CoTaskMemFree;
            use windows::Win32::UI::Shell::{
                FOLDERID_Downloads, KF_FLAG_DONT_VERIFY, SHGetKnownFolderPath,
            };

            // SAFETY: The shell returns a terminated string that we copy before freeing it with the COM allocator.
            #[expect(unsafe_code, reason = "the shell returns an owned pointer")]
            unsafe {
                let downloads = FOLDERID_Downloads;
                let path = SHGetKnownFolderPath(&raw const downloads, KF_FLAG_DONT_VERIFY, None).ok()?;
                let folder = OsString::from_wide(path.as_wide());
                CoTaskMemFree(Some(path.as_ptr().cast()));
                Some(folder.into())
            }
        }
    }
    _ => {
        fn download_dir() -> Option<PathBuf> {
            dirs::download_dir().or_else(|| Some(dirs::home_dir()?.join("Downloads")))
        }
    }
}

/// A paste belongs to the session whose button the user saw.
pub struct Paste {
    /// Each button gets a fresh ID, even when the window stays.
    id: u64,
    /// Dropping the sender stops the worker.
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    pub state: Option<Transfer>,
}

impl Default for Paste {
    fn default() -> Self {
        Self {
            id: paste_id(),
            stop: None,
            state: None,
        }
    }
}

fn paste_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl Paste {
    pub fn active(&self) -> Option<u64> {
        self.state
            .as_ref()
            .filter(|file| file.outcome.is_none())
            .map(|file| file.id)
    }

    pub fn offer(&self, session: Option<&Session>) -> Option<u64> {
        (self.active().is_none() && session.is_some_and(jetkvm_desktop_client::download::offered))
            .then_some(self.id)
    }

    pub fn disconnect(&mut self) {
        self.id = paste_id();
        self.stop = None;
    }

    pub fn stop(&mut self, id: u64) {
        if self.active() == Some(id) {
            self.stop = None;
        }
    }

    pub fn start(&mut self, session: Session, tasks: &mut Tasks, window: WindowProxy) {
        let (stop, stopped) = tokio::sync::oneshot::channel();
        self.stop = Some(stop);
        let id = self.id;
        self.id = paste_id();
        self.state = Some(Transfer {
            id,
            name: "This computer".into(),
            progress: Progress::default(),
            outcome: None,
        });
        tasks.spawn(async move {
            let report = move |progress, outcome| {
                window.tell(UserEvent::Paste(TransferUpdate {
                    id,
                    progress,
                    outcome,
                }));
            };
            let update = report.clone();
            let mut last = Instant::now();
            let paste =
                jetkvm_desktop_client::download::paste(&session, downloads, move |progress| {
                    if last.elapsed() >= PROGRESS_INTERVAL {
                        last = Instant::now();
                        update(progress, None);
                    }
                });
            let outcome = tokio::select! {
                biased;
                _ = stopped => Delivery::Failed("Stopped".into()),
                result = paste => match result {
                    Ok(path) => Delivery::Saved(path.display().to_string()),
                    Err(err) => Delivery::Failed(err.to_string()),
                }
            };
            report(Progress::default(), Some(outcome));
        });
    }

    pub fn update(&mut self, update: TransferUpdate) -> Option<Message> {
        let transfer = self
            .state
            .as_mut()
            .filter(|transfer| transfer.id == update.id && transfer.outcome.is_none())?;
        transfer.progress = update.progress;
        transfer.outcome = update.outcome;
        let outcome = transfer.outcome.as_ref()?;
        self.stop = None;
        Some(if matches!(outcome, Delivery::Saved(_)) {
            Message::RECEIVED
        } else {
            Message::NOT_RECEIVED
        })
    }
}

/// A file transfer as the side window shows it.
#[derive(Debug, Clone)]
pub struct Transfer {
    pub id: u64,
    pub name: String,
    pub progress: Progress,
    /// None while running.
    pub outcome: Option<Delivery>,
}

/// Progress of one transfer, sent from its task to the window.
#[derive(Debug)]
pub struct TransferUpdate {
    pub id: u64,
    pub progress: Progress,
    pub outcome: Option<Delivery>,
}

impl Transfer {
    /// Returns one of the file at `path` that ended for this `reason` before it began.
    pub fn refused(id: u64, path: &Path, reason: String) -> Self {
        Self {
            id,
            name: file_name(path),
            progress: Progress::default(),
            outcome: Some(Delivery::Failed(reason)),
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
    let mut unknown = false;
    for transfer in transfers {
        match transfer.outcome.as_ref()? {
            Delivery::Saved(_) => {}
            Delivery::Failed(_) => failed += 1,
            Delivery::Unknown(_) => unknown = true,
        }
    }
    if unknown {
        return Some(Message::UNCONFIRMED);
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
    tasks: &mut Tasks,
    window: &WindowProxy,
) -> Transfer {
    let name = file_name(&path);
    tasks.spawn({
        let turns = Arc::clone(turns);
        let session = session.clone();
        let window = window.clone();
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
                window.tell(UserEvent::Transfer(update));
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
                Ok(outcome) if outcome.status == "ok" => Delivery::Saved(
                    outcome
                        .path
                        .unwrap_or_else(|| "the Downloads folder".into()),
                ),
                Ok(outcome) => Delivery::Failed(outcome.status),
                Err(err @ (FileDropError::ChannelClosed | FileDropError::Timeout)) => {
                    Delivery::Unknown(err.to_string())
                }
                Err(err) => Delivery::Failed(err.to_string()),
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
    use crate::clipboard::{Asked, LocalClipboard};
    use color_eyre::eyre::{self, OptionExt as _};
    use googletest::prelude::*;
    use jetkvm_desktop_client::state::{GuestFile, OsServices};
    use parking_lot::Mutex;
    use std::cell::{Cell, RefCell};
    use std::future::ready;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::runtime::Handle;
    use tokio::task::JoinHandle;

    /// A clipboard with a text, which is empty while it holds something else, or `None` while it
    /// cannot be read.
    #[derive(Clone)]
    struct Text {
        content: Arc<Mutex<Option<String>>>,
        /// Whether it says that it holds nothing.
        nothing: Arc<AtomicBool>,
        /// Whether the text is a password that it keeps to itself.
        secret: Arc<AtomicBool>,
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

    /// As this computer's clipboard.
    impl System for Text {
        fn read(&mut self, secrets: bool) -> impl Future<Output = eyre::Result<Held>> + Send {
            let is_secret = self.secret.load(Ordering::Relaxed);
            let held = self.get().map(|text| match (is_secret, secrets) {
                (false, _) => Held::Text(text),
                (true, true) => Held::Secret(text),
                (true, false) => Held::Withheld,
            });
            ready(held.ok_or_eyre("it is busy"))
        }

        fn put(&mut self, text: &str) -> eyre::Result<()> {
            self.copy(text);
            Ok(())
        }
    }

    /// As the target's.
    impl Clipboard for Text {
        fn read(&mut self) -> impl Future<Output = Option<Held>> {
            let is_empty = self.nothing.load(Ordering::Relaxed);
            ready(self.get().map(|text| {
                if is_empty {
                    Held::Nothing
                } else if text.len() > self.limit {
                    Held::TooLong
                } else {
                    Held::Text(text)
                }
            }))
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
        clipboard: LocalClipboard<Text>,
        /// Stands while the viewer asks something.
        asked: RefCell<Option<Asked<Text>>>,
        usage: watch::Sender<Usage<Text>>,
        sharing: JoinHandle<()>,
        /// What the user was told last.
        problem: Arc<Mutex<Option<Problem>>>,
    }

    impl Shared {
        /// Starts sharing without a session, and with the viewer not in use.
        fn new(local: &str, target: &str) -> Self {
            let local = Text::new(local);
            let clipboard = LocalClipboard::with(local.clone(), Handle::current());
            Self::with(local, clipboard, target, false)
        }

        /// Starts sharing with a `target`, which gets secrets too if `secrets`.
        fn with(local: Text, clipboard: LocalClipboard<Text>, target: &str, secrets: bool) -> Self {
            let usage = Usage::channel();
            let problem = Arc::<Mutex<_>>::default();
            let told = Arc::clone(&problem);
            let tell = move |problem| *told.lock() = problem;
            let share = clipboard.share(secrets);
            let questions = share.questions();
            Self {
                local,
                target: Text::new(target),
                clipboard,
                asked: RefCell::default(),
                sharing: tokio::spawn(share_clipboard(share, questions, usage.subscribe(), tell)),
                usage,
                problem,
            }
        }

        /// Leaves the target for another one.
        fn switch(self, target: &str, secrets: bool) -> Self {
            self.sharing.abort();
            Self::with(self.local, self.clipboard, target, secrets)
        }

        /// Gives the viewer the focus or takes it, with a session or without one.
        async fn set(&self, focused: bool, connected: bool) {
            self.ask(focused, connected, false).await;
        }

        /// The same, while the viewer asks something if `asks`.
        async fn ask(&self, focused: bool, connected: bool, asks: bool) {
            self.asked.replace(asks.then(|| self.clipboard.ask()));
            let target = connected.then(|| self.target.clone());
            Usage::update(&self.usage, focused, target);
            self.settle().await;
        }

        /// Lets everything run to its end, as nothing in it waits for the world outside.
        async fn settle(&self) {
            for _ in 0..8 {
                tokio::task::yield_now().await;
            }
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
        let saved = || Delivery::Saved("report.pdf".to_owned());
        let failed = || Delivery::Failed("the disk is full".to_owned());
        let unknown = || Delivery::Unknown("no answer".to_owned());
        for (outcomes, word) in [
            (vec![saved(), saved(), saved()], Message::SENT),
            (vec![failed(), saved(), saved()], Message::SOME_FAILED),
            (vec![failed(), failed()], Message::FILES_FAILED),
            (vec![failed()], Message::FILE_FAILED),
            (vec![unknown(), saved()], Message::UNCONFIRMED),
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

    #[test]
    fn a_stop_and_late_progress_belong_to_one_paste() {
        let (stop, mut stopped) = tokio::sync::oneshot::channel();
        let mut paste = Paste {
            stop: Some(stop),
            state: Some(Transfer {
                id: 8,
                name: String::new(),
                progress: Progress::default(),
                outcome: None,
            }),
            ..Paste::default()
        };
        paste.stop(7);
        assert!(matches!(
            stopped.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));
        paste.stop(8);
        assert!(matches!(
            stopped.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Closed)
        ));

        let news = |outcome| TransferUpdate {
            id: 8,
            progress: Progress::default(),
            outcome,
        };
        assert_eq!(
            paste.update(news(Some(Delivery::Failed("Stopped".into())))),
            Some(Message::NOT_RECEIVED)
        );
        assert_eq!(paste.update(news(None)), None);
        assert_eq!(paste.active(), None);
    }

    /// Files that are dropped while a question stands are refused, which is settled as they are dropped.
    #[gtest]
    fn files_are_refused_while_a_question_stands() {
        let takes = VideoState {
            guest_file: Some(GuestFile {
                receive: true,
                send: false,
            }),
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
            guest_file: Some(GuestFile {
                receive,
                send: false,
            }),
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
        drop(shared.clipboard.ask());
        shared.set(true, true).await;
        shared.assert("4821 5093", "old");
    }

    /// Neither does another computer get it, however the question ended and whichever window asked, until
    /// something else is copied.
    #[tokio::test]
    async fn what_was_copied_for_a_question_stays_here_after_a_switch() {
        for leaves_with_question in [true, false] {
            let shared = Shared::new("here", "old");
            // The window beside the viewer asks, which has the focus itself.
            let mut asked = Some(shared.clipboard.ask());
            shared.local.copy("4821 5093");
            shared.set(true, true).await;
            shared.assert("4821 5093", "old");
            let shared = if leaves_with_question {
                let shared = shared.switch("other", true);
                drop(asked.take());
                shared
            } else {
                drop(asked.take());
                shared.settle().await;
                shared.assert("4821 5093", "old");
                shared.switch("other", true)
            };
            for focused in [true, false, true] {
                shared.set(focused, true).await;
                shared.assert("4821 5093", "other");
            }
            shared.set(false, true).await;
            shared.local.copy("next");
            shared.set(true, true).await;
            shared.assert("next", "next");
        }
    }

    /// The first viewer to present may already be the second computer.
    #[tokio::test]
    async fn a_secret_before_the_first_picture_stays_here() {
        let local = Text::new("");
        local.copy_password("password");
        let clipboard = LocalClipboard::with(local.clone(), Handle::current());
        let shared = Shared::with(local, clipboard, "old", true);
        shared.set(true, true).await;
        shared.assert("password", "old");
    }

    /// A secret that was there before the user went to another computer stays here, also where that one takes
    /// secrets, unlike another text and one that is marked and copied afterwards.
    #[tokio::test]
    async fn a_secret_stays_here_after_a_switch() {
        let shared = Shared::new("here", "old");
        shared.set(true, true).await;
        let shared = shared.switch("second", true);
        shared.set(true, true).await;
        shared.assert("here", "here");
        shared.set(false, true).await;
        shared.local.copy_password("password");

        let shared = shared.switch("third", true);
        shared.set(true, true).await;
        shared.assert("password", "third");
        shared.set(false, true).await;
        shared.local.copy_password("another");
        shared.set(true, true).await;
        shared.assert("another", "another");
    }

    /// A text that cannot be read as the question closes, as while another program has the clipboard open,
    /// is not sent once it can.
    #[tokio::test]
    async fn an_unreadable_text_stays_here_after_a_question() {
        for secrets in [true, false] {
            let shared = Shared::new("4821 5093", "old").switch("old", secrets);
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
        shared.settle().await;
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
                .begin(1, Clipboard::read(&mut local).await, &mut target, || {
                    ended.replace(true)
                })
                .await;
            assert_that!(target.get(), some(eq("")));
            let held = Clipboard::read(&mut local).await;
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
