//! This computer's clipboard, which one owner keeps for the life of the app.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use jetkvm_desktop_clipboard::{Captured, Changes, Clipboard, Error, Held as Read, Kind, Received};
use tokio::runtime::Handle;
use tokio::sync::{Mutex, oneshot, watch};
use tokio::task::block_in_place;
use tokio::time::{Instant, timeout_at};

pub use fields::Pastes;

/// Retry a busy clipboard, but leave a different copy for the next read.
const RETRIES: u32 = 3;
const RETRY: Duration = Duration::from_millis(30);

/// What a clipboard says it holds.
#[derive(Clone, PartialEq, Eq)]
pub enum Held {
    /// Nothing at all, not even a picture or files.
    Nothing,
    /// Something that is not shared, such as files.
    Other,
    /// An unmarked picture at the snapshot's count.
    Picture,
    /// A picture received from another computer.
    ReceivedPicture,
    /// The two clipboard calls carry only plain text.
    Text(String),
    /// A text that has formatting too.
    Formatted(String),
    /// A marked password that the user allows a paste shortcut to send.
    Secret(String),
    /// Text that no computer gets.
    Kept,
    /// A text that is too long for the clipboard calls.
    TooLarge,
    /// A password, which it keeps to itself.
    Withheld,
    /// What could not be read, and may be a password.
    Unknown,
    /// The desktop has no clipboard for this app.
    Missing,
}

impl Held {
    /// Returns what kind of copy this is if it goes over whole, on a channel of its own.
    pub fn whole(&self) -> Option<Kind> {
        match self {
            Self::Picture => Some(Kind::Picture),
            Self::Formatted(_) | Self::TooLarge => Some(Kind::Text),
            _ => None,
        }
    }
}

/// Why a copy does not go over whole.
pub enum Unsent {
    /// It is not to be had now: something else was copied, a question stands, or the program that
    /// it is from does not hand it over.
    Gone,
    /// It is larger than what crosses the connection, however often it is tried.
    TooLarge,
}

/// The clipboard as the system has it.
pub trait System: Send + 'static {
    /// The shortcut needs the change count even while a read waits for the owner.
    fn counter(&self) -> Arc<dyn Fn() -> u64 + Send + Sync>;

    /// Returns what it holds, of a secret only that there is one unless `secrets` are wanted too.
    fn read(&mut self, secrets: bool) -> impl Future<Output = Result<Held, Error>> + Send;

    /// Puts `content` there.
    fn put(&mut self, content: &str) -> Result<(), Error>;

    type Received: Send;

    /// Fetches a copy whole and independently, so that text can be read while its owner responds.
    ///
    /// It gives `None` where what is there has no copy of this `kind` that is small enough to cross.
    fn whole_reader(
        &self,
        kind: Kind,
    ) -> impl FnOnce(u64) -> Result<Option<Vec<u8>>, Error> + Send + 'static;

    fn receive(kind: Kind, bytes: Vec<u8>) -> Result<Self::Received, Error>;

    fn put_whole(&mut self, copy: Self::Received, count: u64) -> Result<Option<u64>, Error>;
}

/// The owner of this computer's clipboard, whichever computer the viewer is for.
///
/// Text copied for a viewer prompt stays here across switches until the next copy.
/// It waits for the program that the content is from, for seconds if that hangs, so only tasks use it.
pub struct LocalClipboard<S = Desktop> {
    kept: Arc<Mutex<Kept<S>>>,
    count: Arc<dyn Fn() -> u64 + Send + Sync>,
    notes: watch::Sender<Notes>,
    runtime: Handle,
}

/// The clipboard, and the content on it that stays here.
struct Kept<S> {
    system: S,
    content: Option<String>,
    /// Where a copy that is known only by its count is from.
    whole: Option<(u64, Origin)>,
}

#[derive(Clone, Copy)]
enum Origin {
    Prompt,
    Remote,
}

