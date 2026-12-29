//! This computer's clipboard, which one owner keeps for the life of the app.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

#[cfg(target_os = "linux")]
use jetkvm_desktop_clipboard::window;
use jetkvm_desktop_clipboard::{Changes, Clipboard, Error, Held as Read, Version};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use tokio::runtime::Handle;
use tokio::sync::{Mutex, oneshot, watch};
use tokio::task::block_in_place;
use tokio::time::{Instant, timeout_at};

#[cfg(target_os = "linux")]
pub use fields::Pastes;

/// Retry a busy clipboard, but leave a different copy for the next read.
const RETRIES: usize = 3;
const RETRY: Duration = Duration::from_millis(30);

/// What a clipboard says it holds.
#[derive(Clone, PartialEq, Eq)]
pub enum Held {
    /// Nothing at all, not even a picture or files.
    Nothing,
    /// Something that is not shared, such as files.
    Other,
    /// The two clipboard calls carry only plain text.
    Text(String),
    /// A marked password that the user allows a paste shortcut to send.
    Secret(String),
    /// Text that no computer gets.
    Kept,
    /// The copy is too large to share.
    TooLarge,
    /// A password, with a fingerprint when the viewer could read it.
    Withheld(Option<u64>),
    /// What could not be read, and may be a password.
    Unknown,
    /// The desktop has no clipboard for this app.
    Missing,
}

/// The clipboard as the system has it.
pub trait System: Send + 'static {
    /// The shortcut needs the version even while a read waits for the owner.
    fn counter(&self) -> Arc<dyn Fn() -> Version + Send + Sync>;

    /// Returns what it holds, of a secret only that there is one unless `secrets` are wanted too.
    fn read(&mut self, secrets: bool) -> impl Future<Output = Result<Held, Error>> + Send;

    /// Replaces the copy at `version` and returns the new version if the system confirms it.
    fn put(&mut self, content: &str, version: Version) -> Result<Option<Version>, Error>;
}

cfg_select! {
    target_os = "linux" => {
        type WindowClipboard = window::Clipboard;
    }
    _ => {
        #[derive(Clone)]
        enum WindowClipboard {}
    }
}

/// The owner of this computer's clipboard, whichever computer the viewer is for.
///
/// Text copied for a viewer prompt stays here across switches until the next copy.
/// It waits for the program that the content is from, for seconds if that hangs, so only tasks use it.
pub struct LocalClipboard<S = Backend> {
    kept: Arc<Mutex<Kept<S>>>,
    version: Arc<dyn Fn() -> Version + Send + Sync>,
    notes: watch::Sender<Notes>,
    runtime: Handle,
    window: Option<WindowClipboard>,
}

/// The clipboard, and the content on it that stays here.
struct Kept<S> {
    system: S,
    content: Option<String>,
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
    pub fn new(
        runtime: Handle,
        #[cfg(target_os = "linux")] window: Option<window::Clipboard>,
    ) -> Self {
        #[cfg(target_os = "linux")]
        if let Some(window) = window {
            return Self {
                window: Some(window.clone()),
                ..Self::with(Backend::Window(window), runtime)
            };
        }
        Self::with(Backend::Desktop(Desktop::default()), runtime)
    }

    /// Returns whether this desktop shares the clipboard only while a viewer window has focus.
    pub fn needs_focus(&self) -> bool {
        self.window.is_some()
    }

    /// Lets go of it as the app ends, for the system to keep a text that came from a computer.
    pub async fn close(&self) {
        match &mut self.kept.lock().await.system {
            Backend::Desktop(desktop) => desktop.opened = None,
            #[cfg(target_os = "linux")]
            Backend::Window(_) => {}
        }
    }
}

impl<S> Clone for LocalClipboard<S> {
    fn clone(&self) -> Self {
        Self {
            kept: Arc::clone(&self.kept),
            version: Arc::clone(&self.version),
            notes: self.notes.clone(),
            runtime: self.runtime.clone(),
            window: self.window.clone(),
        }
    }
}

