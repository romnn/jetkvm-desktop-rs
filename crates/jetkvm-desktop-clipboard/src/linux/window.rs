//! Wayland gives the focused client an offer on the same data device that takes file drops.
//! Opening a second device with a clipboard library can divert the drops on GNOME.

use std::io::PipeReader;
use std::os::fd::AsFd as _;
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use parking_lot::Mutex;
use wayland_client::protocol::wl_callback::WlCallback;
use wayland_client::protocol::wl_data_device::WlDataDevice;
use wayland_client::protocol::wl_data_device_manager::WlDataDeviceManager;
use wayland_client::protocol::wl_data_offer::WlDataOffer;
use wayland_client::protocol::wl_data_source::WlDataSource;
use wayland_client::protocol::wl_keyboard;
use wayland_client::{Connection, Dispatch, Proxy as _, QueueHandle};

use super::wayland::{PLAIN, Transfer, offered};
use super::{PATIENCE, desktop};
use crate::{Error, Held, Version};

/// Access to the selection from outside the Wayland event thread.
#[derive(Clone)]
pub struct Clipboard {
    version: Arc<Mutex<Version>>,
    sync: Arc<OnceLock<SendRequest>>,
}

type SendRequest = Box<dyn Fn(Request) -> Result<(), Error> + Send + Sync>;
type Reply = Result<Option<Transfer<PipeReader>>, Error>;

/// A clipboard call runs after the selection events that preceded it.
pub struct Request {
    action: Action,
    reply: SyncSender<Reply>,
}

enum Action {
    Read {
        secrets: bool,
    },
    Copy {
        text: Arc<str>,
        version: Version,
        until: Instant,
    },
}

/// The selection on the window's event queue.
pub struct Selection {
    clipboard: Clipboard,
    device: WlDataDevice,
    manager: WlDataDeviceManager,
    offer: Option<WlDataOffer>,
    types: Vec<String>,
    focus: Focus,
    serial: Option<u32>,
    source: Option<WlDataSource>,
}

enum Focus {
    Away,
    /// The selection arrived before keyboard entry.
    Offered,
    /// The compositor may still advertise the current selection after keyboard entry.
    Entering(WlCallback),
    Focused,
}

impl Clipboard {
    /// Uses the window only where neither data control nor X11 is available.
    #[must_use]
    pub fn fallback() -> Option<Self> {
        arboard::Clipboard::new().is_err().then(|| Self {
            version: Arc::default(),
            sync: Arc::default(),
        })
    }

    /// Attaches the window's one data device to its clipboard.
    /// The owner keeps a borrowed display alive while clipboard requests can be sent.
    #[must_use]
    pub fn attach<D>(
        &self,
        connection: &Connection,
        queue: &QueueHandle<D>,
        manager: WlDataDeviceManager,
        device: WlDataDevice,
        owner: impl Send + Sync + 'static,
    ) -> Selection
    where
        D: Dispatch<WlCallback, Request> + 'static,
    {
        let display = connection.display();
        let queue = queue.clone();
        self.sync.get_or_init(|| {
            Box::new(move |request| {
                let _owner = &owner;
                let backend = display.backend().upgrade().ok_or(Error::Changed)?;
                display.sync(&queue, request);
                backend.flush().map_err(desktop)
            })
        });
        Selection {
            clipboard: self.clone(),
            device,
            manager,
            offer: None,
            types: Vec::new(),
            focus: Focus::Away,
            serial: None,
            source: None,
        }
    }

    /// Returns the current offer and how many copies arrived while a window held the keyboard.
    #[must_use]
    pub fn version(&self) -> Version {
        *self.version.lock()
    }

    fn call(&self, action: Action) -> Reply {
        let (reply, result) = mpsc::sync_channel(1);
        let sync = self.sync.get().ok_or(Error::Changed)?;
        sync(Request { action, reply })?;
        result.recv_timeout(PATIENCE).map_err(|_| Error::Silent)?
    }

    /// Reads the focused window's offer with the same limits and marks as data control.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if focus left or the owner failed to supply its text.
    pub fn read(&self, secrets: bool) -> Result<Held, Error> {
        match self.call(Action::Read { secrets })? {
            Some(transfer) => transfer.finish(),
            None => Ok(Held::Nothing),
        }
    }