/// What the next look at the clipboard has to know.
#[derive(Debug, Clone, Copy, Default)]
struct Notes {
    /// How many questions stand, during which nothing is shared.
    questions: usize,
    /// What of that which the clipboard holds stays here.
    keeps: Keeps,
    /// How often [`Self::keeps`] was set, which tells whether a look has seen the last time.
    count: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
enum Keeps {
    /// Only what stayed here before.
    #[default]
    Before,
    Secrets,
    Everything,
}

impl Notes {
    fn keep(&mut self, what: Keeps) {
        self.keeps = self.keeps.max(what);
        self.count += 1;
    }
}

impl LocalClipboard {
    pub fn new(runtime: Handle) -> Self {
        Self::with(Desktop::default(), runtime)
    }

    /// Lets go of it as the app ends, for the system to keep a text that came from a computer.
    pub async fn close(&self) {
        self.kept.lock().await.system.opened = None;
    }
}

impl<S> Clone for LocalClipboard<S> {
    fn clone(&self) -> Self {
        Self {
            kept: Arc::clone(&self.kept),
            count: Arc::clone(&self.count),
            notes: self.notes.clone(),
            runtime: self.runtime.clone(),
        }
    }
}

impl<S: System> LocalClipboard<S> {
    pub fn with(system: S, runtime: Handle) -> Self {
        let kept = Kept {
            system,
            content: None,
            whole: None,
        };
        Self {
            count: kept.system.counter(),
            kept: Arc::new(Mutex::new(kept)),
            notes: watch::Sender::default(),
            runtime,
        }
    }

    /// Only secrets copied after this computer becomes active may be shared with it.
    pub fn share(&self, secrets: bool) -> Share<S> {
        if secrets {
            self.notes.send_modify(|notes| notes.keep(Keeps::Secrets));
        }
        self.look();
        Share {
            clipboard: self.clone(),
            notes: self.notes.subscribe(),
            secrets,
        }
    }

    /// Notes that the viewer asks for a code or a password, until this is dropped.
    pub fn ask(&self) -> Asked<S> {
        self.notes.send_modify(|notes| notes.questions += 1);
        Asked(self.clone())
    }

    /// Has a look now, before the user copies something else.
    fn look(&self) {
        let clipboard = self.clone();
        self.runtime.spawn(async move {
            clipboard.read(false).await;
        });
    }

    async fn read(&self, secrets: bool) -> Snapshot {
        let mut kept = self.kept.lock().await;
        let count = (self.count)();
        let held = self.read_held(&mut kept, count, secrets).await;
        Snapshot { count, held }
    }

