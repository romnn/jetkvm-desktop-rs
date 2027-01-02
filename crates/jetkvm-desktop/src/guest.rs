//! The viewer shares the clipboard and transfers files through OS Services.
//!
//! Clipboard content goes to the target while the viewer has focus and comes back when it loses focus.
//! Files move only when the user drops them on the viewer or chooses Paste here.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use fluent_uri::Uri;
use jetkvm_desktop_client::discovery;
use jetkvm_desktop_client::download::{self, Copied};
use jetkvm_desktop_client::guest::{self, ClipboardStatus, FileDropError, Progress, VideoRate};
use jetkvm_desktop_client::session::{CallError, Session};
use jetkvm_desktop_client::state::{GuestClipboard, GuestInput, GuestOs, VideoState};
use jetkvm_desktop_clipboard::{CopiedText, Error, Kind};
use tokio::sync::{Semaphore, mpsc, oneshot, watch};
use winit::event::{DropEntry, DropEvent};

use crate::clipboard::{Held, Questions, Share, Snapshot, System, Unsent};
use crate::input::{PastePress, PasteShortcut};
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
            Self::Off => Some("OS Services is off in the JetKVM's settings".into()),
            Self::AwaitingApproval { fingerprint } => Some(format!(
                "OS Services waits for approval on the computer, for the JetKVM with the \
                 fingerprint {fingerprint}"
            )),
            Self::NotConnected => Some("OS Services is not connected to the JetKVM".into()),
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
        return Err("the computer has not said yet whether it takes files".into());
    }
    let problem = Services::of(state).problem();
    Err(problem.unwrap_or_else(|| "OS Services on the computer takes no files".into()))
}

pub const DROPPED: &str = "The dropped files were not sent.";

/// The first file decides the whole batch, even if the viewer becomes active before the last one.
pub fn receive_file<T>(
    batch: &mut Option<Result<FileDrop<T>, &'static str>>,
    path: PathBuf,
    active: bool,
    begin: impl FnOnce() -> FileDrop<T>,
) {
    if let Ok(drop) = batch.get_or_insert_with(|| active.then(begin).ok_or(DROPPED)) {
        drop.entries.push(Ok(path));
    }
}

/// Only the viewer that saw the drop can finish it, even when another now owns the window.
pub fn receive_drop<T>(
    pending: &mut HashMap<u32, FileDrop<T>>,
    event: DropEvent,
    begin: impl FnOnce() -> FileDrop<T>,
) -> Option<Result<FileDrop<T>, &'static str>> {
    match event {
        DropEvent::Began(id) => {
            pending.insert(id, begin());
            None
        }
        DropEvent::Files(id, entries) => {
            let mut drop = pending.remove(&id)?;
            let Some(entries) = entries else {
                return Some(Err(
                    "Could not read the list of dropped files. No files were sent.",
                ));
            };
            drop.entries = entries;
            (!drop.entries.is_empty()).then_some(Ok(drop))
        }
    }
}

/// Files that are dropped together, for the target `T` that took them as they were dropped.
///
/// The user can answer a question or lose the connection before all of them are known, which changes
/// nothing for them.
#[derive(Debug)]
pub struct FileDrop<T> {
    to: Result<T, Refusal>,
    entries: Vec<DropEntry>,
}

/// Why no files are taken.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Refusal {
    reason: String,
    message: Message,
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
            entries: Vec::new(),
        }
    }
}

impl<T> FileDrop<T> {
    /// Reports a drop immediately if no transfer will bring an answer later.
    pub fn start(
        self,
        transfers: &mut Vec<Transfer>,
        next_id: &mut u64,
        mut send: impl FnMut(u64, PathBuf, &T) -> Transfer,
    ) -> Option<Message> {
        let first = transfers.len();
        for entry in self.entries {
            let id = *next_id;
            *next_id += 1;
            transfers.push(match (entry, &self.to) {
                (Err(bytes), _) => Transfer::rejected(id, &bytes),
                (Ok(path), Err(refusal)) => Transfer::refused(id, &path, refusal.reason.clone()),
                (Ok(path), Ok(target)) => send(id, path, target),
            });
        }
        match self.to {
            Ok(_) => outcome(transfers.get(first..)?),
            Err(refusal) => Some(refusal.message),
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
            reason: "The computer takes no keyboard or mouse yet. On Linux, run OS Services there \
                     with sudo and --install-linux-input-access, then restart the computer. On a \
                     Mac, allow it under Privacy & Security: System & App Protection Override, \
                     which is Device Control and Data Access before macOS 27.3 and Accessibility \
                     before macOS 27.",
            message: Message::NO_INPUT,
        }),
    }
}

/// Why a text that was copied here does not reach the target.
const TOO_LONG_HERE: Problem = Problem {
    reason: "The text copied on this computer is too long to share, so the computer keeps its own. \
             Up to 4 MiB fit over a direct connection, and about 64 KB otherwise.",
    message: Message::TEXT_TOO_LONG,
};
/// Why a password that was copied here does not reach the target.
const PASSWORD_HERE: Problem = Problem {
    reason: "The text copied on this computer is marked as a password. To paste it with the \
             keyboard, enable share-clipboard-passwords in your settings file.",
    message: Message::PASSWORD,
};
/// Why a text that was copied on the target does not come back.
pub const TOO_LONG_THERE: Problem = Problem {
    reason: "The text copied on the computer is too long to share, so this computer keeps its own. \
             About 64 KB fit.",
    message: Message::TEXT_TOO_LONG,
};
/// Why a long text that was copied on a computer that is connected directly does not come back.
const NOT_FETCHED: Problem = Problem {
    reason: "The long text copied on the computer did not come over, so this computer keeps its own. \
             Up to 4 MiB fit, and one copy comes at a time.",
    message: Message::TEXT_NOT_FETCHED,
};
/// Why nothing is shared where this computer lets no app at its clipboard, as only GNOME does.
const NO_CLIPBOARD_HERE: Problem = Problem {
    reason: "The clipboard of this computer cannot be used, so nothing is shared. On GNOME, install \
             Xwayland and sign in again.",
    message: Message::NO_CLIPBOARD,
};
/// The same for a computer that is connected directly.
const NO_CLIPBOARD_THERE: Problem = Problem {
    reason: "OS Services cannot use the clipboard of the computer, so nothing is shared. On GNOME, \
             install Xwayland there and sign in again.",
    message: Message::NO_CLIPBOARD,
};

/// Returns why the target shares no clipboard at all, if OS Services itself says that it has none.
pub fn clipboard_problem(state: &VideoState) -> Option<&'static Problem> {
    let missing = state
        .guest_clipboard
        .is_some_and(|access| !access.read && !access.write);
    // A JetKVM says the same while sharing is off in its settings.
    (state.source == "guest" && missing).then_some(&NO_CLIPBOARD_THERE)
}

/// How often a running transfer reports progress.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// How often to check the desktop's copy count while the viewer has focus.
const LOOK_INTERVAL: Duration = Duration::from_millis(100);

/// A paste waits at most as long as a JetKVM waits for the clipboard write.
const PASTE_PATIENCE: Duration = Duration::from_secs(2);

/// Shares text with the computer that has the input.
pub struct ClipboardSync {
    local: Arc<Share>,
    usage: watch::Sender<Usage<Session>>,
    pastes: mpsc::Sender<PasteRequest>,
    window: WindowProxy,
}

/// The keyboard can be ready before the session announces its clipboard.
#[derive(Clone)]
struct Usage<T> {
    focused: bool,
    target: Option<T>,
    allows: Option<GuestClipboard>,
    generation: u64,
}

impl<T: PartialEq> Usage<T> {
    fn channel() -> watch::Sender<Self> {
        watch::Sender::new(Self {
            focused: false,
            target: None,
            allows: None,
            generation: 0,
        })
    }

    fn update(
        usage: &watch::Sender<Self>,
        focused: bool,
        target: Option<T>,
        allows: Option<GuestClipboard>,
    ) {
        usage.send_if_modified(|usage| {
            let changed = usage.focused != focused || usage.target != target;
            if !changed && usage.allows == allows {
                return false;
            }
            // Only the first announcement may complete a paste that was already waiting.
            if changed || usage.allows.is_some() {
                usage.generation += 1;
            }
            usage.focused = focused;
            usage.target = target;
            usage.allows = allows;
            true
        });
    }
}

/// The next transfer waits until the caller has released the key and dropped the sender.
type PasteResult = Result<oneshot::Sender<()>, Message>;

/// Each key has its own copy and deadline, even while the previous write waits for its answer.
struct PasteRequest {
    generation: u64,
    questions: Questions,
    shortcut: PasteShortcut,
    copy: oneshot::Receiver<Snapshot>,
    deadline: tokio::time::Instant,
    answer: oneshot::Sender<PasteResult>,
}

impl PasteRequest {
    fn request<T, S: System>(
        local: &Share<S>,
        usage: &watch::Sender<Usage<T>>,
        pastes: &mpsc::Sender<Self>,
        press: PastePress,
    ) -> impl Future<Output = PasteResult> + use<T, S> {
        let deadline = tokio::time::Instant::now() + PASTE_PATIENCE;
        let (answer, response) = oneshot::channel();
        let mut questions = local.questions();
        if !questions.stand()
            && let Ok(slot) = pastes.try_reserve()
        {
            slot.send(Self {
                generation: usage.borrow().generation,
                questions,
                shortcut: press.shortcut,
                copy: local.capture(local.count(), deadline, press.is_certain),
                deadline,
                answer,
            });
        }
        async move {
            let result = tokio::time::timeout_at(deadline, response).await;
            if tokio::time::Instant::now() >= deadline {
                return Err(Message::NOT_PASTED_YET);
            }
            result
                .map_err(|_| Message::NOT_PASTED_YET)?
                .map_err(|_| Message::NOT_PASTED_FAILED)?
        }
    }

    async fn wait_for_permissions<T>(&mut self, usage: &mut watch::Receiver<Usage<T>>) {
        let ready = |now: &Usage<T>| now.generation != self.generation || now.allows.is_some();
        tokio::select! {
            _ = usage.wait_for(ready) => {}
            () = self.answer.closed() => {}
            () = tokio::time::sleep_until(self.deadline) => {}
        }
    }
}

fn permissions(state: &VideoState) -> Option<GuestClipboard> {
    if let Some(allows) = state.guest_clipboard {
        return Some(allows);
    }
    let disabled = state
        .os_services
        .as_ref()
        .is_some_and(|services| services.clipboard == Some(false));
    let pending = state.source.is_empty() || Services::of(state) == Services::Connected;
    (disabled || !pending).then(GuestClipboard::default)
}

impl PasteShortcut {
    fn shares(self, allows: GuestClipboard) -> bool {
        allows.write
            && match self {
                Self::CommandV => allows.os == GuestOs::MacOs,
                Self::ControlV | Self::ShiftInsert => allows.os != GuestOs::MacOs,
            }
    }
}

impl ClipboardSync {
    /// Starts sharing the local clipboard at activation.
    pub fn new(tasks: &mut Tasks, window: WindowProxy, local: Share) -> Self {
        let local = Arc::new(local);
        let usage = Usage::channel();
        let (pastes, requests) = mpsc::channel(16);
        let tell = {
            let window = window.clone();
            move |problem| window.tell(UserEvent::Clipboard(problem))
        };
        tasks.spawn(share_clipboard(
            Arc::clone(&local),
            usage.subscribe(),
            requests,
            tell,
        ));
        Self {
            local,
            usage,
            pastes,
            window,
        }
    }

    pub fn update(&self, focused: bool, session: Option<&Session>, state: &VideoState) {
        Usage::update(&self.usage, focused, session.cloned(), permissions(state));
    }

    /// A known absence of sharing leaves the target's own shortcuts alone.
    pub fn paste(&self, press: PastePress, tasks: &mut Tasks) -> bool {
        let paste = match &*self.usage.borrow() {
            Usage {
                focused: true,
                target: Some(session),
                allows,
                ..
            } if allows.is_none_or(|allows| press.shortcut.shares(allows)) => {
                session.paste(press.key)
            }
            _ => return false,
        };
        let answer = PasteRequest::request(&self.local, &self.usage, &self.pastes, press);
        let window = self.window.clone();
        tasks.spawn(async move {
            match answer.await {
                Ok(released) => {
                    paste.go();
                    drop(released);
                }
                Err(message) => window.tell(UserEvent::NotPasted(message)),
            }
        });
        true
    }
}