    /// Offers plain text with the serial of the key or focus change that prompted the copy.
    /// Wayland does not say whether the compositor accepted the offer.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the keyboard has not arrived or a newer selection intervened.
    pub fn copy(&self, text: &str, version: Version) -> Result<(), Error> {
        self.call(Action::Copy {
            text: text.into(),
            version,
            until: Instant::now() + PATIENCE,
        })?;
        Ok(())
    }
}

impl Selection {
    /// Replaces the old offer and its formats together.
    pub fn select(&mut self, offer: Option<WlDataOffer>, types: Vec<String>) {
        if let Some(old) = self.offer.take() {
            old.destroy();
        }
        self.offer = offer;
        self.types = types;
        let mut version = self.clipboard.version.lock();
        version.offers += 1;
        match self.focus {
            Focus::Away | Focus::Offered => self.focus = Focus::Offered,
            Focus::Entering(_) => self.focus = Focus::Focused,
            Focus::Focused => version.copies += 1,
        }
    }

    /// Tracks keyboard focus and the event number the compositor needs for a copy.
    pub fn keyboard<D>(
        &mut self,
        event: &wl_keyboard::Event,
        connection: &Connection,
        queue: &QueueHandle<D>,
    ) where
        D: Dispatch<WlCallback, ()> + 'static,
    {
        match event {
            wl_keyboard::Event::Enter { serial, .. } => {
                self.serial = Some(*serial);
                self.focus = if matches!(self.focus, Focus::Offered) {
                    Focus::Focused
                } else {
                    // Mutter sends the selection after entry and can omit it between our windows.
                    Focus::Entering(connection.display().sync(queue, ()))
                };
            }
            wl_keyboard::Event::Key { serial, .. } => {
                self.serial = Some(*serial);
                self.focus = Focus::Focused;
            }
            wl_keyboard::Event::Leave { serial, .. } => {
                self.serial = Some(*serial);
                self.focus = Focus::Away;
            }
            _ => {}
        }
    }

    /// Ends this entry's round trip even if the compositor kept the same offer.
    pub fn entered(&mut self, callback: &WlCallback) {
        if matches!(&self.focus, Focus::Entering(pending) if pending == callback) {
            self.focus = Focus::Focused;
        }
    }

    /// Takes the pipe now so the offer can be replaced while its owner writes.
    pub fn answer<D>(&mut self, request: &Request, queue: &QueueHandle<D>)
    where
        D: Dispatch<WlDataSource, Arc<str>> + 'static,
    {
        let result = match &request.action {
            Action::Read { secrets } => self.receive(*secrets),
            Action::Copy {
                text,
                version,
                until,
            } => {
                if let Some(serial) = self.serial
                    && self.clipboard.version() == *version
                    && Instant::now() < *until
                {
                    let source = self.manager.create_data_source(queue, Arc::clone(text));
                    for format in PLAIN {
                        source.offer(format.to_owned());
                    }
                    self.device.set_selection(Some(&source), serial);
                    // A compositor that ignored the last request may never cancel its source.
                    if let Some(old) = self.source.replace(source) {
                        old.destroy();
                    }
                    Ok(None)
                } else {
                    Err(Error::Changed)
                }
            }
        };
        // The paste may already have expired.
        drop(request.reply.send(result));
    }

    /// Releases the text once another application owns the clipboard.
    pub fn cancelled(&mut self, source: &WlDataSource) {
        if self.source.as_ref() == Some(source) {
            self.source = None;
            source.destroy();
        }
    }