    async fn read_held(&self, kept: &mut Kept<S>, copy: u64, secrets: bool) -> Held {
        let Notes {
            keeps,
            count,
            questions,
        } = *self.notes.borrow();
        let read_secrets = secrets || keeps != Keeps::Before;
        let read = kept.system.read(read_secrets).await;
        let held = read.unwrap_or_else(|err| {
            let reason = crate::connection::error_chain(&err);
            tracing::warn!(%reason, "reading the clipboard on this computer failed");
            if matches!(err, Error::Unavailable(_)) {
                Held::Missing
            } else {
                Held::Unknown
            }
        });
        let content = match &held {
            // The next look decides what stays here.
            Held::Unknown | Held::Missing => return held,
            Held::Text(content) | Held::Formatted(content) | Held::Secret(content) => Some(content),
            Held::Nothing
            | Held::Other
            | Held::Picture
            | Held::ReceivedPicture
            | Held::Kept
            | Held::TooLarge
            | Held::Withheld => None,
        };
        let stays = match keeps {
            Keeps::Everything => true,
            Keeps::Secrets if matches!(held, Held::Secret(_)) => true,
            Keeps::Secrets | Keeps::Before => kept.content.as_ref() == content,
        };
        let whole = if matches!(held, Held::Picture | Held::TooLarge) {
            if keeps == Keeps::Everything || questions > 0 {
                // The first read can open the desktop clipboard and establish its count.
                Some(((self.count)(), Origin::Prompt))
            } else {
                kept.whole.filter(|(count, _)| *count == copy)
            }
        } else {
            None
        };
        kept.whole = whole;
        kept.content = content.filter(|_| stays).cloned();
        self.notes.send_if_modified(|notes| {
            if notes.count == count {
                notes.keeps = Keeps::Before;
            }
            false
        });
        match held {
            Held::Text(_) | Held::Formatted(_) | Held::Secret(_) if stays => Held::Kept,
            Held::Picture | Held::TooLarge => match whole.map(|(_, origin)| origin) {
                Some(Origin::Prompt) => Held::Kept,
                Some(Origin::Remote) => Held::ReceivedPicture,
                None => held,
            },
            Held::Secret(_) if secrets => held,
            Held::Secret(_) => Held::Withheld,
            held => held,
        }
    }
}

/// A question that stands in the viewer, for whose answer the user may copy something.
pub struct Asked<S: System = Desktop>(LocalClipboard<S>);

impl<S: System> Drop for Asked<S> {
    fn drop(&mut self) {
        let Self(clipboard) = self;
        clipboard.notes.send_modify(|notes| {
            notes.questions -= 1;
            notes.keep(Keeps::Everything);
        });
        clipboard.look();
    }
}

/// The change count belongs to the start of the read so a later copy still gets noticed.
pub struct Snapshot {
    pub count: u64,
    pub held: Held,
}

/// The clipboard as it is shared with one computer.
pub struct Share<S = Desktop> {
    clipboard: LocalClipboard<S>,
    notes: watch::Receiver<Notes>,
    secrets: bool,
}

impl<S: System> Share<S> {
    /// Returns what can be shared, keeping a mark on secrets even with permission to paste them.
    pub async fn read(&self) -> Snapshot {
        self.clipboard.read(self.secrets).await
    }

    /// Pin the copy at the key press and read it independently of outstanding transfers.
    pub fn capture(&self, count: u64, deadline: Instant) -> oneshot::Receiver<Snapshot> {
        let (send, receive) = oneshot::channel();
        let clipboard = self.clipboard.clone();
        let secrets = self.secrets;
        self.clipboard.runtime.spawn(async move {
            let Ok(mut kept) = timeout_at(deadline, clipboard.kept.lock()).await else {
                return;
            };
            if send.is_closed() || (clipboard.count)() != count {
                return;
            }
            let held = clipboard.read_held(&mut kept, count, secrets).await;
            if (clipboard.count)() == count {
                let _ = send.send(Snapshot { count, held });
            }
        });
        receive
    }

    /// Returns the copy at `count` as it goes over whole.
    pub async fn whole(&self, kind: Kind, count: u64) -> Result<Vec<u8>, Unsent> {
        let mut questions = self.questions();
        let capture = {
            let kept = self.clipboard.kept.lock().await;
            if questions.stand() || kept.whole.is_some_and(|(copy, _)| copy == count) {
                return Err(Unsent::Gone);
            }
            kept.system.whole_reader(kind)
        };
        let current = Arc::clone(&self.clipboard.count);
        let captured = tokio::task::spawn_blocking(move || {
            let copy = capture(count);
            (!questions.has_changed() && current() == count).then_some(copy)
        });
        match captured.await {
            Ok(Some(Ok(Some(copy)))) => Ok(copy),
            // What is still there at this count has no copy of this kind that fits.
            Ok(Some(Ok(None) | Err(Error::PictureTooLarge))) => Err(Unsent::TooLarge),
            _ => Err(Unsent::Gone),
        }
    }