impl<S: System> LocalClipboard<S> {
    pub fn with(system: S, runtime: Handle) -> Self {
        let kept = Kept {
            system,
            content: None,
        };
        Self {
            version: kept.system.counter(),
            kept: Arc::new(Mutex::new(kept)),
            notes: watch::Sender::default(),
            runtime,
            window: None,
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
        let version = (self.version)();
        let held = self.read_held(&mut kept, secrets).await;
        Snapshot { version, held }
    }

    async fn read_at(
        &self,
        version: Version,
        secrets: bool,
        deadline: Instant,
    ) -> Option<Snapshot> {
        timeout_at(deadline, async {
            let mut kept = self.kept.lock().await;
            if (self.version)() != version {
                return None;
            }
            let held = self.read_held(&mut kept, secrets).await;
            ((self.version)() == version).then_some(Snapshot { version, held })
        })
        .await
        .ok()
        .flatten()
    }

    async fn read_held(&self, kept: &mut Kept<S>, secrets: bool) -> Held {
        let Notes { keeps, count, .. } = *self.notes.borrow();
        let read_secrets = secrets || keeps != Keeps::Before;
        let read = kept.system.read(read_secrets).await;
        let held = read.unwrap_or_else(|err| {
            let reason = crate::connection::error_chain(&err);
            tracing::warn!(%reason, "reading the local clipboard failed");
            if matches!(err, Error::Unavailable(_)) {
                Held::Missing
            } else {
                Held::Unknown
            }
        });
        let content = match &held {
            // The next look decides what stays here.
            Held::Unknown | Held::Missing => return held,
            Held::Text(content) | Held::Secret(content) => Some(content),
            Held::Nothing | Held::Other | Held::Kept | Held::TooLarge | Held::Withheld(_) => None,
        };
        let stays = match keeps {
            Keeps::Everything => true,
            Keeps::Secrets if matches!(held, Held::Secret(_)) => true,
            Keeps::Secrets | Keeps::Before => kept.content.as_ref() == content,
        };
        kept.content = content.filter(|_| stays).cloned();
        self.notes.send_if_modified(|notes| {
            if notes.count == count {
                notes.keeps = Keeps::Before;
            }
            false
        });
        match held {
            Held::Text(_) | Held::Secret(_) if stays => Held::Kept,
            Held::Secret(_) if secrets => held,
            Held::Secret(_) => Held::Withheld(None),
            held => held,
        }
    }
}

/// A question that stands in the viewer, for whose answer the user may copy something.
pub struct Asked<S: System = Backend>(LocalClipboard<S>);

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

/// The version belongs to the start of the read so a later copy still gets noticed.
pub struct Snapshot {
    pub version: Version,
    pub held: Held,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CopyArrival {
    Unchanged,
    /// A fingerprint identifies the plain text without carrying it between viewers.
    Published([u8; 32]),
    Failed,
}

impl CopyArrival {
    pub fn published(text: &str) -> Self {
        Self::Published(Sha256::digest(text).into())
    }
}

#[derive(Clone, Default)]
pub enum Arrival {
    #[default]
    Ready,
    Pending(watch::Sender<Option<CopyArrival>>),
    /// Refuse one paste while automatic sharing resumes.
    Failed,
}

/// The clipboard as it is shared with one computer.
pub struct Share<S = Backend> {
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
    pub fn capture(&self, deadline: Instant, arrival: Arrival) -> oneshot::Receiver<Snapshot> {
        let (send, receive) = oneshot::channel();
        let mut arrival = match arrival {
            Arrival::Ready => None,
            Arrival::Pending(wait) => Some(wait.subscribe()),
            Arrival::Failed => return receive,
        };
        let version = self.version();
        let local = self.clipboard.clone();
        let secrets = self.secrets;
        self.clipboard.runtime.spawn(async move {
            let pinned = local.read_at(version, secrets, deadline).await;
            if send.is_closed() {
                return;
            }
            let copy = if let Some(arrival) = &mut arrival {
                let result = match timeout_at(deadline, arrival.wait_for(Option::is_some)).await {
                    Ok(Ok(result)) => *result,
                    _ => return,
                };
                match result {
                    Some(CopyArrival::Unchanged) => pinned,
                    // The peer's selection event can advance the watcher mid-read.
                    Some(CopyArrival::Published(fingerprint)) => {
                        timeout_at(deadline, local.read(false))
                            .await
                            .ok()
                            .filter(|copy| {
                                matches!(
                                    &copy.held,
                                    Held::Text(text)
                                        if CopyArrival::published(text)
                                            == CopyArrival::Published(fingerprint)
                                )
                            })
                    }
                    Some(CopyArrival::Failed) | None => None,
                }
            } else {
                pinned
            };
            if let Some(copy) = copy {
                let _ = send.send(copy);
            }
        });
        receive
    }

    /// A remote read can take long enough for the user to copy another text here.
    pub async fn put(&self, content: &str, version: Version) -> Result<Option<Version>, Error> {
        self.clipboard
            .kept
            .lock()
            .await
            .system
            .put(content, version)
    }

    pub fn version(&self) -> Version {
        (self.clipboard.version)()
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

pub enum Backend {
    Desktop(Desktop),
    #[cfg(target_os = "linux")]
    Window(window::Clipboard),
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
            return Ok(held.into());
        }
    }
}

impl System for Backend {
    fn counter(&self) -> Arc<dyn Fn() -> Version + Send + Sync> {
        match self {
            Self::Desktop(desktop) => {
                let changes = Arc::clone(&desktop.changes);
                Arc::new(move || changes.get().map_or(0, Changes::count).into())
            }
            #[cfg(target_os = "linux")]
            Self::Window(window) => {
                let window = window.clone();
                Arc::new(move || window.version())
            }
        }
    }

