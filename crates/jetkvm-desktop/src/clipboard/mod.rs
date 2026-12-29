//! This computer's clipboard, which one owner keeps for the life of the app.
//!
//! The system's part reads the text together with the marks that password managers put on a secret, which no
//! crate does: `arboard` sets the marks but does not read them, and others read the text in a step of its
//! own, when the clipboard may hold another one already.

cfg_select! {
    target_os = "linux" => {
        mod linux;
        use linux::Reader;
    }
    target_os = "macos" => {
        mod macos;
        use macos::Reader;
    }
    windows => {
        mod windows;
        use windows::Reader;
    }
}

use std::sync::Arc;

use color_eyre::eyre;
use tokio::runtime::Handle;
use tokio::sync::{Mutex, watch};
use tokio::task::block_in_place;

/// What a clipboard says it holds.
pub enum Held {
    /// Nothing at all, not even a picture or files.
    Nothing,
    /// Its text, which is empty while it holds something else.
    Text(String),
    /// A text that is marked as secret, for whoever wants those too.
    Secret(String),
    /// A text that no computer gets.
    Kept(String),
    /// A text that is too long to share.
    TooLong,
    /// A password, which it keeps to itself.
    Withheld,
    /// What could not be read, and may be a password.
    Unknown,
}

/// The clipboard as the system has it.
pub trait System: Send + 'static {
    /// Returns what it holds, of a secret only that there is one unless `secrets` are wanted too.
    fn read(&mut self, secrets: bool) -> impl Future<Output = eyre::Result<Held>> + Send;

    /// Puts `text` there.
    fn put(&mut self, text: &str) -> eyre::Result<()>;
}

/// The owner of this computer's clipboard, whichever computer the viewer is for.
///
/// It keeps what the user copied for a question of the viewer, such as a code or a password, from every
/// computer until something else is copied.
/// It waits for the program that the text is from, for seconds if that hangs, so only tasks use it.
pub struct LocalClipboard<S = Desktop> {
    kept: Arc<Mutex<Kept<S>>>,
    notes: watch::Sender<Notes>,
    runtime: Handle,
}

/// The clipboard, and the text on it that stays here.
struct Kept<S> {
    system: S,
    text: Option<String>,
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
        self.kept.lock().await.system = Desktop::default();
    }
}

impl<S> Clone for LocalClipboard<S> {
    fn clone(&self) -> Self {
        Self {
            kept: Arc::clone(&self.kept),
            notes: self.notes.clone(),
            runtime: self.runtime.clone(),
        }
    }
}

impl<S: System> LocalClipboard<S> {
    pub fn with(system: S, runtime: Handle) -> Self {
        Self {
            kept: Arc::new(Mutex::new(Kept { system, text: None })),
            notes: watch::Sender::default(),
            runtime,
        }
    }

    /// Only secrets copied after this computer becomes active may be shared with it.
    pub fn share(&self, secrets: bool) -> Share<S> {
        if secrets {
            self.notes.send_modify(|notes| notes.keep(Keeps::Secrets));
            self.look();
        }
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

    async fn read(&self, secrets: bool) -> Held {
        let mut kept = self.kept.lock().await;
        let Notes { keeps, count, .. } = *self.notes.borrow();
        let read = kept.system.read(secrets || keeps != Keeps::Before).await;
        let held = read.unwrap_or_else(|err| {
            tracing::warn!("reading the local clipboard failed: {err:#}");
            Held::Unknown
        });
        let text = match &held {
            // The next look decides what stays here.
            Held::Unknown => return held,
            Held::Text(text) | Held::Secret(text) => Some(text),
            Held::Nothing | Held::Kept(_) | Held::TooLong | Held::Withheld => None,
        };
        let stays = match keeps {
            Keeps::Everything => true,
            Keeps::Secrets if matches!(held, Held::Secret(_)) => true,
            Keeps::Secrets | Keeps::Before => kept.text.as_ref() == text,
        };
        kept.text = text.filter(|_| stays).cloned();
        self.notes.send_if_modified(|notes| {
            if notes.count == count {
                notes.keeps = Keeps::Before;
            }
            false
        });
        match held {
            Held::Text(text) | Held::Secret(text) if stays => Held::Kept(text),
            Held::Secret(text) if secrets => Held::Text(text),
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

/// The clipboard as it is shared with one computer.
pub struct Share<S = Desktop> {
    clipboard: LocalClipboard<S>,
    notes: watch::Receiver<Notes>,
    secrets: bool,
}

impl<S: System> Share<S> {
    /// Returns what it holds, as far as the computer may have it, or `None` for what cannot be read and is no
    /// secret to it.
    pub async fn read(&self) -> Option<Held> {
        let held = self.clipboard.read(self.secrets).await;
        (!self.secrets || !matches!(held, Held::Unknown)).then_some(held)
    }

    /// Puts `text` there, which came from the computer.
    pub async fn put(&self, text: &str) -> eyre::Result<()> {
        self.clipboard.kept.lock().await.system.put(text)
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
    opened: Option<Opened>,
}

struct Opened {
    reader: Reader,
    writer: arboard::Clipboard,
}

impl Desktop {
    fn open(&mut self) -> eyre::Result<&mut Opened> {
        if self.opened.is_none() {
            self.opened = Some(Opened {
                reader: Reader::open()?,
                writer: arboard::Clipboard::new()?,
            });
        }
        self.opened
            .as_mut()
            .ok_or_else(|| eyre::eyre!("it is not open"))
    }
}

impl System for Desktop {
    async fn read(&mut self, secrets: bool) -> eyre::Result<Held> {
        let Opened { reader, .. } = block_in_place(|| self.open())?;
        reader.read(secrets).await
    }

    fn put(&mut self, text: &str) -> eyre::Result<()> {
        block_in_place(|| Ok(self.open()?.writer.set_text(text)?))
    }
}
