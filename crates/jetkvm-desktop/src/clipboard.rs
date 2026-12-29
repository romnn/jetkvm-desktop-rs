//! This computer's clipboard, which one owner keeps for the life of the app.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use jetkvm_desktop_clipboard::{Changes, Clipboard, Error, Held as Read};
use tokio::runtime::Handle;
use tokio::sync::{Mutex, oneshot, watch};
use tokio::task::block_in_place;
use tokio::time::{Instant, timeout_at};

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
    /// A password, which it keeps to itself.
    Withheld,
    /// What could not be read, and may be a password.
    Unknown,
    /// The desktop has no clipboard for this app.
    Missing,
}

/// The clipboard as the system has it.
pub trait System: Send + 'static {
    /// The shortcut needs the change count even while a read waits for the owner.
    fn counter(&self) -> Arc<dyn Fn() -> u64 + Send + Sync>;

    /// Returns what it holds, of a secret only that there is one unless `secrets` are wanted too.
    fn read(&mut self, secrets: bool) -> impl Future<Output = Result<Held, Error>> + Send;

    /// Puts `content` there.
    fn put(&mut self, content: &str) -> Result<(), Error>;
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
        let held = self.read_held(&mut kept, secrets).await;
        Snapshot { count, held }
    }

    async fn read_held(&self, kept: &mut Kept<S>, secrets: bool) -> Held {
        let Notes { keeps, count, .. } = *self.notes.borrow();
        let read = kept.system.read(secrets || keeps != Keeps::Before).await;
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
            Held::Nothing | Held::Other | Held::Kept | Held::TooLarge | Held::Withheld => None,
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
    pub fn capture(&self, deadline: Instant) -> oneshot::Receiver<Snapshot> {
        let (send, receive) = oneshot::channel();
        let count = self.count();
        let clipboard = self.clipboard.clone();
        let secrets = self.secrets;
        self.clipboard.runtime.spawn(async move {
            let Ok(mut kept) = timeout_at(deadline, clipboard.kept.lock()).await else {
                return;
            };
            if send.is_closed() || (clipboard.count)() != count {
                return;
            }
            let held = clipboard.read_held(&mut kept, secrets).await;
            if (clipboard.count)() == count {
                let _ = send.send(Snapshot { count, held });
            }
        });
        receive
    }

    /// A remote read can take long enough for the user to copy another text here.
    pub async fn put(&self, content: &str, count: u64) -> Result<Option<u64>, Error> {
        let mut kept = self.clipboard.kept.lock().await;
        if self.count() != count {
            return Ok(None);
        }
        kept.system.put(content)?;
        Ok(Some(self.count()))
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
                Read::Text(plain) => Held::Text(plain),
                Read::Secret(Some(plain)) => Held::Secret(plain),
                Read::Secret(None) => Held::Withheld,
                Read::TooLarge(_) => Held::TooLarge,
            });
        }
    }

    fn put(&mut self, content: &str) -> Result<(), Error> {
        block_in_place(|| self.open()?.copy(content))
    }
}