/// One task orders clipboard transfers and releases each paste before considering another copy.
async fn share_clipboard<T: Clipboard + Clone + PartialEq + Send + Sync + 'static>(
    local: Arc<Share<impl System>>,
    mut usage: watch::Receiver<Usage<T>>,
    mut pastes: mpsc::Receiver<PasteRequest>,
    tell: impl Fn(Option<Problem>),
) {
    let mut questions = local.questions();
    let mut exchange = Exchange::new();
    let mut was_focused = false;
    let mut is_used = false;
    let mut told = None;
    loop {
        if exchange.problem != told {
            told.clone_from(&exchange.problem);
            tell(told.clone());
        }
        let mut finished = false;
        let request = tokio::select! {
            biased;
            request = pastes.recv() => {
                let Some(mut request) = request else { return };
                request.wait_for_permissions(&mut usage).await;
                Some(request)
            }
            changed = usage.changed() => if changed.is_err() { return } else { None },
            () = questions.changed() => None,
            () = tokio::time::sleep(LOOK_INTERVAL), if is_used || exchange.is_sending() => {
                if exchange.has_seen(local.count()) {
                    continue;
                }
                None
            }
            arrival = exchange.arrival(), if exchange.is_sending() => {
                exchange.arrived(arrival);
                finished = true;
                None
            }
        };
        let Usage {
            focused,
            target,
            allows,
            generation,
        } = usage.borrow_and_update().clone();
        let left = was_focused && !focused;
        was_focused = focused;
        let asks = questions.stand();
        // A copy on its way belongs to one copy here and one session, and to no question.
        if asks
            || target != exchange.session
            || allows.is_none()
            || !exchange.has_seen(local.count())
        {
            exchange.stop();
        }
        is_used = focused
            && !asks
            && target.is_some()
            && allows.is_some_and(|access| access.read || access.write);
        let (Some(session), Some(allows)) = (target.filter(|_| !asks), allows) else {
            continue;
        };
        let request = request.filter(|request| {
            request.generation == generation
                && !request.answer.is_closed()
                && tokio::time::Instant::now() < request.deadline
                && !request.questions.has_changed()
        });
        let deadline = request.as_ref().map_or_else(
            || tokio::time::Instant::now() + PASTE_PATIENCE,
            |request| request.deadline,
        );
        let mut target = Target {
            session,
            allows,
            deadline,
        };
        if focused {
            let moot = || usage.has_changed().unwrap_or(true) || questions.has_changed();
            if let Some(request) = request {
                exchange
                    .answer_paste(request, &local, &mut target, moot)
                    .await;
            } else if is_used && !finished && !exchange.is_sending() {
                let copy = local.read().await;
                // Only a paste asks what became of it.
                let _unasked = exchange.begin(copy, &local, &mut target, moot, false).await;
            }
        } else if (left || finished) && !exchange.is_sending() {
            let count = local.count();
            let (mut newer, mut asked) = (usage.clone(), questions.clone());
            tokio::select! {
                biased;
                _ = newer.changed() => {}
                () = asked.changed() => {}
                () = exchange.end(count, &local, &mut target) => {}
            }
        }
    }
}

/// What the target made of a clipboard write.
enum Put {
    Taken,
    TooLong,
    Failed,
}

impl Put {
    fn pasted(self) -> Result<(), Message> {
        match self {
            Self::Taken => Ok(()),
            Self::TooLong => Err(Message::NOT_PASTED_TOO_LONG),
            Self::Failed => Err(Message::NOT_PASTED_FAILED),
        }
    }
}

/// A copy on the target's clipboard, which its change count tells from the next one.
struct Remote {
    held: Held,
    /// `None` through a JetKVM, and for what a clipboard call put there.
    count: Option<u64>,
}

impl Remote {
    /// Returns what a clipboard call leaves there, which answers with no count.
    fn put(text: String) -> Self {
        Self {
            held: Held::Text(text),
            count: None,
        }
    }

    /// Whether `other`, seen later, can be this copy by its contents.
    fn same_contents(&self, other: &Self) -> bool {
        match (&self.held, &other.held) {
            // A text-only reply reports pictures and files alike.
            (Held::Other, Held::Picture) => self.count.is_none(),
            (Held::Picture, Held::Other) => other.count.is_none(),
            // A text stays the same one where its formatting did not go along, but gets none by itself.
            (Held::Formatted(known), Held::Text(now)) => known == now,
            (here, there) => here == there,
        }
    }

    /// Whether both are the same copy, whatever formats of it are left.
    fn same_copy(&self, other: &Self) -> bool {
        match self.count.zip(other.count) {
            Some((here, there)) => here == there,
            None => self.same_contents(other),
        }
    }
}

/// The target's clipboard.
trait Clipboard {
    /// Returns what it holds, or `None` when it cannot be read.
    fn read(&mut self) -> impl Future<Output = Option<Remote>> + Send;

    async fn put(&mut self, plain: &str) -> Put;

    /// Whether copies can go over whole, each at a change count.
    fn shares_whole(&self) -> bool;

    async fn read_whole(&self, kind: Kind, count: u64) -> Option<Vec<u8>>;

    fn write_whole(
        &self,
        kind: Kind,
        count: u64,
        copy: &[u8],
    ) -> impl Future<Output = std::io::Result<Option<u64>>> + Send;
}

/// Each transfer has one deadline, including any read it needs before a write.
struct Target<T> {
    session: T,
    allows: GuestClipboard,
    deadline: tokio::time::Instant,
}

impl<T: Clipboard> Target<T> {
    /// Whether a copy of this `kind` crosses whole, to this target or from it.
    fn takes(&self, kind: Kind) -> bool {
        self.session.shares_whole() && (kind == Kind::Picture || self.allows.long_text)
    }

    async fn read(&mut self) -> Option<Remote> {
        if !self.allows.read || tokio::time::Instant::now() >= self.deadline {
            return None;
        }
        tokio::time::timeout_at(self.deadline, self.session.read())
            .await
            .ok()
            .flatten()
    }

    async fn put(&mut self, text: &str) -> Put {
        if !self.allows.write || tokio::time::Instant::now() >= self.deadline {
            return Put::Failed;
        }
        tokio::time::timeout_at(self.deadline, self.session.put(text))
            .await
            .unwrap_or(Put::Failed)
    }
}

impl Clipboard for Session {
    async fn read(&mut self) -> Option<Remote> {
        let content = guest::clipboard_get(self)
            .await
            .inspect_err(|err| tracing::warn!(%err, "reading the computer's clipboard failed"))
            .ok()?;
        let count = content.count.filter(|_| self.shares_whole());
        let held = match content.status {
            ClipboardStatus::Empty if content.holds_nothing() => Held::Nothing,
            ClipboardStatus::Ok if content.truncated => Held::TooLarge,
            ClipboardStatus::Ok if !content.text.is_empty() && content.formatted => {
                Held::Formatted(content.text)
            }
            ClipboardStatus::Ok if !content.text.is_empty() => Held::Text(content.text),
            ClipboardStatus::Ok | ClipboardStatus::Empty if content.picture && count.is_some() => {
                Held::Picture
            }
            ClipboardStatus::Ok | ClipboardStatus::Empty => Held::Other,
            ClipboardStatus::Denied => Held::Withheld,
            status => {
                tracing::debug!(?status, "no clipboard text");
                return None;
            }
        };
        Some(Remote { held, count })
    }

    fn shares_whole(&self) -> bool {
        self.kind() == discovery::Kind::Computer && !self.is_this_computer()
    }

    async fn read_whole(&self, kind: Kind, count: u64) -> Option<Vec<u8>> {
        download::read_copy(self, copied(kind), count)
            .await
            .inspect_err(|err| tracing::warn!(%err, "a copy did not come over"))
            .ok()
    }

    async fn write_whole(
        &self,
        kind: Kind,
        count: u64,
        copy: &[u8],
    ) -> std::io::Result<Option<u64>> {
        download::write_copy(self, copied(kind), count, copy)
            .await
            .inspect_err(|err| tracing::warn!(%err, "a copy did not go over"))
    }

    async fn put(&mut self, plain: &str) -> Put {
        match guest::clipboard_set(self, plain).await {
            Ok(ClipboardStatus::Ok) => {
                tracing::debug!("clipboard sent to the computer");
                return Put::Taken;
            }
            Err(CallError::TooLarge { .. }) => return Put::TooLong,
            Ok(status) => tracing::info!(?status, "the computer did not take the clipboard"),
            Err(err) => tracing::warn!(%err, "sending the clipboard failed"),
        }
        Put::Failed
    }
}

/// Names the channel for a copy of this `kind`.
fn copied(kind: Kind) -> Copied {
    match kind {
        Kind::Picture => Copied::Picture,
        Kind::Text => Copied::Text,
    }
}

/// A copy here that the exchange has dealt with.
struct Here {
    count: u64,
    /// `None` for a copy that the target sent, until the next look.
    /// The count of that write alone tells it, as reading it back can fail or show other formats.
    held: Option<Held>,
}

impl Here {
    /// Whether a look that shows `held` at `count` shows this copy.
    ///
    /// The clipboard can show a new text before its count moves.
    fn is(&self, count: u64, held: &Held) -> bool {
        self.count == count && self.held.as_ref().is_none_or(|known| known == held)
    }
}

/// What became of the copy here on its way to the target.
enum Sent {
    /// It has to go yet: it is new, or it did not get there.
    Owed,
    /// It goes over whole.
    Going(Pin<Box<dyn Future<Output = Arrival> + Send>>),
    /// The target has a newer copy, which wins.
    Superseded,
    /// It stays here, and the next paste is left out with this message.
    Stays(Message),
    /// Nothing is left to do or to say: the target has it, or needs none of it.
    Settled,
}

/// How a copy that went over whole ended.
enum Arrival {
    /// The target has it, as this copy.
    Taken(Remote),
    Failed,
    /// It is too large to go, however often it is tried.
    TooLarge(Kind),
}

/// What the viewer has dealt with on the two clipboards.
///
/// The copy here is dealt with when it is first seen, and a copy there when the viewer loses the
/// focus.
/// What is known of either is only replaced by a later look or a write that was confirmed, and
/// begins anew with a new copy here.
struct Exchange<T> {
    /// The copy here, with any secret left out.
    here: Option<Here>,
    sent: Sent,
    /// What the target held when the copy here was first dealt with or the viewer got the focus, or
    /// what crossed since.
    /// Any other copy there was made later, and comes here when the viewer loses the focus.
    /// It is `None` until the target answers a look or takes a write.
    there: Option<Remote>,
    /// The session that the counts of `there` are from, and that was asked whether its computer lost
    /// the clipboard.
    session: Option<T>,
    problem: Option<Problem>,
}