    async fn read(&mut self, secrets: bool) -> Result<Held, Error> {
        match self {
            Self::Desktop(desktop) => desktop.read(secrets).await,
            #[cfg(target_os = "linux")]
            Self::Window(window) => block_in_place(|| window.read(secrets)).map(Held::from),
        }
    }

    fn put(&mut self, content: &str, version: Version) -> Result<Option<Version>, Error> {
        block_in_place(|| match self {
            Self::Desktop(desktop) => {
                if desktop.changes.get().map_or(0, Changes::count) != version.copies {
                    return Ok(None);
                }
                desktop.open()?.copy(content)?;
                Ok(desktop.changes.get().map(|changes| changes.count().into()))
            }
            #[cfg(target_os = "linux")]
            Self::Window(window) => {
                window.copy(content, version)?;
                // Only the offer on return tells whether the compositor accepted a background copy.
                Ok(None)
            }
        })
    }
}

impl From<Read> for Held {
    fn from(held: Read) -> Self {
        match held {
            Read::Nothing => Held::Nothing,
            Read::Other => Held::Other,
            Read::Text(plain) => Held::Text(plain),
            Read::Secret(Some(plain)) => Held::Secret(plain),
            Read::Secret(None) => Held::Withheld(None),
            Read::TooLarge(_) => Held::TooLarge,
        }
    }
}

/// A window keeps each paste and the keys behind it until the clipboard owner answers.
pub struct Fields {
    pub input: egui_winit::State,
    #[cfg(target_os = "linux")]
    pastes: fields::Pastes,
}

impl Fields {
    pub fn new(input: egui_winit::State) -> Self {
        Self {
            input,
            #[cfg(target_os = "linux")]
            pastes: fields::Pastes::default(),
        }
    }

    pub fn on_event(
        &mut self,
        clipboard: &LocalClipboard,
        window: &winit::window::Window,
        event: &winit::event::WindowEvent,
        proxy: &crate::WindowProxy,
    ) -> bool {
        cfg_select! {
            target_os = "linux" => {
                if let Some(device) = &clipboard.window {
                    self.input.set_clipboard_shortcuts(false);
                    let start = self.input.egui_input().events.len();
                    let response = self.input.on_window_event(window, event);
                    let context = self.input.egui_ctx().clone();
                    let events = &mut self.input.egui_input_mut().events;
                    self.pastes.translate(&context, events, start, |send| {
                        let proxy = proxy.clone();
                        clipboard.paste(device, send, move || proxy.tell(crate::UserEvent::Redraw));
                    });
                    return response.repaint;
                }
            }
            _ => { let _ = (clipboard, proxy); }
        }
        self.input.on_window_event(window, event).repaint
    }

    pub fn take(&mut self, window: &winit::window::Window) -> egui::RawInput {
        #[cfg(target_os = "linux")]
        {
            let context = self.input.egui_ctx().clone();
            self.pastes.deliver(&context, self.input.egui_input_mut());
        }
        self.input.take_egui_input(window)
    }
}

#[cfg(target_os = "linux")]
mod fields {
    use std::collections::VecDeque;

    use super::LocalClipboard;
    use egui::{Event, Key, accesskit};
    use jetkvm_desktop_clipboard::{Held, window};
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

    impl LocalClipboard {
        pub fn paste_fields(
            &self,
            pastes: &mut Pastes,
            context: &egui::Context,
            input: &mut egui::RawInput,
            wake: impl FnOnce() + Clone + Send + 'static,
        ) {
            if let Some(window) = &self.window {
                pastes.translate(context, &mut input.events, 0, |send| {
                    self.paste(window, send, wake.clone());
                });
                pastes.deliver(context, input);
            }
        }

        /// A paste into the viewer itself can include a marked password.
        pub(super) fn paste(
            &self,
            window: &window::Clipboard,
            send: oneshot::Sender<String>,
            wake: impl FnOnce() + Send + 'static,
        ) {
            let window = window.clone();
            let version = window.version();
            self.runtime.spawn_blocking(move || {
                let held = window.read(true);
                {
                    let send = send;
                    if let Ok(Held::Text(text) | Held::Secret(Some(text))) = held
                        && version == window.version()
                    {
                        let _ = send.send(text.replace("\r\n", "\n"));
                    }
                }
                wake();
            });
        }

        pub fn copy_field(&self, output: &mut egui::PlatformOutput) {
            let Some(window) = &self.window else { return };
            output.commands.retain(|command| {
                let egui::OutputCommand::CopyText(text) = command else {
                    return true;
                };
                let window = window.clone();
                let version = window.version();
                let text = text.clone();
                self.runtime.spawn_blocking(move || {
                    if let Err(err) = window.copy(&text, version) {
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