    /// Puts a copy from another computer on the clipboard, unless something else was copied since
    /// `count`, and returns the count of that write.
    ///
    /// Nothing waits after the write, so whoever asked for it always learns its count.
    pub async fn put_whole(
        &self,
        kind: Kind,
        bytes: Vec<u8>,
        count: u64,
    ) -> Result<Option<u64>, Error> {
        let mut questions = self.questions();
        if questions.stand() {
            return Ok(None);
        }
        let copy = match kind {
            // Only a picture takes long to check.
            Kind::Picture => tokio::task::spawn_blocking(move || S::receive(kind, bytes))
                .await
                .map_err(|_| Error::Changed)??,
            Kind::Text => S::receive(kind, bytes)?,
        };
        let mut kept = self.clipboard.kept.lock().await;
        if questions.has_changed() {
            return Ok(None);
        }
        let written = kept.system.put_whole(copy, count)?;
        kept.whole = written
            .filter(|_| kind == Kind::Picture)
            .map(|written| (written, Origin::Remote));
        Ok(written)
    }

    pub async fn changed_since(&self, count: u64) {
        while self.count() == count {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    pub fn count(&self) -> u64 {
        (self.clipboard.count)()
    }

    /// Returns what tells of each question that the viewer begins or ends to ask.
    pub fn questions(&self) -> Questions {
        Questions(self.notes.clone())
    }
}

/// Tells whether the viewer asks something, during which neither side gets anything.
#[derive(Clone)]
pub struct Questions(watch::Receiver<Notes>);

impl Questions {
    /// Waits until a question begins or ends.
    pub async fn changed(&mut self) {
        let Self(notes) = self;
        // Without the clipboard, no question ever changes anything.
        if notes.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }

    pub fn has_changed(&self) -> bool {
        let Self(notes) = self;
        notes.has_changed().unwrap_or(false)
    }

    /// Returns whether one stands, from which on [`Self::changed`] counts.
    pub fn stand(&mut self) -> bool {
        let Self(notes) = self;
        notes.borrow_and_update().questions > 0
    }
}

/// The clipboard of the desktop, opened the first time that it is used.
#[derive(Default)]
pub struct Desktop {
    opened: Option<Clipboard>,
    changes: Arc<OnceLock<Changes>>,
}

impl Desktop {
    fn open(&mut self) -> Result<&mut Clipboard, Error> {
        if let Some(ref mut clipboard) = self.opened {
            return Ok(clipboard);
        }
        let clipboard = Clipboard::open()?;
        let _ = self.changes.set(clipboard.watch()?);
        Ok(self.opened.insert(clipboard))
    }
}

impl System for Desktop {
    fn counter(&self) -> Arc<dyn Fn() -> u64 + Send + Sync> {
        let changes = Arc::clone(&self.changes);
        Arc::new(move || changes.get().map_or(0, Changes::count))
    }

    async fn read(&mut self, secrets: bool) -> Result<Held, Error> {
        let mut retries = 0..RETRIES;
        loop {
            let held = match block_in_place(|| self.open()?.read(secrets)) {
                Err(err)
                    if !matches!(err, Error::Unavailable(_) | Error::Changed)
                        && retries.next().is_some() =>
                {
                    tokio::time::sleep(RETRY).await;
                    continue;
                }
                held => held?,
            };
            return Ok(match held {
                Read::Nothing => Held::Nothing,
                Read::Other => Held::Other,
                Read::Picture => Held::Picture,
                Read::Text(plain) => Held::Text(plain),
                Read::Formatted(plain) => Held::Formatted(plain),
                Read::Secret(Some(plain)) => Held::Secret(plain),
                Read::Secret(None) => Held::Withheld,
                Read::TooLarge(_) => Held::TooLarge,
            });
        }
    }

    fn put(&mut self, content: &str) -> Result<(), Error> {
        block_in_place(|| self.open()?.copy(content))
    }

    type Received = Received;

    fn whole_reader(
        &self,
        kind: Kind,
    ) -> impl FnOnce(u64) -> Result<Option<Vec<u8>>, Error> + Send + 'static {
        let changes = Arc::clone(&self.changes);
        move |count| {
            let changes = changes.get().ok_or(Error::Changed)?;
            Clipboard::open()?
                .capture(kind, changes, count)?
                .map(Captured::into_bytes)
                .transpose()
        }
    }

    fn receive(kind: Kind, bytes: Vec<u8>) -> Result<Received, Error> {
        Received::from_bytes(kind, &bytes)
    }

    fn put_whole(&mut self, copy: Received, count: u64) -> Result<Option<u64>, Error> {
        block_in_place(|| {
            self.open()?;
            let changes = self.changes.get().ok_or(Error::Changed)?;
            if changes.count() != count {
                return Ok(None);
            }
            self.opened
                .as_mut()
                .ok_or(Error::Changed)?
                .copy_whole(copy)?;
            // Linux reports our write on the clipboard watcher's connection.
            let until = std::time::Instant::now() + RETRY * RETRIES;
            while changes.count() == count && std::time::Instant::now() < until {
                std::thread::sleep(Duration::from_millis(1));
            }
            let written = changes.count();
            Ok((written != count).then_some(written))
        })
    }
}

/// A window keeps each paste and the keys behind it until the clipboard owner answers.
pub struct Fields {
    pub input: egui_winit::State,
    pastes: Pastes,
}

impl Fields {
    pub fn new(mut input: egui_winit::State) -> Self {
        // It would wait for the clipboard owner on the thread that draws the picture.
        input.set_clipboard_shortcuts(false);
        Self {
            input,
            pastes: Pastes::default(),
        }
    }