impl<T: Clipboard + Clone + PartialEq + Send + Sync + 'static> Exchange<T> {
    fn new() -> Self {
        Self {
            here: None,
            sent: Sent::Settled,
            there: None,
            session: None,
            problem: None,
        }
    }

    fn is_sending(&self) -> bool {
        matches!(self.sent, Sent::Going(_))
    }

    /// Whether the copy here at `count` is the one that was dealt with.
    fn has_seen(&self, count: u64) -> bool {
        self.here.as_ref().is_some_and(|here| here.count == count)
    }

    /// Gives up a copy on its way, which is owed again.
    fn stop(&mut self) {
        if self.is_sending() {
            self.sent = Sent::Owed;
        }
    }

    async fn arrival(&mut self) -> Arrival {
        match &mut self.sent {
            Sent::Going(arrival) => arrival.await,
            _ => std::future::pending().await,
        }
    }

    fn arrived(&mut self, arrival: Arrival) {
        self.sent = match arrival {
            Arrival::Taken(there) => {
                self.there = Some(there);
                Sent::Settled
            }
            Arrival::Failed => Sent::Owed,
            Arrival::TooLarge(kind) => self.too_large(kind),
        };
    }

    /// Waits for a copy on its way, until `deadline`.
    async fn wait(&mut self, deadline: tokio::time::Instant) {
        if self.is_sending()
            && let Ok(arrival) = tokio::time::timeout_at(deadline, self.arrival()).await
        {
            self.arrived(arrival);
        }
    }

    /// Returns what becomes of a copy that is too large to go, and tells the user of a text.
    fn too_large(&mut self, kind: Kind) -> Sent {
        match kind {
            Kind::Text => {
                self.problem = Some(TOO_LONG_HERE);
                Sent::Stays(Message::NOT_PASTED_TOO_LONG)
            }
            Kind::Picture => Sent::Stays(Message::NOT_PASTED_KIND),
        }
    }

    /// Notes what the target holds `now`, unless it is a copy that was made there since.
    ///
    /// Such a copy is returned, and what is known stays, so that it still comes here later.
    fn note(&mut self, now: Remote) -> Option<Remote> {
        if self
            .there
            .as_ref()
            .is_some_and(|there| !there.same_copy(&now))
        {
            return Some(now);
        }
        let is_proven = match &self.there {
            Some(there) if there.count.is_some() => now.count.is_some(),
            // Copies that go over whole can look alike in two sessions, and one that is owed must
            // not replace another one.
            Some(there) if matches!(self.sent, Sent::Owed) && now.count.is_some() => {
                there.held.whole().or(now.held.whole()).is_none()
            }
            _ => true,
        };
        if is_proven {
            self.there = Some(now);
        }
        None
    }

    /// Looks at the target before a write, and returns its count.
    ///
    /// Where that cannot be told, or with a newer copy there, it returns what becomes of the copy here.
    async fn count_there(&mut self, target: &mut Target<T>) -> Result<Option<u64>, Sent> {
        let now = target.read().await.ok_or(Sent::Owed)?;
        let count = now.count;
        // A target that takes long texts counts, so somebody copied there during the look.
        if count.is_none() && target.takes(Kind::Text) {
            return Err(Sent::Owed);
        }
        if self.note(now).is_some() {
            return Err(Sent::Superseded);
        }
        let is_known = self
            .there
            .as_ref()
            .is_some_and(|there| there.count == count);
        is_known.then_some(count).ok_or(Sent::Owed)
    }

    /// Begins anew with the copy here: the target has nothing of it, and whatever it holds is older.
    fn owe(&mut self) {
        self.there = None;
        self.sent = Sent::Owed;
        self.problem = None;
    }

    /// Compares by contents what another session counted, whose computer may have started again.
    fn forget_counts(&mut self, session: &T) {
        if self.session.as_ref() != Some(session)
            && let Some(there) = &mut self.there
        {
            there.count = None;
        }
    }

    /// Begins with a new session, and asks it once whether its computer lost the copy here.
    ///
    /// Only a new session can follow a restart, so a clipboard that is emptied later stays empty.
    /// A copy that is not `known` yet goes there without the question.
    async fn enter(
        &mut self,
        known: bool,
        target: &mut Target<T>,
        moot: &impl Fn() -> bool,
    ) -> Result<(), Message> {
        if self.session.as_ref() == Some(&target.session) {
            return Ok(());
        }
        self.forget_counts(&target.session);
        if known && target.allows.read {
            let now = target.read().await.ok_or(Message::NOT_PASTED_FAILED)?;
            if now.held == Held::Nothing && !moot() {
                self.owe();
                self.there = Some(now);
            } else {
                self.note(now);
            }
        }
        self.session = Some(target.session.clone());
        Ok(())
    }

    async fn answer_paste(
        &mut self,
        request: PasteRequest,
        local: &Arc<Share<impl System>>,
        target: &mut Target<T>,
        moot: impl Fn() -> bool,
    ) {
        let result = self
            .paste(request.shortcut, request.copy, local, target, || {
                moot() || request.answer.is_closed()
            })
            .await;
        if !moot() {
            let (released, wait) = oneshot::channel();
            if request.answer.send(result.map(|()| released)).is_ok() {
                let _ = tokio::time::timeout_at(request.deadline, wait).await;
            }
        }
    }

    async fn paste(
        &mut self,
        shortcut: PasteShortcut,
        copy: oneshot::Receiver<Snapshot>,
        local: &Arc<Share<impl System>>,
        target: &mut Target<T>,
        moot: impl Fn() -> bool,
    ) -> Result<(), Message> {
        if !shortcut.shares(target.allows) {
            return Ok(());
        }
        let copy = tokio::time::timeout_at(target.deadline, copy)
            .await
            .map_err(|_| Message::NOT_PASTED_YET)?
            .map_err(|_| Message::NOT_PASTED_FAILED)?;
        let needs_primary =
            shortcut == PasteShortcut::ShiftInsert && target.allows.os != GuestOs::Windows;
        if copy.held != Held::Missing && needs_primary {
            if copy.held == Held::Picture {
                // The picture goes for the regular shortcut, which this one is not.
                let _unasked = self.begin(copy, local, target, moot, false).await;
                return Err(Message::NOT_PASTED_PRIMARY);
            }
            if !target.allows.primary {
                return Err(Message::NOT_PASTED_PRIMARY);
            }
        }
        self.begin(copy, local, target, moot, true).await?;
        // The copy here can be on that selection without being on the clipboard.
        if needs_primary && matches!(self.sent, Sent::Superseded) {
            return Err(Message::NOT_PASTED_PRIMARY);
        }
        Ok(())
    }

    /// Deals with the copy here, and decides whether a paste may follow it.
    async fn begin(
        &mut self,
        Snapshot { count, held }: Snapshot,
        local: &Arc<Share<impl System>>,
        target: &mut Target<T>,
        moot: impl Fn() -> bool,
        requested: bool,
    ) -> Result<(), Message> {
        // A failed read says nothing about which computer copied last.
        if moot() || held == Held::Unknown {
            return Err(Message::NOT_PASTED_FAILED);
        }
        let (held, secret) = match held {
            Held::Secret(content) => (Held::Withheld, Some(content)),
            held => (held, None),
        };
        let known = self.here.as_ref().is_some_and(|here| here.is(count, &held));
        if !known {
            self.owe();
        }
        self.here = Some(Here {
            count,
            held: Some(held.clone()),
        });
        // Nothing is shared without a clipboard here, so the target's own shortcuts work.
        if held == Held::Missing {
            self.sent = Sent::Settled;
            self.problem = Some(NO_CLIPBOARD_HERE);
            return Ok(());
        }
        self.enter(known, target, &moot).await?;

        // A copy that did not get there is tried again whenever the copy here is looked at.
        if requested {
            self.wait(target.deadline).await;
        }
        if matches!(self.sent, Sent::Owed) {
            self.sent = self
                .send(&held, secret.is_some(), count, local, target)
                .await;
            if requested {
                self.wait(target.deadline).await;
            }
        }

        let stays = requested && matches!(self.sent, Sent::Stays(_));
        if self.there.is_none() || stays {
            match target.read().await {
                Some(now) => {
                    // A newer copy on the target wins even over one that stays here.
                    if self.note(now).is_some() && stays {
                        self.sent = Sent::Settled;
                    }
                }
                None if requested && target.allows.read => {
                    return Err(Message::NOT_PASTED_FAILED);
                }
                None => {}
            }
        }

        match &self.sent {
            Sent::Going(_) => Err(Message::NOT_PASTED_YET),
            Sent::Owed => Err(Message::NOT_PASTED_FAILED),
            Sent::Stays(message) if requested && !moot() => {
                let left_out = Err(message.clone());
                // An older service can omit its system, so Ctrl+V might be a control character on a Mac.
                let pasted = match secret.filter(|_| target.allows.os != GuestOs::Unknown) {
                    Some(content) => {
                        target.put(&content).await.pasted()?;
                        self.there = Some(Remote::put(content));
                        Ok(())
                    }
                    None => left_out,
                };
                self.sent = Sent::Settled;
                pasted
            }
            Sent::Stays(_) | Sent::Superseded | Sent::Settled => Ok(()),
        }
    }

    /// Starts the copy here on its way, and returns what became of it so far.
    ///
    /// A secret is `pastable` if a paste shortcut may send it.
    async fn send(
        &mut self,
        held: &Held,
        pastable: bool,
        count: u64,
        local: &Arc<Share<impl System>>,
        target: &mut Target<T>,
    ) -> Sent {
        if !target.allows.write {
            return Sent::Settled;
        }
        let whole = held.whole().filter(|kind| target.takes(*kind));
        let kind = match (held, whole) {
            (_, Some(kind)) => kind,
            (Held::Text(text) | Held::Formatted(text), None) => {
                // What is known of the target was seen after this text was first tried, so another
                // copy there is newer.
                if self.there.is_some()
                    && let Err(sent) = self.count_there(target).await
                {
                    return sent;
                }
                match target.put(text).await {
                    Put::Taken => {
                        self.there = Some(Remote::put(text.clone()));
                        return Sent::Settled;
                    }
                    Put::Failed => return Sent::Owed,
                    // Only the call that sends a text says that it does not fit one message.
                    Put::TooLong if target.takes(Kind::Text) => Kind::Text,
                    Put::TooLong => return self.too_large(Kind::Text),
                }
            }
            (Held::TooLarge, None) => return self.too_large(Kind::Text),
            (Held::Withheld | Held::Secret(_), None) => {
                if !pastable {
                    self.problem = Some(PASSWORD_HERE);
                }
                return Sent::Stays(Message::NOT_PASTED_PASSWORD);
            }
            (Held::Other | Held::Picture, None) => return Sent::Stays(Message::NOT_PASTED_KIND),
            (Held::Kept, None) => return Sent::Stays(Message::NOT_PASTED_PRIVATE),
            (Held::Nothing | Held::Unknown | Held::Missing, None) => {
                return Sent::Settled;
            }
        };
        self.send_whole(kind, held, count, local, target).await
    }

    /// Sends the copy here whole, at the count that a look at the target gives.
    async fn send_whole(
        &mut self,
        kind: Kind,
        held: &Held,
        count: u64,
        local: &Arc<Share<impl System>>,
        target: &mut Target<T>,
    ) -> Sent {
        let expected = match self.count_there(target).await {
            Ok(expected) => expected,
            Err(sent) => return sent,
        };
        let Some(expected) = expected else {
            return Sent::Stays(Message::NOT_PASTED_KIND);
        };
        let local = Arc::clone(local);
        let session = target.session.clone();
        let held = held.clone();
        Sent::Going(Box::pin(async move {
            let copy = match local.whole(kind, count).await {
                Ok(copy) => copy,
                Err(Unsent::Gone) => return Arrival::Failed,
                Err(Unsent::TooLarge) => return Arrival::TooLarge(kind),
            };
            match session.write_whole(kind, expected, &copy).await {
                Ok(Some(written)) => Arrival::Taken(Remote {
                    held,
                    count: Some(written),
                }),
                Ok(None) | Err(_) => Arrival::Failed,
            }
        }))
    }

    /// Brings what was copied there here as the viewer loses the focus, unless something newer was
    /// copied here.
    async fn end(&mut self, count: u64, local: &Share<impl System>, target: &mut Target<T>) {
        if !self.has_seen(count) || self.there.is_none() {
            return;
        }
        self.forget_counts(&target.session);
        let Some(now) = target.read().await else {
            return;
        };
        // Without a count, a long text there can always be another one.
        let newer = if now.held == Held::TooLarge && now.count.is_none() {
            Some(now)
        } else {
            self.note(now)
        };
        if let Some(newer) = newer
            && !self.bring(&newer, count, local, target).await
        {
            return;
        }
        // With nothing owed either way, what is copied there from now on is not of this use of the
        // viewer.
        // A copy that is still owed keeps what the target held, so that a newer one there wins over
        // the next try.
        if !matches!(self.sent, Sent::Owed) {
            self.there = None;
        }
    }

    /// Brings a copy that was made on the target here, and returns whether it is dealt with.
    async fn bring(
        &mut self,
        there: &Remote,
        count: u64,
        local: &Share<impl System>,
        target: &mut Target<T>,
    ) -> bool {
        let kind = there.held.whole().filter(|kind| target.takes(*kind));
        let whole = kind.zip(there.count);
        if let Some((kind, at)) = whole {
            let copy = tokio::select! {
                biased;
                () = local.changed_since(count) => return false,
                copy = target.session.read_whole(kind, at) => copy,
            };
            if let Some(copy) = copy
                && let Ok(taken) = self.take(kind, copy, count, local).await
            {
                return taken;
            }
        }
        match &there.held {
            // The plain text of the look comes where nothing more of the copy does.
            Held::Text(text) | Held::Formatted(text) => {
                let plain = CopiedText {
                    text: text.clone(),
                    html: None,
                };
                let taken = self.take(Kind::Text, plain.into_bytes(), count, local);
                taken.await.unwrap_or(false)
            }
            // It can still come the next time that the viewer loses the focus.
            Held::TooLarge if whole.is_some() => {
                self.problem = Some(NOT_FETCHED);
                false
            }
            Held::Picture if whole.is_some() => false,
            Held::TooLarge => {
                self.problem = Some(TOO_LONG_THERE);
                true
            }
            _ => true,
        }
    }

    /// Puts a copy from the target on the clipboard here, and knows it from then on by the count of
    /// that write.
    ///
    /// Returns whether it is there, which it is not if something newer was copied here.
    async fn take(
        &mut self,
        kind: Kind,
        copy: Vec<u8>,
        count: u64,
        local: &Share<impl System>,
    ) -> Result<bool, Error> {
        let written = local.put_whole(kind, copy, count).await;
        let written = written.inspect_err(|err| {
            let reason = crate::connection::error_chain(err);
            tracing::warn!(%reason, "setting the clipboard on this computer failed");
        })?;
        let Some(count) = written else {
            return Ok(false);
        };
        self.here = Some(Here { count, held: None });
        self.sent = Sent::Settled;
        self.problem = None;
        Ok(true)
    }
}