    fn receive(&self, secrets: bool) -> Result<Option<Transfer<PipeReader>>, Error> {
        if matches!(self.focus, Focus::Away | Focus::Offered) {
            return Err(Error::Changed);
        }
        let Some(offer) = &self.offer else {
            return Ok(None);
        };
        offered(&self.types, secrets, |format| {
            let (reader, writer) = std::io::pipe().map_err(desktop)?;
            offer.receive(format.to_owned(), writer.as_fd());
            Ok(reader)
        })
        .map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use std::os::unix::net::UnixStream;
    use wayland_client::protocol::wl_registry::WlRegistry;
    use wayland_client::protocol::wl_seat::WlSeat;
    use wayland_client::protocol::wl_surface::WlSurface;
    use wayland_client::{Proxy, delegate_noop};

    struct Desktop;
    delegate_noop!(Desktop: ignore WlCallback);
    delegate_noop!(Desktop: ignore WlRegistry);
    delegate_noop!(Desktop: ignore WlSeat);
    delegate_noop!(Desktop: WlDataDeviceManager);
    delegate_noop!(Desktop: ignore WlDataDevice);

    impl Dispatch<WlDataSource, Arc<str>> for Desktop {
        fn event(
            _: &mut Self,
            _: &WlDataSource,
            _: <WlDataSource as Proxy>::Event,
            _: &Arc<str>,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    /// A private socket keeps even the requests to set the selection off the real desktop.
    #[gtest]
    fn only_a_copy_counts_and_a_newer_copy_wins() -> googletest::Result<()> {
        let (client, _server) = UnixStream::pair()?;
        let connection = Connection::from_socket(client)?;
        let events = connection.new_event_queue::<Desktop>();
        let queue = events.handle();
        let registry = connection.display().get_registry(&queue, ());
        let manager: WlDataDeviceManager = registry.bind(1, 3, &queue, ());
        let seat: WlSeat = registry.bind(2, 1, &queue, ());
        let device = manager.get_data_device(&seat, &queue, ());
        let clipboard = Clipboard {
            version: Arc::default(),
            sync: Arc::default(),
        };
        let mut selection = Selection {
            clipboard: clipboard.clone(),
            device,
            manager,
            offer: None,
            types: Vec::new(),
            focus: Focus::Away,
            serial: None,
            source: None,
        };
        let surface = WlSurface::inert(connection.backend().downgrade());
        let enter = |serial| wl_keyboard::Event::Enter {
            serial,
            surface: surface.clone(),
            keys: Vec::new(),
        };
        selection.select(None, Vec::new());
        selection.keyboard(&enter(1), &connection, &queue);
        expect_that!(clipboard.version().copies, eq(0));
        expect_that!(selection.receive(false)?.is_none(), eq(true));

        let initial = clipboard.version();
        let offer = WlDataOffer::inert(connection.backend().downgrade());
        selection.select(
            Some(offer),
            vec![super::super::MARK.into(), "text/plain".into()],
        );
        let held = selection.receive(false)?.unwrap().finish()?;
        expect_that!(held == Held::Secret(None), eq(true));
        expect_that!(clipboard.version().copies, eq(1));
        let leave = |serial| wl_keyboard::Event::Leave {
            serial,
            surface: surface.clone(),
        };
        selection.keyboard(&leave(2), &connection, &queue);
        expect_that!(
            matches!(selection.receive(false), Err(Error::Changed)),
            eq(true)
        );

        let copy = |selection: &mut Selection, version| {
            let (reply, result) = mpsc::sync_channel(1);
            let action = Action::Copy {
                text: "example".into(),
                version,
                until: Instant::now() + PATIENCE,
            };
            selection.answer(&Request { action, reply }, &queue);
            result.try_recv().unwrap()
        };
        expect_that!(
            matches!(copy(&mut selection, initial), Err(Error::Changed)),
            eq(true)
        );
        expect_that!(selection.source.is_none(), eq(true));
        let pending = clipboard.version();
        expect_that!(copy(&mut selection, pending)?.is_none(), eq(true));
        let source = selection.source.clone().unwrap();
        selection.cancelled(&source);
        expect_that!(selection.source.is_none(), eq(true));
        // The compositor ignored the background write and advertises the old copy on return.
        selection.keyboard(&enter(3), &connection, &queue);
        let offer = WlDataOffer::inert(connection.backend().downgrade());
        selection.select(Some(offer), vec![super::super::MARK.into()]);
        expect_that!(clipboard.version().copies, eq(1));

        // A delayed reply cannot overwrite the offer that arrived with focus.
        expect_that!(
            matches!(copy(&mut selection, pending), Err(Error::Changed)),
            eq(true)
        );
        let returned = clipboard.version();

        // Neither the trip to Controls nor the trip back brings a fresh offer.
        for serial in [4, 6] {
            selection.keyboard(&leave(serial), &connection, &queue);
            selection.keyboard(&enter(serial + 1), &connection, &queue);
            let Focus::Entering(callback) = &selection.focus else {
                return fail!("expected the focus round trip");
            };
            selection.entered(&callback.clone());
            let held = selection.receive(false)?.unwrap().finish()?;
            expect_that!(held == Held::Secret(None), eq(true));
            expect_that!(clipboard.version(), eq(returned));
        }

        // An explicit empty selection is a change even after a transition with no offer.
        selection.select(None, Vec::new());
        expect_that!(selection.receive(false)?.is_none(), eq(true));
        expect_that!(clipboard.version().copies, eq(2));
        Ok(())
    }
}