    pub fn on_event(
        &mut self,
        clipboard: &LocalClipboard,
        window: &winit::window::Window,
        event: &winit::event::WindowEvent,
        proxy: &crate::WindowProxy,
    ) -> bool {
        let start = self.input.egui_input().events.len();
        let response = self.input.on_window_event(window, event);
        let context = self.input.egui_ctx().clone();
        let events = &mut self.input.egui_input_mut().events;
        self.pastes.translate(&context, events, start, |send| {
            let proxy = proxy.clone();
            clipboard.paste(send, move || proxy.tell(crate::UserEvent::Redraw));
        });
        response.repaint
    }

    pub fn take(&mut self, window: &winit::window::Window) -> egui::RawInput {
        let context = self.input.egui_ctx().clone();
        self.pastes.deliver(&context, self.input.egui_input_mut());
        self.input.take_egui_input(window)
    }
}

mod fields {
    use std::collections::VecDeque;

    use super::{Held, LocalClipboard, System};
    use egui::{Event, Key, accesskit};
    use tokio::sync::oneshot;

    #[derive(Default)]
    pub struct Pastes(VecDeque<Paste>);

    struct Paste {
        field: egui::Id,
        text: oneshot::Receiver<String>,
        following: Vec<Event>,
    }

    fn moves_focus(event: &Event) -> bool {
        matches!(
            event,
            Event::PointerButton { pressed: true, .. }
                | Event::Key {
                    key: Key::Tab | Key::Escape,
                    pressed: true,
                    ..
                }
                | Event::AccessKitActionRequest(accesskit::ActionRequest {
                    action: accesskit::Action::Focus,
                    ..
                })
        )
    }

    impl Pastes {
        pub fn translate(
            &mut self,
            context: &egui::Context,
            events: &mut Vec<Event>,
            start: usize,
            mut read: impl FnMut(oneshot::Sender<String>),
        ) {
            let mut index = start;
            while let Some(event) = events.get_mut(index) {
                match shortcut(event) {
                    Some(Shortcut::Paste) => {
                        events.remove(index);
                        if let Some(send) = self.begin(context) {
                            read(send);
                        }
                        continue;
                    }
                    Some(Shortcut::Copy) => *event = Event::Copy,
                    Some(Shortcut::Cut) => *event = Event::Cut,
                    None => {}
                }

                if let Some(paste) = self.0.back_mut() {
                    if matches!(event, Event::WindowFocused(false))
                        || !context.memory(|memory| memory.has_focus(paste.field))
                    {
                        self.0.clear();
                    } else if !moves_focus(event)
                        && matches!(
                            event,
                            Event::Key { .. }
                                | Event::Text(_)
                                | Event::Ime(_)
                                | Event::Cut
                                | Event::Copy
                        )
                    {
                        let event = events.remove(index);
                        if paste.following.len() < 1024 {
                            paste.following.push(event);
                        } else {
                            tracing::warn!("too many keys waiting for a paste");
                        }
                        continue;
                    }
                }
                index += 1;
            }
        }