/// Names the rate reported by the JetKVM.
pub fn video_rate_name(rate: &VideoRate) -> String {
    match rate {
        VideoRate::Automatic => "automatic".into(),
        VideoRate::Fixed {
            kilobits_per_second,
            frames_per_second,
        } => {
            let bitrate = (*kilobits_per_second != 0)
                .then(|| format!("{} Mbit/s", f64::from(*kilobits_per_second) / 1_000.0));
            let fps = (*frames_per_second != 0).then(|| format!("{frames_per_second} fps"));
            match (bitrate, fps) {
                (Some(bitrate), Some(fps)) => format!("{bitrate}, {fps}"),
                (Some(rate), None) | (None, Some(rate)) => rate,
                (None, None) => "automatic".into(),
            }
        }
        VideoRate::Other(setting) => setting.clone(),
    }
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
    fn rejected(id: u64, bytes: &[u8]) -> Self {
        // Keep credentials and query strings out of the side window.
        let entry = String::from_utf8_lossy(bytes);
        let path = if let Ok(uri) = Uri::parse(entry.as_ref()) {
            uri.path().decode().to_string_lossy()
        } else {
            let path = entry.split(['?', '#']).next().unwrap_or_default();
            path.rsplit('@').next().unwrap_or_default().into()
        };
        let name = path
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or("Dropped item");
        Self::failed(
            id,
            name.to_owned(),
            "Could not read a local file path".into(),
        )
    }

    pub fn refused(id: u64, path: &Path, reason: String) -> Self {
        Self::failed(id, file_name(path), reason)
    }

    fn failed(id: u64, name: String, reason: String) -> Self {
        Self {
            id,
            name,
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
    use googletest::prelude::*;
    use jetkvm_desktop_client::hid::KeyUsage;
    use jetkvm_desktop_client::state::{GuestFile, OsServices};
    use jetkvm_desktop_clipboard::Received;
    use parking_lot::Mutex;
    use std::cell::{Cell, RefCell};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use tokio::runtime::Handle;
    use tokio::task::JoinHandle;

    /// A clipboard with a text, which is empty while it holds something else, or `None` while it
    /// cannot be read.
    #[derive(Clone)]
    struct Text {
        content: Arc<Mutex<Option<String>>>,
        copies: Arc<AtomicU64>,
        /// Whether it says that it holds nothing.
        nothing: Arc<AtomicBool>,
        /// Whether the text is a password that it keeps to itself.
        secret: Arc<AtomicBool>,
        /// The longest text that gets there and back by the two calls, and the largest picture that
        /// it takes.
        limit: usize,
        /// The longest text that leaves it whole.
        whole_limit: usize,
        /// The longest formatting that goes along with a text.
        formatting_limit: usize,
        /// Whether it takes no copy just now, though it can be read.
        refuses: Arc<AtomicBool>,
        /// Whether the next answer leaves the count out, as when somebody copies meanwhile.
        uncounted: Arc<AtomicBool>,
        /// Held while it takes its time to answer that it took a text.
        slow: Arc<tokio::sync::Mutex<()>>,
        /// The number of its session.
        session: u32,
        direct: bool,
        png: Arc<Mutex<Option<Vec<u8>>>>,
        html: Arc<Mutex<Option<String>>>,
        transfer: Arc<tokio::sync::Mutex<()>>,
        transferring: Arc<tokio::sync::Notify>,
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
                copies: Arc::default(),
                nothing: Arc::default(),
                secret: Arc::default(),
                limit: usize::MAX,
                whole_limit: usize::MAX,
                formatting_limit: usize::MAX,
                refuses: Arc::default(),
                uncounted: Arc::default(),
                slow: Arc::default(),
                session: 0,
                direct: false,
                png: Arc::default(),
                html: Arc::default(),
                transfer: Arc::default(),
                transferring: Arc::default(),
            }
        }

        fn copy(&self, text: &str) {
            *self.png.lock() = None;
            *self.html.lock() = None;
            *self.content.lock() = Some(text.into());
            self.nothing.store(false, Ordering::Relaxed);
            self.secret.store(false, Ordering::Relaxed);
            self.copies.fetch_add(1, Ordering::Relaxed);
        }

        fn copy_image(&self, bytes: &[u8], secret: bool) {
            *self.content.lock() = Some(String::new());
            *self.png.lock() = Some(bytes.to_vec());
            self.nothing.store(false, Ordering::Relaxed);
            self.secret.store(secret, Ordering::Relaxed);
            self.copies.fetch_add(1, Ordering::Relaxed);
        }

        fn copy_formatted(&self, text: &str, html: &str) {
            self.copy(text);
            *self.html.lock() = Some(html.into());
        }

        fn copy_password(&self, text: &str) {
            self.copy(text);
            self.secret.store(true, Ordering::Relaxed);
        }

        fn empty(&self) {
            self.copy("");
            self.nothing.store(true, Ordering::Relaxed);
        }

        /// Returns what a clipboard with `text` holds, which is something else where that is empty.
        fn held(&self, text: String) -> Held {
            if text.is_empty() {
                Held::Other
            } else if self.html.lock().is_some() {
                Held::Formatted(text)
            } else {
                Held::Text(text)
            }
        }

        fn get(&self) -> Option<String> {
            self.content.lock().clone()
        }

        /// Returns how long `text` is in the call that sets it, where a quote takes an escape.
        fn length_in_a_call(text: &str) -> usize {
            text.len() + text.matches('"').count()
        }

        fn whole_at(&self, kind: Kind, count: u64) -> Option<Vec<u8>> {
            if self.copies.load(Ordering::Relaxed) != count || self.secret.load(Ordering::Relaxed) {
                return None;
            }
            match kind {
                Kind::Picture => self.png.lock().clone(),
                Kind::Text => {
                    let html = self.html.lock().clone();
                    let html = html.filter(|html| html.len() <= self.formatting_limit);
                    self.get()
                        .filter(|text| text.len() <= self.whole_limit)
                        .map(|text| CopiedText { text, html }.into_bytes())
                }
            }
        }
    }

    /// As this computer's clipboard.
    impl System for Text {
        fn counter(&self) -> Arc<dyn Fn() -> u64 + Send + Sync> {
            let copies = Arc::clone(&self.copies);
            Arc::new(move || copies.load(Ordering::Relaxed))
        }

        async fn read(&mut self, secrets: bool) -> Result<Held, Error> {
            let _answered = self.slow.lock().await;
            let is_secret = self.secret.load(Ordering::Relaxed);
            if self.png.lock().is_some() {
                return Ok(if is_secret {
                    Held::Withheld
                } else {
                    Held::Picture
                });
            }
            let held = self.get().map(|text| match (self.held(text), is_secret) {
                (Held::Text(content), true) if secrets => Held::Secret(content),
                (_, true) => Held::Withheld,
                (held, false) => held,
            });
            held.ok_or(Error::Silent)
        }

        fn put(&mut self, plain: &str) -> Result<(), Error> {
            self.copy(plain);
            Ok(())
        }

        type Received = (Kind, Vec<u8>);

        fn whole_reader(
            &self,
            kind: Kind,
        ) -> impl FnOnce(u64) -> Result<Option<Vec<u8>>, Error> + Send + 'static {
            let text = self.clone();
            move |count| {
                text.transferring.notify_one();
                let _reading = text.transfer.blocking_lock();
                Ok(text.whole_at(kind, count))
            }
        }

        fn receive(kind: Kind, bytes: Vec<u8>) -> Result<Self::Received, Error> {
            Ok((kind, bytes))
        }

        fn put_whole(
            &mut self,
            (kind, bytes): Self::Received,
            count: u64,
        ) -> Result<Option<u64>, Error> {
            if self.copies.load(Ordering::Relaxed) != count {
                return Ok(None);
            }
            if kind == Kind::Picture {
                self.copy_image(&bytes, false);
            } else if let Received::Text(CopiedText { text, html }) =
                Received::from_bytes(kind, &bytes)?
            {
                self.copy(&text);
                *self.html.lock() = html;
            }
            Ok(Some(count + 1))
        }
    }

    /// As the target's.
    impl Clipboard for Text {
        async fn read(&mut self) -> Option<Remote> {
            let _answered = self.slow.lock().await;
            let is_empty = self.nothing.load(Ordering::Relaxed);
            let counts = self.direct && !self.uncounted.swap(false, Ordering::Relaxed);
            let count = counts.then(|| self.copies.load(Ordering::Relaxed));
            self.get().map(|text| {
                let held = if self.png.lock().is_some() && self.secret.load(Ordering::Relaxed) {
                    Held::Withheld
                } else if self.direct && self.png.lock().is_some() {
                    Held::Picture
                } else if is_empty {
                    Held::Nothing
                } else if text.len() > self.limit {
                    Held::TooLarge
                } else {
                    self.held(text)
                };
                Remote { held, count }
            })
        }

        fn shares_whole(&self) -> bool {
            self.direct
        }

        async fn read_whole(&self, kind: Kind, count: u64) -> Option<Vec<u8>> {
            self.transferring.notify_one();
            let _waiting = self.transfer.lock().await;
            if self.refuses.load(Ordering::Relaxed) {
                return None;
            }
            self.whole_at(kind, count)
        }

        async fn write_whole(
            &self,
            kind: Kind,
            count: u64,
            copy: &[u8],
        ) -> std::io::Result<Option<u64>> {
            self.transferring.notify_one();
            let _waiting = self.transfer.lock().await;
            if self.refuses.load(Ordering::Relaxed) {
                return Err(std::io::Error::other("the transfer stopped"));
            }
            if kind == Kind::Picture && copy.len() > self.limit {
                return Err(std::io::Error::other("picture is too large"));
            }
            let copy = (kind, copy.to_vec());
            Ok(self.clone().put_whole(copy, count).ok().flatten())
        }

        async fn put(&mut self, plain: &str) -> Put {
            if self.content.lock().is_none() || self.refuses.load(Ordering::Relaxed) {
                return Put::Failed;
            }
            if Self::length_in_a_call(plain) > self.limit {
                return Put::TooLong;
            }
            self.copy(plain);
            let _answered = self.slow.lock().await;
            Put::Taken
        }
    }

    const ALLOWS: GuestClipboard = GuestClipboard {
        os: GuestOs::Linux,
        read: true,
        write: true,
        primary: true,
        long_text: true,
    };

    /// Both clipboards, and the viewer that shares them.
    struct Shared {
        local: Text,
        target: Text,
        clipboard: LocalClipboard<Text>,
        /// Stands while the viewer asks something.
        asked: RefCell<Option<Asked<Text>>>,
        usage: watch::Sender<Usage<Text>>,
        pastes: mpsc::Sender<PasteRequest>,
        share: Arc<Share<Text>>,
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
            let share = Arc::new(clipboard.share(secrets));
            let (pastes, requests) = mpsc::channel(16);
            let sharing = share_clipboard(Arc::clone(&share), usage.subscribe(), requests, tell);
            Self {
                local,
                target: Text::new(target),
                clipboard,
                asked: RefCell::default(),
                sharing: tokio::spawn(sharing),
                usage,
                pastes,
                share,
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
            Usage::update(&self.usage, focused, target, Some(ALLOWS));
            self.settle().await;
        }

        fn press(&self, shortcut: PasteShortcut) -> impl Future<Output = PasteResult> + use<> {
            self.press_with(shortcut, true)
        }

        fn press_with(
            &self,
            shortcut: PasteShortcut,
            is_certain: bool,
        ) -> impl Future<Output = PasteResult> + use<> {
            let press = PastePress {
                key: KeyUsage(0x19),
                shortcut,
                is_certain,
            };
            PasteRequest::request(&self.share, &self.usage, &self.pastes, press)
        }

        /// Pastes on the target, and returns what the viewer says if that is left out.
        async fn paste(&self) -> Option<Message> {
            self.press(PasteShortcut::ControlV).await.err()
        }

        /// Lets everything run to its end, as the clock moves on only once nothing is left to do.
        async fn settle(&self) {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }

        fn assert(&self, local: &str, target: &str) {
            assert_that!(self.local.get(), some(eq(local)));
            assert_that!(self.target.get(), some(eq(target)));
        }
    }

    #[gtest]
    fn a_drop_before_activation_gets_one_refusal_for_the_entire_batch() -> googletest::Result<()> {
        let mut batch = None;
        let begin = || FileDrop::new(Some(&()), &VideoState::default(), false);
        for active in [false, false, true] {
            receive_file(&mut batch, "file".into(), active, begin);
        }
        expect_that!(batch.take(), some(err(eq(&DROPPED))));

        receive_file(&mut batch, "first".into(), true, begin);
        receive_file(&mut batch, "second".into(), true, begin);
        let drop = batch.or_fail()?.or_fail()?;
        assert_eq!(drop.entries, [Ok("first".into()), Ok("second".into())]);
        Ok(())
    }

    #[gtest]
    fn late_file_lists_belong_to_the_viewer_and_session_at_the_drop() -> googletest::Result<()> {
        let takes = VideoState {
            guest_file: Some(GuestFile {
                receive: true,
                send: false,
            }),
            ..VideoState::default()
        };
        let mut pending = HashMap::new();
        let receive = |pending: &mut HashMap<_, _>, event, session| {
            receive_drop(pending, event, || {
                FileDrop::new(Some(&session), &takes, false)
            })
        };
        let files = |id| DropEvent::Files(id, Some(vec![Ok("file".into())]));
        assert!(receive(&mut pending, DropEvent::Began(1), 10).is_none());
        assert!(receive(&mut pending, DropEvent::Began(2), 20).is_none());
        let second = receive(&mut pending, files(2), 30).or_fail()?.or_fail()?;
        expect_that!(second.to, ok(eq(&20)));

        // The outgoing viewer reports the first drop and takes its destination with it.
        assert!(!pending.is_empty());
        let mut next = HashMap::new();
        assert!(receive(&mut next, DropEvent::Began(3), 40).is_none());
        assert!(receive(&mut next, files(1), 40).is_none());
        let third = receive(&mut next, files(3), 50).or_fail()?.or_fail()?;
        expect_that!(third.to, ok(eq(&40)));
        assert!(next.is_empty());
        Ok(())
    }

    #[gtest]
    fn an_unreadable_selection_is_reported_once_and_an_empty_one_is_silent() {
        let mut pending = HashMap::new();
        let mut receive = |event| {
            receive_drop(&mut pending, event, || {
                FileDrop::new(Some(&()), &VideoState::default(), false)
            })
        };
        assert!(receive(DropEvent::Began(1)).is_none());
        assert!(matches!(receive(DropEvent::Files(1, None)), Some(Err(_))));
        assert!(receive(DropEvent::Files(1, None)).is_none());
        assert!(receive(DropEvent::Began(2)).is_none());
        assert!(receive(DropEvent::Files(2, Some(Vec::new()))).is_none());
    }

    /// A rejected entry has a name for the user but never reaches the sender.
    #[gtest]
    fn rejected_entries_count_with_the_files_that_are_sent() {
        let mut transfers = Vec::new();
        let mut next = 0;
        let mut sent = Vec::new();
        let mut send = |id, path: PathBuf, (): &()| {
            let name = file_name(&path);
            sent.push(path);
            Transfer {
                id,
                name,
                progress: Progress::default(),
                outcome: None,
            }
        };
        let mixed = FileDrop {
            to: Ok(()),
            entries: vec![
                Err(b"trash:///first%20file?private".to_vec()),
                Ok("second".into()),
                Err(b"/third".to_vec()),
            ],
        };
        expect_that!(mixed.start(&mut transfers, &mut next, &mut send), none());
        let names = transfers
            .iter()
            .map(|file| file.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(names, ["first file", "second", "third"]);

        // A second drop gets its own answer even while the first one is still sending.
        let rejected = FileDrop {
            to: Ok(()),
            entries: vec![Err(b"file://remote/fourth".to_vec())],
        };
        expect_that!(
            rejected.start(&mut transfers, &mut next, &mut send),
            some(eq(&Message::FILE_FAILED))
        );
        expect_that!(sent, elements_are![eq("second")]);
        let saved = TransferUpdate {
            id: 1,
            progress: Progress::default(),
            outcome: Some(Delivery::Saved("second".into())),
        };
        expect_that!(
            update(&mut transfers, saved),
            some(eq(&Message::SOME_FAILED))
        );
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
                Some("the computer has not said yet whether it takes files"),
            ),
            (direct(true), None),
            (
                direct(false),
                Some("OS Services on the computer takes no files"),
            ),
            (
                jetkvm(OsServices::default()),
                Some("OS Services is off in the JetKVM's settings"),
            ),
            (
                jetkvm(services(false)),
                Some("OS Services is not connected to the JetKVM"),
            ),
            (
                jetkvm(services(true)),
                Some("OS Services on the computer takes no files"),
            ),
        ] {
            expect_that!(
                takes_files(&state).err().as_deref(),
                eq(reason),
                "{state:?}"
            );
        }
    }

    async fn until(mut done: impl FnMut() -> bool) {
        tokio::time::timeout(Duration::from_secs(3), async {
            while !done() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_picture_crosses_in_both_directions_without_coming_back() {
        let mut shared = Shared::new("here", "there");
        shared.target.direct = true;
        let upload = shared.target.transfer.lock().await;
        shared.local.copy_image(b"first", false);
        shared.set(true, true).await;
        assert_eq!(shared.paste().await, Some(Message::NOT_PASTED_YET));
        drop(upload);
        until(|| shared.target.png.lock().as_deref() == Some(b"first")).await;
        assert_eq!(shared.paste().await, None);

        shared.target.copy_image(b"second", false);
        shared.set(false, true).await;
        until(|| shared.local.png.lock().as_deref() == Some(b"second")).await;
        let remote = shared.target.copies.load(Ordering::Relaxed);
        shared.set(true, true).await;
        assert_eq!(shared.paste().await, None);
        assert_eq!(shared.target.copies.load(Ordering::Relaxed), remote);
    }

    /// Formatting and length go over whole both ways, and nothing comes back that was sent.
    #[tokio::test(start_paused = true)]
    async fn a_long_text_and_its_formatting_go_both_ways() {
        let mut shared = Shared::new("here", "there");
        shared.target.direct = true;
        shared.target.limit = 8;
        let html = |text: &Text| text.html.lock().clone();
        shared
            .local
            .copy_formatted("a long one here", "<b>here</b>");
        let slow = shared.target.transfer.lock().await;
        shared.set(true, true).await;
        let paste = shared.press(PasteShortcut::ControlV);
        shared.settle().await;
        drop(slow);
        // The paste waits for it, however it was sent.
        assert_that!(paste.await.err(), none());
        shared.assert("a long one here", "a long one here");
        assert_that!(html(&shared.target), some(eq("<b>here</b>")));

        let copies = |text: &Text| text.copies.load(Ordering::Relaxed);
        let before = (copies(&shared.local), copies(&shared.target));
        for focused in [false, true, false, true] {
            shared.set(focused, true).await;
            tokio::time::sleep(2 * LOOK_INTERVAL).await;
        }
        assert_that!((copies(&shared.local), copies(&shared.target)), eq(before));

        // The same words with another link are another copy.
        let texts = [
            ("a long one here", "<i>there</i>"),
            ("short", "<i>short</i>"),
        ];
        for (text, formatting) in texts {
            shared.target.copy_formatted(text, formatting);
            shared.set(false, true).await;
            until(|| html(&shared.local).as_deref() == Some(formatting)).await;
            shared.assert(text, text);
            let before = copies(&shared.target);
            shared.set(true, true).await;
            assert_that!(shared.paste().await, none());
            assert_that!(copies(&shared.target), eq(before));
        }
        assert_that!(*shared.problem.lock(), none());
    }

    /// What was copied there while a long text was on its way is newer.
    #[tokio::test(start_paused = true)]
    async fn a_long_text_replaces_nothing_newer() {
        let mut shared = Shared::new("here", "there");
        shared.target.direct = true;
        shared.local.copy_formatted("old", "<b>old</b>");
        let slow = shared.target.transfer.lock().await;
        shared.set(true, true).await;
        shared.target.transferring.notified().await;
        shared.target.copy("newer");
        drop(slow);
        assert_that!(shared.paste().await, none());
        // The old text can be on the primary selection there.
        assert_that!(
            shared.press(PasteShortcut::ShiftInsert).await.err(),
            some(eq(&Message::NOT_PASTED_PRIMARY))
        );
        shared.assert("old", "newer");
        shared.set(false, true).await;
        until(|| shared.local.get().as_deref() == Some("newer")).await;
    }

    /// Escapes can make a text too long for one message that is short enough by itself, which the
    /// call that sends it says.
    #[tokio::test(start_paused = true)]
    async fn a_text_with_many_escapes_goes_over_whole() {
        let text = "\"".repeat(10);
        let mut shared = Shared::new(&text, "there");
        shared.target.direct = true;
        shared.target.limit = 16;
        // Only the channel is held up, so the text has not arrived by the call.
        let channel = shared.target.transfer.lock().await;
        shared.set(true, true).await;
        shared.target.transferring.notified().await;
        shared.assert(&text, "there");
        drop(channel);
        assert_that!(shared.paste().await, none());
        shared.assert(&text, &text);
    }

    /// A text that the look at the target returned complete comes by itself, also where the call
    /// that sends it back would not take it and the channel is busy.
    #[tokio::test(start_paused = true)]
    async fn a_complete_text_comes_without_a_channel() {
        let text = "\"".repeat(40_000);
        let mut shared = Shared::new("here", "there");
        shared.target.direct = true;
        shared.target.limit = 64 << 10;
        shared.set(true, true).await;
        shared.target.copy(&text);
        let _busy = shared.target.transfer.lock().await;
        shared.set(false, true).await;
        assert_eq!(shared.local.get().as_deref(), Some(text.as_str()));
    }

    /// A text that is too long even for the channel stays here, and the user is told why once.
    #[tokio::test(start_paused = true)]
    async fn a_text_too_long_for_the_channel_stays_here() {
        let mut local = Text::new("");
        local.whole_limit = 8;
        let clipboard = LocalClipboard::with(local.clone(), Handle::current());
        let mut shared = Shared::with(local, clipboard, "there", false);
        shared.target.direct = true;
        shared
            .local
            .copy_formatted("a long one here", "<b>here</b>");
        shared.set(true, true).await;
        until(|| shared.problem.lock().is_some()).await;
        assert_that!(*shared.problem.lock(), some(eq(&TOO_LONG_HERE)));
        assert_that!(
            shared.paste().await,
            some(eq(&Message::NOT_PASTED_TOO_LONG))
        );
        // A second paste uses the target's own copy.
        assert_that!(shared.paste().await, none());
        shared.assert("a long one here", "there");
    }

    /// A newer copy on the target wins over a copy that did not get there, also when a look at the
    /// target fails between the tries, and still comes here.
    #[tokio::test(start_paused = true)]
    async fn a_failed_look_forgets_nothing_that_was_seen_there() {
        for emptied in [false, true] {
            let mut shared = Shared::new("here", "seen");
            shared.target.direct = true;
            shared.target.refuses.store(true, Ordering::Relaxed);
            shared.local.copy_image(b"picture", false);
            shared.set(true, true).await;
            let refused = shared.target.transferring.notified();
            tokio::time::timeout(PASTE_PATIENCE, refused).await.unwrap();

            // The next try cannot even look at the target.
            let seen = shared.target.content.lock().take();
            assert_eq!(shared.paste().await, Some(Message::NOT_PASTED_FAILED));
            *shared.target.content.lock() = seen;

            // The target takes copies again, and somebody copies there.
            shared.target.refuses.store(false, Ordering::Relaxed);
            if emptied {
                shared.target.empty();
            } else {
                shared.target.copy("newer");
            }
            assert_eq!(shared.paste().await, None);
            assert!(shared.target.png.lock().is_none());
            if !emptied {
                shared.set(false, true).await;
                until(|| shared.local.get().as_deref() == Some("newer")).await;
            }
        }
    }

    /// A newer copy on the target also wins over a short text that did not get there, and over the
    /// next try of any copy after the user was away.
    #[tokio::test(start_paused = true)]
    async fn a_newer_copy_there_wins_over_the_next_try() {
        for picture in [false, true] {
            let mut shared = Shared::new("here", "there");
            shared.target.direct = picture;
            shared.set(true, true).await;
            shared.target.refuses.store(true, Ordering::Relaxed);
            if picture {
                shared.local.copy_image(b"picture", false);
            } else {
                shared.local.copy("new");
            }
            assert_eq!(shared.paste().await, Some(Message::NOT_PASTED_FAILED));

            shared.set(false, true).await;
            shared.target.refuses.store(false, Ordering::Relaxed);
            shared.target.copy("newer");
            shared.set(true, true).await;
            assert_eq!(shared.paste().await, None);
            assert_that!(shared.target.get(), some(eq("newer")));
            shared.set(false, true).await;
            until(|| shared.local.get().as_deref() == Some("newer")).await;
        }
    }

    /// A copy that came from the target whole is known here by the count of its write, so it never
    /// goes back over something newer: neither when this computer keeps only its plain text, nor
    /// when the clipboard here is busy as the user returns to the viewer.
    #[tokio::test(start_paused = true)]
    async fn a_copy_from_there_is_known_by_its_count() {
        for busy in [false, true] {
            let mut shared = Shared::new("here", "there");
            shared.target.direct = true;
            shared.set(true, true).await;
            shared.target.copy_formatted("rich", "<b>rich</b>");
            let reading = busy.then(|| Arc::clone(&shared.local.slow).try_lock_owned().unwrap());
            shared.set(false, true).await;
            until(|| shared.local.get().as_deref() == Some("rich")).await;
            if !busy {
                *shared.local.html.lock() = None;
            }

            // Somebody else copies there before the user is back.
            shared.target.copy("newer");
            let copies = shared.target.copies.load(Ordering::Relaxed);
            shared.set(true, true).await;
            drop(reading);
            tokio::time::sleep(2 * LOOK_INTERVAL).await;
            assert_that!(shared.paste().await, none());
            shared.assert("rich", "newer");
            assert_that!(shared.target.copies.load(Ordering::Relaxed), eq(copies));
        }
    }

    /// A text whose formatting did not go along is still the one that was sent after a reconnect, so
    /// it does not come back and replace the copy here that has its formatting.
    #[tokio::test(start_paused = true)]
    async fn a_reconnect_does_not_bring_a_text_back_without_its_formatting() {
        let mut local = Text::new("");
        local.formatting_limit = 8;
        let clipboard = LocalClipboard::with(local.clone(), Handle::current());
        let mut shared = Shared::with(local, clipboard, "there", false);
        shared.target.direct = true;
        shared.local.copy_formatted("text", "<b>text</b>");
        shared.set(true, true).await;
        assert_that!(shared.paste().await, none());
        assert_that!(*shared.target.html.lock(), none());

        let copies = shared.local.copies.load(Ordering::Relaxed);
        shared.target.session += 1;
        shared.set(true, true).await;
        shared.set(false, true).await;
        tokio::time::sleep(LOOK_INTERVAL).await;
        assert_that!(shared.local.copies.load(Ordering::Relaxed), eq(copies));
        assert_that!(*shared.local.html.lock(), some(eq("<b>text</b>")));
    }

    /// The next paste tries again after somebody copied during the first look at the target.
    #[tokio::test(start_paused = true)]
    async fn a_look_without_a_count_is_repeated() {
        let mut shared = Shared::new("here", "there");
        shared.target.direct = true;
        shared.target.uncounted.store(true, Ordering::Relaxed);
        shared.local.copy_formatted("text", "<b>text</b>");
        shared.set(true, true).await;
        shared.assert("text", "there");
        assert_that!(shared.paste().await, none());
        shared.assert("text", "text");
    }

    /// A copy stays the one that it is when its formatting is too long to go along.
    #[tokio::test(start_paused = true)]
    async fn lost_formatting_makes_no_other_copy() {
        let mut local = Text::new("");
        local.formatting_limit = 8;
        let clipboard = LocalClipboard::with(local.clone(), Handle::current());
        let mut shared = Shared::with(local, clipboard, "there", false);
        shared.target.direct = true;
        shared.local.copy_formatted("text", "<b>text</b>");
        shared.set(true, true).await;
        assert_that!(shared.paste().await, none());
        assert_that!(*shared.target.html.lock(), none());

        let copies = |text: &Text| text.copies.load(Ordering::Relaxed);
        let before = (copies(&shared.local), copies(&shared.target));
        shared.set(false, true).await;
        tokio::time::sleep(LOOK_INTERVAL).await;
        shared.set(true, true).await;
        assert_that!(shared.paste().await, none());
        assert_that!((copies(&shared.local), copies(&shared.target)), eq(before));
    }

    /// The same words with a link are another copy, also after a plain text went by the call, which
    /// answers with no count.
    #[tokio::test(start_paused = true)]
    async fn the_same_words_with_a_link_come_back() {
        let mut shared = Shared::new("Project", "there");
        shared.target.direct = true;
        shared.set(true, true).await;
        shared.assert("Project", "Project");
        shared.target.copy_formatted("Project", "<a>Project</a>");
        shared.set(false, true).await;
        until(|| shared.local.html.lock().is_some()).await;
    }

    /// After a reconnect, a long text there may be the one from before or another one, so it stays,
    /// and nothing is pasted until the user copies again.
    #[tokio::test(start_paused = true)]
    async fn a_reconnect_does_not_replace_a_long_text_that_may_be_new() {
        let mut shared = Shared::new("", "a long one there");
        shared.target.direct = true;
        shared.target.limit = 8;
        shared.local.copy_formatted("here", "<b>here</b>");
        let going = shared.target.transfer.lock().await;
        shared.set(true, true).await;
        shared.target.transferring.notified().await;
        shared.set(true, false).await;
        drop(going);
        shared.target.session += 1;
        shared.target.copy("another long one");
        shared.set(true, true).await;
        for _ in 0..2 {
            assert_that!(shared.paste().await, some(eq(&Message::NOT_PASTED_FAILED)));
        }
        shared.assert("here", "another long one");
        shared.local.copy_formatted("again", "<b>again</b>");
        assert_that!(shared.paste().await, none());
        shared.assert("again", "again");
    }

    /// What is copied there right after a restart is newer than what the viewer wants to restore.
    #[tokio::test(start_paused = true)]
    async fn a_restored_copy_replaces_nothing_newer() {
        let shared = Shared::new("here", "");
        shared.target.empty();
        let mut target = Target {
            session: Text {
                direct: true,
                ..shared.target.clone()
            },
            allows: ALLOWS,
            deadline: tokio::time::Instant::now() + PASTE_PATIENCE,
        };
        let mut exchange = Exchange::new();
        let entered = exchange.enter(true, &mut target, &|| false).await;
        assert_that!(entered, ok(eq(&())));
        target.session.copy("newer");
        let copy = Snapshot {
            count: shared.share.count(),
            held: Held::Text("here".into()),
        };
        let sent = exchange.send(&copy.held, false, copy.count, &shared.share, &mut target);
        assert!(matches!(sent.await, Sent::Superseded));
        shared.assert("here", "newer");
    }

    /// A computer that takes no formatting gets the plain text, as before.
    #[tokio::test(start_paused = true)]
    async fn an_older_computer_gets_the_plain_text() {
        let mut shared = Shared::new("here", "there");
        shared.target.direct = true;
        shared.local.copy_formatted("text", "<b>text</b>");
        let target = Some(shared.target.clone());
        let allows = GuestClipboard {
            long_text: false,
            ..ALLOWS
        };
        Usage::update(&shared.usage, true, target, Some(allows));
        shared.settle().await;
        assert_that!(shared.paste().await, none());
        shared.assert("text", "text");
        assert_that!(*shared.target.html.lock(), none());
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_target_copy_can_be_pasted_after_a_picture_upload_fails() {
        let local = Shared::new("", "old");
        local.local.copy_image(b"oversized", false);
        let mut target = Target {
            session: Text {
                direct: true,
                limit: 3,
                ..local.target.clone()
            },
            allows: ALLOWS,
            deadline: tokio::time::Instant::now() + PASTE_PATIENCE,
        };
        let mut exchange = Exchange::new();
        let copy = || Snapshot {
            count: local.share.count(),
            held: Held::Picture,
        };
        // A reconnect alone cannot make the old text safe to paste.
        // Restarting the Linux watcher also resets its count.
        // The last session can read the target only on the paste itself.
        for (changes, first) in [
            (2, Some("old")),
            (2, Some("old")),
            (0, Some("old")),
            (1, None),
        ] {
            target.session.session += 1;
            target.session.copies.store(changes, Ordering::Relaxed);
            *target.session.content.lock() = first.map(str::to_owned);
            let on_its_way = exchange
                .begin(copy(), &local.share, &mut target, || false, false)
                .await;
            // Without a look at the target, nothing is sent.
            let expected = if first.is_some() {
                Message::NOT_PASTED_YET
            } else {
                Message::NOT_PASTED_FAILED
            };
            assert_eq!(on_its_way, Err(expected));
            exchange.wait(target.deadline).await;
            *target.session.content.lock() = Some("old".into());
            assert_eq!(
                exchange
                    .begin(copy(), &local.share, &mut target, || false, true)
                    .await,
                Err(Message::NOT_PASTED_FAILED)
            );
        }
        // Copying that very same text again changes its count.
        target.session.copy("old");
        assert_eq!(
            exchange
                .begin(copy(), &local.share, &mut target, || false, true)
                .await,
            Ok(())
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_jetkvm_cannot_confirm_that_an_old_picture_changed() {
        let mut shared = Shared::new("", "");
        shared.target.direct = true;
        shared.target.limit = 3;
        shared.target.copy_image(b"old", false);
        shared.local.copy_image(b"oversized", false);
        shared.set(true, true).await;
        tokio::time::timeout(PASTE_PATIENCE, shared.target.transferring.notified())
            .await
            .unwrap();

        shared.target.session += 1;
        shared.target.direct = false;
        shared.set(true, true).await;
        assert_eq!(shared.paste().await, Some(Message::NOT_PASTED_KIND));
    }

    #[tokio::test(start_paused = true)]
    async fn a_reconnect_preserves_a_target_copy_and_resends_to_an_empty_clipboard() {
        let mut shared = Shared::new("here", "there");
        shared.target.direct = true;
        shared.local.copy_image(b"screenshot", false);
        shared.set(true, true).await;
        until(|| shared.target.png.lock().as_deref() == Some(b"screenshot")).await;
        assert_eq!(shared.paste().await, None);

        let upload = shared.target.transfer.lock().await;
        shared.target.session += 1;
        shared.target.copy("replacement");
        shared.set(true, true).await;
        assert_eq!(shared.paste().await, None);

        shared.target.session += 1;
        shared.target.direct = false;
        shared.set(true, true).await;
        assert_eq!(
            shared.press(PasteShortcut::ShiftInsert).await.err(),
            Some(Message::NOT_PASTED_PRIMARY)
        );
        shared.target.session += 1;
        shared.target.direct = true;
        shared.set(true, true).await;
        assert_eq!(shared.paste().await, None);
        assert_eq!(shared.target.get().as_deref(), Some("replacement"));
        assert!(shared.target.png.lock().is_none());

        shared.target.session += 1;
        shared.target.empty();
        shared.set(true, true).await;
        assert_eq!(shared.paste().await, Some(Message::NOT_PASTED_YET));
        drop(upload);
        until(|| shared.target.png.lock().as_deref() == Some(b"screenshot")).await;
        assert_eq!(shared.paste().await, None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_text_paste_goes_through_while_the_viewer_is_fetching_picture_bytes() {
        let mut shared = Shared::new("here", "there");
        shared.target.direct = true;
        let reading = shared.local.transfer.lock().await;
        shared.local.copy_image(b"screenshot", false);
        // The clock stands still while the picture is read, so this cannot wait until all is done.
        let target = Some(shared.target.clone());
        Usage::update(&shared.usage, true, target, Some(ALLOWS));
        shared.local.transferring.notified().await;

        shared.local.copy("newer");
        assert_eq!(shared.paste().await, None);
        assert_eq!(shared.target.get().as_deref(), Some("newer"));
        drop(reading);
    }

    #[tokio::test(start_paused = true)]
    async fn a_marked_picture_stays_local_and_a_later_copy_wins() {
        let mut shared = Shared::new("here", "there");
        shared.target.direct = true;
        shared.local.copy_image(b"secret", true);
        shared.set(true, true).await;
        assert_eq!(shared.paste().await, Some(Message::NOT_PASTED_PASSWORD));
        assert!(shared.target.png.lock().is_none());

        let upload = shared.target.transfer.lock().await;
        shared.local.copy_image(b"old", false);
        assert_eq!(shared.paste().await, Some(Message::NOT_PASTED_YET));
        tokio::time::timeout(
            Duration::from_secs(3),
            shared.target.transferring.notified(),
        )
        .await
        .unwrap();
        shared.target.copy("newer");
        drop(upload);
        shared.set(false, true).await;
        until(|| shared.local.get().as_deref() == Some("newer")).await;
        assert_eq!(shared.target.get().as_deref(), Some("newer"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_picture_from_one_computer_can_be_pasted_on_the_next() {
        let mut shared = Shared::new("here", "there");
        shared.target.direct = true;
        shared.set(true, true).await;
        shared.target.copy_image(b"screenshot", false);
        shared.set(false, true).await;
        until(|| shared.local.png.lock().is_some()).await;

        let mut shared = shared.switch("on the next one", false);
        shared.target.direct = true;
        shared.set(true, true).await;
        assert_eq!(shared.paste().await, None);
        let arrived = shared.target.png.lock().clone();
        assert_eq!(arrived.as_deref(), Some(b"screenshot".as_slice()));
    }

    /// Its channel is refused while files are copied, for example.
    #[tokio::test(start_paused = true)]
    async fn a_picture_that_did_not_come_back_comes_the_next_time() {
        let mut shared = Shared::new("here", "there");
        shared.target.direct = true;
        shared.set(true, true).await;
        shared.target.copy_image(b"screenshot", false);
        shared.target.refuses.store(true, Ordering::Relaxed);
        shared.set(false, true).await;
        shared.target.transferring.notified().await;
        shared.settle().await;
        assert!(shared.local.png.lock().is_none());

        shared.target.refuses.store(false, Ordering::Relaxed);
        shared.set(true, true).await;
        shared.set(false, true).await;
        until(|| shared.local.png.lock().is_some()).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_local_copy_cancels_the_picture_coming_back() {
        let mut shared = Shared::new("here", "there");
        shared.target.direct = true;
        shared.set(true, true).await;
        let download = shared.target.transfer.lock().await;
        shared.target.copy_image(b"old", false);
        shared.set(false, true).await;
        tokio::time::timeout(
            Duration::from_secs(3),
            shared.target.transferring.notified(),
        )
        .await
        .unwrap();
        shared.local.copy("newer");
        drop(download);
        shared.settle().await;
        assert!(shared.local.png.lock().is_none());
        assert_eq!(shared.local.get().as_deref(), Some("newer"));
    }

    /// The local text goes to a target that comes up while the viewer has the focus, and none of
    /// what the target held before comes back, even when there is no text here to send.
    #[tokio::test(start_paused = true)]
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
    #[tokio::test(start_paused = true)]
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
    #[tokio::test(start_paused = true)]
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
    #[tokio::test(start_paused = true)]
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
    #[tokio::test(start_paused = true)]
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
            // Visit Controls and return, then leave for another application and come back.
            for _ in 0..2 {
                shared.set(false, true).await;
                shared.set(true, true).await;
                shared.assert(copied, "here");
            }
            assert_that!(*shared.problem.lock(), none());

            shared.set(false, true).await;
            shared.local.copy("next");
            shared.set(true, true).await;
            shared.assert("next", "next");
        }
    }

    /// The same where the question was one of the window before, so nobody saw it stand.
    #[tokio::test(start_paused = true)]
    async fn a_question_that_goes_unseen_keeps_its_text_here() {
        let shared = Shared::new("4821 5093", "old");
        drop(shared.clipboard.ask());
        shared.set(true, true).await;
        shared.assert("4821 5093", "old");
    }

    /// Neither does another computer get it, however the question ended and whichever window asked, until
    /// something else is copied.
    #[tokio::test(start_paused = true)]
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

    /// The fields of every window go through the owner of the clipboard, not through egui's own.
    #[tokio::test(start_paused = true)]
    async fn a_field_pastes_what_another_one_copied() -> googletest::Result<()> {
        use crate::clipboard::Pastes;
        use crate::picker::preview::press;
        use egui::{Event, Key, OutputCommand, PlatformOutput, RawInput};

        let local = Text::new("before");
        let clipboard = LocalClipboard::with(local.clone(), Handle::current());
        let mut output = PlatformOutput::default();
        let copy = OutputCommand::CopyText("device.example".into());
        output.commands.push(copy);
        clipboard.copy_field(&mut output);

        let context = egui::Context::default();
        context.memory_mut(|memory| memory.request_focus(egui::Id::unique("address")));
        let mut pastes = Pastes::default();
        let mut input = RawInput {
            events: vec![press(Key::Paste)],
            ..RawInput::default()
        };
        let woken = Arc::new(tokio::sync::Notify::new());
        let wake = {
            let woken = Arc::clone(&woken);
            move || woken.notify_one()
        };
        clipboard.paste_fields(&mut pastes, &context, &mut input, wake.clone());
        assert_that!(input.events, is_empty());
        woken.notified().await;

        clipboard.paste_fields(&mut pastes, &context, &mut input, wake);
        let expected = Event::Paste("device.example".into());
        assert_that!(input.events, elements_are![eq(&expected)]);
        assert_that!(local.get(), some(eq("device.example")));
        Ok(())
    }

    /// The first viewer to present may already be the second computer.
    #[tokio::test(start_paused = true)]
    async fn a_secret_before_the_first_picture_stays_here() {
        let local = Text::new("");
        local.copy_password("password");
        let clipboard = LocalClipboard::with(local.clone(), Handle::current());
        let shared = Shared::with(local, clipboard, "old", true);
        shared.set(true, true).await;
        assert_that!(shared.paste().await, some(eq(&Message::NOT_PASTED_PRIVATE)));
        shared.assert("password", "old");
    }

    /// Permission to paste a marked secret applies only to copies made after the switch.
    #[tokio::test(start_paused = true)]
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
        shared.assert("another", "third");
        assert_that!(shared.paste().await, none());
        shared.assert("another", "another");
    }

    /// A text that cannot be read as the question closes, as while another program has the clipboard open,
    /// is not sent once it can.
    #[tokio::test(start_paused = true)]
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
    #[tokio::test(start_paused = true)]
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
    #[tokio::test(start_paused = true)]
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
    #[tokio::test(start_paused = true)]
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
    #[tokio::test(start_paused = true)]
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
    #[tokio::test(start_paused = true)]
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

    #[tokio::test(start_paused = true)]
    async fn a_failed_write_after_a_restart_still_blocks_the_paste() {
        let mut shared = Shared::new("here", "there");
        shared.set(true, true).await;
        shared.target.empty();
        shared.target.session += 1;
        shared.target.limit = 2;
        shared.set(true, true).await;
        assert_that!(
            shared.paste().await,
            some(eq(&Message::NOT_PASTED_TOO_LONG))
        );
        shared.assert("here", "");
        shared.target.copy("ok");
        assert_that!(shared.paste().await, none());
        shared.assert("here", "ok");
    }

    /// A clipboard that is emptied while the session goes on stays empty.
    #[tokio::test(start_paused = true)]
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
    #[tokio::test(start_paused = true)]
    async fn the_target_is_asked_once_for_the_lost_text() {
        for (asks, after) in [(true, ""), (false, "here")] {
            let target = Text::new("");
            target.empty();
            let mut target = Target {
                session: target,
                allows: ALLOWS,
                deadline: tokio::time::Instant::now() + PASTE_PATIENCE,
            };
            let mut exchange = Exchange::new();
            exchange.here = Some(Here {
                count: 1,
                held: Some(Held::Text("here".into())),
            });
            // It is looked at before the question, and again after the answer.
            let ended = Cell::new(!asks);
            let local = Shared::new("here", "");
            let _ = exchange
                .begin(
                    Snapshot {
                        count: 1,
                        held: Held::Text("here".into()),
                    },
                    &local.share,
                    &mut target,
                    || ended.replace(true),
                    false,
                )
                .await;
            assert_that!(target.session.get(), some(eq("")));
            let held = Held::Text("here".into());
            let _ = exchange
                .begin(
                    Snapshot { count: 1, held },
                    &local.share,
                    &mut target,
                    || false,
                    false,
                )
                .await;
            assert_that!(target.session.get(), some(eq(after)));
        }
    }

    /// The shortcut belongs to the dictated sentence even if the program restores the old text before the previous reply.
    #[tokio::test(start_paused = true)]
    async fn a_paste_keeps_its_copy_while_another_write_waits() {
        for later_is_secret in [false, true] {
            let shared = Shared::new("old", "theirs").switch("there", true);
            let slow = shared.target.slow.lock().await;
            shared.set(true, true).await;
            shared.local.copy("dictated");
            let answer = shared.press(PasteShortcut::ControlV);
            shared.settle().await;
            if later_is_secret {
                shared.local.copy_password("later");
            } else {
                shared.local.copy("old");
            }
            drop(slow);
            let released = answer.await;
            assert_that!(released.is_ok(), eq(true));
            assert_that!(shared.target.get(), some(eq("dictated")));
            drop(released);
            tokio::time::sleep(LOOK_INTERVAL * 2).await;
            if later_is_secret {
                shared.assert("later", "dictated");
            } else {
                shared.assert("old", "old");
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_paste_waits_for_a_background_read_of_the_same_copy() {
        let shared = Shared::new("here", "there");
        let slow = shared.local.slow.lock().await;
        shared.set(true, true).await;
        let first = shared.press(PasteShortcut::ControlV);
        let second = shared.press(PasteShortcut::ControlV);
        shared.settle().await;
        drop(slow);
        assert_that!(first.await.is_ok(), eq(true));
        assert_that!(second.await.is_ok(), eq(true));
        shared.assert("here", "here");
    }

    #[tokio::test(start_paused = true)]
    async fn an_expired_capture_stops_waiting_for_the_reader() {
        let shared = Shared::new("here", "there");
        let _slow = shared.local.slow.lock().await;
        shared.set(true, true).await;
        let deadline = tokio::time::Instant::now() + PASTE_PATIENCE;
        let mut copy = shared.share.capture(shared.share.count(), deadline, true);
        shared.settle().await;
        tokio::time::advance(PASTE_PATIENCE).await;
        shared.settle().await;
        let closed = matches!(copy.try_recv(), Err(oneshot::error::TryRecvError::Closed));
        assert_that!(closed, eq(true));
    }

    #[tokio::test(start_paused = true)]
    async fn a_missing_local_clipboard_leaves_remote_shortcuts_alone() {
        let mut exchange = Exchange::new();
        let mut target = Target {
            session: Text::new("there"),
            allows: GuestClipboard {
                primary: false,
                ..ALLOWS
            },
            deadline: tokio::time::Instant::now() + PASTE_PATIENCE,
        };
        let _slow = target.session.slow.clone().lock_owned().await;
        let local = Shared::new("here", "");
        for shortcut in [PasteShortcut::ControlV, PasteShortcut::ShiftInsert] {
            let (send, copy) = oneshot::channel();
            let _ = send.send(Snapshot {
                count: 0,
                held: Held::Missing,
            });
            let result = exchange
                .paste(shortcut, copy, &local.share, &mut target, || false)
                .await;
            assert_that!(result.is_ok(), eq(true));
        }
        assert_that!(exchange.problem, some(eq(&NO_CLIPBOARD_HERE)));
        assert_that!(target.session.get(), some(eq("there")));
        // It is not looked at again every moment.
        assert_that!(exchange.has_seen(0), eq(true));
    }

    /// The copy can change before the task that reads it even starts.
    #[tokio::test(start_paused = true)]
    async fn a_shortcut_cannot_authorize_a_later_password() {
        let shared = Shared::new("old", "there").switch("there", true);
        shared.set(true, true).await;
        let answer = shared.press(PasteShortcut::ControlV);
        shared.local.copy_password("later");
        assert_that!(answer.await.err(), some(eq(&Message::NOT_PASTED_FAILED)));
        shared.assert("later", "old");
    }

    #[test]
    fn only_a_known_absence_of_sharing_allows_an_immediate_paste() {
        let mut state = VideoState::default();
        assert_that!(permissions(&state), none());
        state.source = "guest".into();
        assert_that!(permissions(&state), none());
        state.os_services = Some(OsServices {
            enabled: true,
            connected: true,
            clipboard: Some(false),
            ..OsServices::default()
        });
        assert_that!(permissions(&state), some(eq(GuestClipboard::default())));
        state.os_services = None;
        state.source = "physical".into();
        assert_that!(permissions(&state), some(eq(GuestClipboard::default())));
    }

    #[tokio::test(start_paused = true)]
    async fn the_first_paste_waits_for_the_clipboard_of_its_session() {
        let shared = Shared::new("here", "there");
        Usage::update(&shared.usage, true, Some(shared.target.clone()), None);
        let answer = shared.press(PasteShortcut::ControlV);
        shared.settle().await;
        shared.local.copy("later");
        shared.assert("later", "there");
        shared.set(true, true).await;
        assert_that!(answer.await.is_ok(), eq(true));
        shared.assert("later", "here");
    }

    #[tokio::test(start_paused = true)]
    async fn a_reconnect_cannot_use_an_earlier_shortcut_to_send_a_secret() {
        let mut shared = Shared::new("here", "there").switch("there", true);
        Usage::update(&shared.usage, true, Some(shared.target.clone()), None);
        shared.settle().await;
        shared.local.copy_password("secret");
        let answer = shared.press(PasteShortcut::ControlV);
        shared.settle().await;
        shared.target.session += 1;
        shared.set(true, true).await;
        assert_that!(answer.await.err(), some(eq(&Message::NOT_PASTED_FAILED)));
        shared.assert("secret", "there");
    }

    #[tokio::test(start_paused = true)]
    async fn an_expired_paste_cannot_send_a_password_when_permissions_arrive() {
        let shared = Shared::new("here", "there").switch("there", true);
        Usage::update(&shared.usage, true, Some(shared.target.clone()), None);
        shared.settle().await;
        shared.local.copy_password("secret");
        assert_that!(shared.paste().await, some(eq(&Message::NOT_PASTED_YET)));
        shared.settle().await;
        assert_that!(shared.pastes.capacity(), eq(shared.pastes.max_capacity()));
        shared.set(true, true).await;
        shared.assert("secret", "there");
    }

    #[tokio::test(start_paused = true)]
    async fn only_a_paste_on_the_target_can_send_a_password() {
        for (os, other, paste) in [
            (
                GuestOs::Windows,
                PasteShortcut::CommandV,
                PasteShortcut::ShiftInsert,
            ),
            (
                GuestOs::MacOs,
                PasteShortcut::ControlV,
                PasteShortcut::CommandV,
            ),
            (
                GuestOs::Linux,
                PasteShortcut::CommandV,
                PasteShortcut::ControlV,
            ),
        ] {
            let shared = Shared::new("here", "there").switch("there", true);
            let allows = GuestClipboard {
                os,
                primary: false,
                ..ALLOWS
            };
            Usage::update(
                &shared.usage,
                true,
                Some(shared.target.clone()),
                Some(allows),
            );
            shared.settle().await;
            shared.local.copy_password("secret");
            assert_that!(shared.press(other).await.is_ok(), eq(true));
            shared.assert("secret", "here");
            assert_that!(shared.press(paste).await.is_ok(), eq(true));
            shared.assert("secret", "secret");
        }
    }

    /// The place of a key is enough to wait for a copy, and never to send a password.
    #[tokio::test(start_paused = true)]
    async fn the_place_of_v_sends_a_text_but_no_password() {
        let shared = Shared::new("here", "there").switch("there", true);
        shared.set(true, true).await;
        shared.local.copy("text");
        let press = |is_certain| shared.press_with(PasteShortcut::ControlV, is_certain);
        assert_that!(press(false).await.is_ok(), eq(true));
        shared.assert("text", "text");

        shared.local.copy_password("secret");
        assert_that!(
            press(false).await.err(),
            some(eq(&Message::NOT_PASTED_PASSWORD))
        );
        shared.assert("secret", "text");

        shared.local.copy_password("secret");
        assert_that!(press(true).await.is_ok(), eq(true));
        shared.assert("secret", "secret");

        // Such a press leaves the note alone that a password from before the switch stays here.
        let shared = shared.switch("third", true);
        shared.set(true, true).await;
        let answer = shared.press_with(PasteShortcut::ControlV, false).await;
        assert_that!(answer.err(), some(eq(&Message::NOT_PASTED_PRIVATE)));
        shared.assert("secret", "third");
    }

    #[tokio::test(start_paused = true)]
    async fn an_unknown_system_can_receive_plain_text_but_no_password() {
        let shared = Shared::new("here", "there").switch("there", true);
        let allows = GuestClipboard {
            os: GuestOs::Unknown,
            ..ALLOWS
        };
        Usage::update(
            &shared.usage,
            true,
            Some(shared.target.clone()),
            Some(allows),
        );
        shared.settle().await;
        for shortcut in [PasteShortcut::ControlV, PasteShortcut::ShiftInsert] {
            shared.local.copy("plain");
            assert_that!(shared.press(shortcut).await.is_ok(), eq(true));
            shared.assert("plain", "plain");

            shared.local.copy_password("secret");
            let answer = shared.press(shortcut).await;
            assert_that!(answer.err(), some(eq(&Message::NOT_PASTED_PASSWORD)));
            // A second paste uses the target's own copy.
            assert_that!(shared.press(shortcut).await.is_ok(), eq(true));
            shared.assert("secret", "plain");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn shift_insert_requires_a_confirmed_primary_selection() {
        let shared = Shared::new("here", "there").switch("there", true);
        let regular = GuestClipboard {
            primary: false,
            ..ALLOWS
        };
        Usage::update(
            &shared.usage,
            true,
            Some(shared.target.clone()),
            Some(regular),
        );
        shared.settle().await;
        shared.local.copy_password("secret");
        let answer = shared.press(PasteShortcut::ShiftInsert);
        assert_that!(answer.await.err(), some(eq(&Message::NOT_PASTED_PRIMARY)));
        shared.assert("secret", "here");
        shared.set(true, true).await;
        let answer = shared.press(PasteShortcut::ShiftInsert);
        assert_that!(answer.await.is_ok(), eq(true));
        shared.assert("secret", "secret");
    }

    #[tokio::test(start_paused = true)]
    async fn a_lost_reply_does_not_hold_up_the_next_paste() {
        let shared = Shared::new("here", "there");
        let slow = shared.target.slow.lock().await;
        shared.set(true, true).await;
        tokio::time::sleep(PASTE_PATIENCE).await;
        shared.local.copy("next");
        let answer = shared.press(PasteShortcut::ControlV);
        shared.settle().await;
        shared.assert("next", "next");
        drop(slow);
        assert_that!(answer.await.is_ok(), eq(true));
    }

    /// A program can copy and paste without the viewer losing focus.
    #[tokio::test(start_paused = true)]
    async fn a_paste_waits_for_the_text_before_it() {
        let shared = Shared::new("old", "theirs");
        shared.set(true, true).await;
        for text in ["dictated", "old", "dictated again"] {
            shared.local.copy(text);
            assert_that!(shared.paste().await, none());
            shared.assert(text, text);
        }
        // Without a paste, it goes at once too.
        shared.local.copy("for the menu");
        tokio::time::sleep(LOOK_INTERVAL * 2).await;
        shared.assert("for the menu", "for the menu");
    }

    /// The first paste after the viewer got the focus waits as well.
    #[tokio::test(start_paused = true)]
    async fn a_paste_waits_as_the_viewer_gets_the_focus() {
        let shared = Shared::new("here", "theirs");
        shared.set(false, true).await;
        let slow = Arc::clone(&shared.target.slow).lock_owned().await;
        shared.set(true, true).await;
        let answer = async {
            tokio::time::sleep(PASTE_PATIENCE / 2).await;
            drop(slow);
        };
        let (pasted, ()) = tokio::join!(shared.paste(), answer);
        assert_that!(pasted, none());
    }

    /// A timeout cancels the paste and the next paste can use the completed transfer.
    #[tokio::test(start_paused = true)]
    async fn a_paste_is_left_out_while_its_text_is_on_its_way() {
        let shared = Shared::new("here", "theirs");
        shared.set(true, true).await;
        let slow = Arc::clone(&shared.target.slow).lock_owned().await;
        shared.local.copy("dictated");
        let pressed = tokio::time::Instant::now();
        assert_that!(shared.paste().await, some(eq(&Message::NOT_PASTED_YET)));
        assert_that!(pressed.elapsed(), eq(PASTE_PATIENCE));
        drop(slow);
        assert_that!(shared.paste().await, none());
        shared.assert("dictated", "dictated");
    }

    /// The key can arrive before the clipboard watcher sees a change.
    #[tokio::test(start_paused = true)]
    async fn a_paste_reads_even_before_the_copy_notification() {
        let shared = Shared::new("here", "old");
        shared.set(true, true).await;
        *shared.local.content.lock() = Some("dictated".into());
        assert_that!(shared.paste().await, none());
        shared.assert("dictated", "dictated");
        shared.local.secret.store(true, Ordering::Relaxed);
        assert_that!(
            shared.paste().await,
            some(eq(&Message::NOT_PASTED_PASSWORD))
        );
    }

    /// The local clipboard can change while the other computer answers a read on focus loss.
    #[tokio::test(start_paused = true)]
    async fn a_copy_during_a_remote_read_wins() {
        let shared = Shared::new("here", "old");
        shared.set(true, true).await;
        shared.target.copy("there");
        let slow = shared.target.slow.lock().await;
        shared.set(false, true).await;
        shared.local.copy("later");
        drop(slow);
        shared.settle().await;
        shared.assert("later", "there");
        shared.set(true, true).await;
        shared.assert("later", "later");
    }

    /// Recovering a local read must not send the old text over a newer remote copy.
    #[tokio::test(start_paused = true)]
    async fn a_failed_read_is_not_a_copy() {
        let shared = Shared::new("here", "old");
        shared.set(true, true).await;
        shared.target.copy("there");
        let text = shared.local.content.lock().take();
        assert_that!(shared.paste().await, some(eq(&Message::NOT_PASTED_FAILED)));
        *shared.local.content.lock() = text;
        assert_that!(shared.paste().await, none());
        shared.assert("here", "there");
        shared.set(false, true).await;
        shared.assert("there", "there");
    }

    /// The same paste after a failed transfer must try the write again.
    #[tokio::test(start_paused = true)]
    async fn a_failed_write_never_releases_the_paste() {
        let shared = Shared::new("here", "old");
        shared.set(true, true).await;
        shared.local.copy("new");
        *shared.target.content.lock() = None;
        for _ in 0..2 {
            assert_that!(shared.paste().await, some(eq(&Message::NOT_PASTED_FAILED)));
        }
        shared.target.copy("here");
        assert_that!(shared.paste().await, none());
        shared.assert("new", "new");
    }

    /// Even with permission, a marked secret waits for a paste and yields to a later remote copy.
    #[tokio::test(start_paused = true)]
    async fn a_secret_never_goes_by_itself() {
        let shared = Shared::new("here", "old").switch("there", true);
        shared.set(true, true).await;
        shared.local.copy_password("secret");
        tokio::time::sleep(LOOK_INTERVAL * 2).await;
        shared.assert("secret", "here");
        shared.target.copy("newer");
        for _ in 0..2 {
            assert_that!(shared.paste().await, none());
            shared.assert("secret", "newer");
        }
        shared.set(false, true).await;
        shared.assert("newer", "newer");
    }

    /// Copying the same text again is still a new copy.
    #[tokio::test(start_paused = true)]
    async fn a_repeated_copy_can_replace_a_remote_copy() {
        let shared = Shared::new("here", "old");
        shared.set(true, true).await;
        shared.target.copy("there");
        assert_that!(shared.paste().await, none());
        shared.assert("here", "there");
        shared.local.copy("here");
        assert_that!(shared.paste().await, none());
        shared.assert("here", "here");
    }

    /// A withheld copy costs one paste unless the target has a newer copy.
    #[tokio::test(start_paused = true)]
    async fn a_paste_of_what_stays_here_is_left_out_once() {
        let mut shared = Shared::new("", "old");
        shared.target.limit = 8;
        shared.set(true, true).await;
        let copies: [(&dyn Fn(), Message); 3] = [
            (
                &|| shared.local.copy_password("password"),
                Message::NOT_PASTED_PASSWORD,
            ),
            (
                &|| shared.local.copy("a long one here"),
                Message::NOT_PASTED_TOO_LONG,
            ),
            // A file selection offers no text.
            (&|| shared.local.copy(""), Message::NOT_PASTED_KIND),
        ];
        for ((copy, message), newer) in copies.into_iter().zip(["one", "two", "three"]) {
            copy();
            let pressed = tokio::time::Instant::now();
            assert_that!(shared.paste().await, some(eq(&message)));
            assert_that!(pressed.elapsed(), lt(PASTE_PATIENCE));
            assert_that!(shared.paste().await, none());

            copy();
            tokio::time::sleep(LOOK_INTERVAL * 2).await;
            shared.target.copy(newer);
            assert_that!(shared.paste().await, none());
        }
    }

    /// The last copy counts while the viewer has the focus too, whichever side made it.
    #[tokio::test(start_paused = true)]
    async fn the_last_copy_counts() {
        let shared = Shared::new("here", "old");
        shared.set(true, true).await;
        shared.target.copy("copied there");
        shared.local.copy("copied here later");
        shared.set(false, true).await;
        // The viewer had no time to look.
        shared.assert("copied here later", "copied there");
        shared.set(true, true).await;
        shared.assert("copied here later", "copied here later");

        shared.target.copy("copied there last");
        shared.set(false, true).await;
        shared.assert("copied there last", "copied there last");
    }

    /// What could not be read when the focus left comes back the next time.
    #[tokio::test(start_paused = true)]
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