        fn begin(&mut self, context: &egui::Context) -> Option<oneshot::Sender<String>> {
            let field = context.memory(egui::Memory::focused)?;
            // A held shortcut must not start a thread for every repeat while the owner stalls.
            if self.0.len() == 16 {
                tracing::warn!("too many pending pastes");
                return None;
            }
            let (send, text) = oneshot::channel();
            self.0.push_back(Paste {
                field,
                text,
                following: Vec::new(),
            });
            Some(send)
        }

        pub fn deliver(&mut self, context: &egui::Context, input: &mut egui::RawInput) {
            while let Some(paste) = self.0.front_mut() {
                if !input.focused || !context.memory(|memory| memory.has_focus(paste.field)) {
                    self.0.pop_front();
                    continue;
                }
                // Give egui a pass to settle focus changes before handing it a password.
                if input.events.iter().any(moves_focus) {
                    context.request_repaint();
                    break;
                }
                match paste.text.try_recv() {
                    Ok(text) => {
                        input.events.push(Event::Paste(text));
                        input.events.append(&mut paste.following);
                    }
                    Err(oneshot::error::TryRecvError::Empty) => break,
                    // Enter must never submit the old text after a failed paste.
                    Err(oneshot::error::TryRecvError::Closed) => {}
                }
                self.0.pop_front();
            }
        }
    }

    enum Shortcut {
        Cut,
        Copy,
        Paste,
    }

    /// Keep egui's layout mapping, including its physical key for non-Latin layouts.
    fn shortcut(event: &Event) -> Option<Shortcut> {
        let Event::Key {
            key,
            modifiers,
            pressed: true,
            ..
        } = event
        else {
            return None;
        };
        match (key, modifiers.command_only()) {
            (Key::Cut, _) | (Key::X, true) => Some(Shortcut::Cut),
            (Key::Copy, _) | (Key::C, true) => Some(Shortcut::Copy),
            (Key::Paste, _) | (Key::V, true) => Some(Shortcut::Paste),
            (Key::Insert, _) if modifiers.shift_only() => Some(Shortcut::Paste),
            _ => None,
        }
    }

    impl<S: System> LocalClipboard<S> {
        pub fn paste_fields(
            &self,
            pastes: &mut Pastes,
            context: &egui::Context,
            input: &mut egui::RawInput,
            wake: impl FnOnce() + Clone + Send + 'static,
        ) {
            pastes.translate(context, &mut input.events, 0, |send| {
                self.paste(send, wake.clone());
            });
            pastes.deliver(context, input);
        }

        /// A paste into the viewer itself can include a marked password.
        pub(super) fn paste(
            &self,
            send: oneshot::Sender<String>,
            wake: impl FnOnce() + Send + 'static,
        ) {
            let clipboard = self.clone();
            self.runtime.spawn(async move {
                let held = clipboard.kept.lock().await.system.read(true).await;
                match held {
                    Ok(Held::Text(text) | Held::Formatted(text) | Held::Secret(text)) => {
                        let _ = send.send(text.replace("\r\n", "\n"));
                    }
                    _ => drop(send),
                }
                wake();
            });
        }

        pub fn copy_field(&self, output: &mut egui::PlatformOutput) {
            output.commands.retain(|command| {
                let egui::OutputCommand::CopyText(text) = command else {
                    return true;
                };
                let clipboard = self.clone();
                let text = text.clone();
                self.runtime.spawn(async move {
                    let mut kept = clipboard.kept.lock().await;
                    if let Err(err) = kept.system.put(&text) {
                        tracing::debug!(%err, "copying from a field failed");
                    }
                });
                false
            });
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::picker::preview::press;
        use googletest::prelude::*;

        #[gtest]
        fn enter_waits_for_the_paste_even_across_frames() {
            let context = egui::Context::default();
            context.memory_mut(|memory| memory.request_focus(egui::Id::unique("address")));
            let mut pastes = Pastes::default();
            let mut input = egui::RawInput::default();
            for succeeds in [true, false] {
                input.events.push(press(Key::Paste));
                {
                    let mut send = None;
                    pastes.translate(&context, &mut input.events, 0, |request| {
                        send = Some(request);
                    });
                    for event in [Event::Text("x".into()), press(Key::Enter)] {
                        input.events.push(event);
                        pastes.translate(&context, &mut input.events, 0, |_| {
                            panic!("a key behind the paste started another read");
                        });
                        pastes.deliver(&context, &mut input);
                        expect_that!(input.events, is_empty());
                    }

                    if succeeds {
                        send.unwrap().send("new".into()).unwrap();
                    }
                }
                pastes.deliver(&context, &mut input);
                if succeeds {
                    expect_that!(
                        input.events,
                        elements_are![
                            eq(&Event::Paste("new".into())),
                            eq(&Event::Text("x".into())),
                            eq(&press(Key::Enter))
                        ]
                    );
                    input.events.clear();
                } else {
                    expect_that!(input.events, is_empty());
                }
            }
        }

        #[gtest]
        fn a_late_password_cannot_land_in_another_field() {
            let context = egui::Context::default();
            let field = egui::Id::unique("prompt");
            let mut pastes = Pastes::default();
            let mut input = egui::RawInput::default();
            for focused in [false, true] {
                context.memory_mut(|memory| memory.request_focus(field));
                input.events.push(press(Key::Paste));
                pastes.translate(&context, &mut input.events, 0, |send| {
                    send.send("private".into()).unwrap();
                });
                input.focused = focused;
                if focused {
                    context.memory_mut(|memory| memory.request_focus(egui::Id::unique("address")));
                }
                pastes.deliver(&context, &mut input);
                expect_that!(input.events.is_empty(), eq(true));
                expect_that!(pastes.0.is_empty(), eq(true));
            }
        }

        #[gtest]
        fn a_screen_reader_can_move_focus_before_a_paste_and_enter_arrive() {
            let context = egui::Context::default();
            context.enable_accesskit();
            let address = egui::Id::unique("address");
            let mut list_row = None;
            let mut text = String::new();
            let mut output = context.run_ui(egui::RawInput::default(), |ui| {
                ui.add(egui::TextEdit::singleline(&mut text).id(address));
                list_row = Some(ui.button("Connect").id);
            });
            output.textures_delta.clear();
            context.memory_mut(|memory| memory.request_focus(address));

            let mut pastes = Pastes::default();
            let mut input = egui::RawInput {
                events: vec![press(Key::Paste), press(Key::Enter)],
                ..egui::RawInput::default()
            };
            pastes.translate(&context, &mut input.events, 0, |send| {
                send.send("device.example".into()).unwrap();
            });
            let list_row = list_row.unwrap();
            let focus = Event::AccessKitActionRequest(accesskit::ActionRequest {
                action: accesskit::Action::Focus,
                target_tree: accesskit::TreeId::ROOT,
                target_node: list_row.accesskit_id(),
                data: None,
            });
            input.events.push(focus.clone());
            pastes.deliver(&context, &mut input);
            assert_that!(input.events, elements_are![eq(&focus)]);
            let mut opened = false;
            let mut output = context.run_ui(input.take(), |ui| {
                ui.add(egui::TextEdit::singleline(&mut text).id(address));
                opened |= ui.button("Connect").clicked();
            });
            output.textures_delta.clear();
            assert_that!(context.memory(egui::Memory::focused), some(eq(list_row)));
            pastes.deliver(&context, &mut input);
            expect_that!(input.events, is_empty());
            expect_that!(text.as_str(), eq(""));
            expect_that!(opened, eq(false));
        }
    }
}
