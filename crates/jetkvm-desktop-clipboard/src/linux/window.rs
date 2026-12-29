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

use super::wayland::{PLAIN, Transfer, classify_types, offered, offered_image};
use super::{HTML, PATIENCE, PNG, desktop};
use crate::{Content, Error, Held, Offered, Version, check_content_size};

/// Access to the selection from outside the Wayland event thread.
#[derive(Clone)]
pub struct Clipboard {
    version: Arc<Mutex<Version>>,
    sync: Arc<OnceLock<SendRequest>>,
}

/// Content offered by a `WlDataSource` on the window's Wayland connection.
#[derive(Clone)]
pub struct Source(Arc<Content>);

impl Source {
    /// Returns the bytes to write for `mime_type`, or `None` if this offer does not serve it.
    #[must_use]
    pub fn bytes(&self, mime_type: &str) -> Option<&[u8]> {
        let Self(content) = self;
        match content.as_ref() {
            Content::Text { plain, html } => {
                if mime_type.eq_ignore_ascii_case(HTML) {
                    return html
                        .as_deref()
                        .filter(|html| !html.is_empty())
                        .map(str::as_bytes);
                }
                PLAIN
                    .iter()
                    .any(|format| mime_type.eq_ignore_ascii_case(format))
                    .then_some(plain.as_bytes())
            }
            Content::Image(png) => mime_type
                .eq_ignore_ascii_case(PNG)
                .then_some(png.as_bytes()),
        }
    }
}

type SendRequest = Box<dyn Fn(Request) -> Result<(), Error> + Send + Sync>;

/// A clipboard call runs after the selection events that preceded it.
pub struct Request(Action);

struct Received {
    version: Version,
    transfer: Transfer<PipeReader>,
}

enum Action {
    Peek {
        reply: SyncSender<Result<Offered, Error>>,
    },
    Read {
        secrets: bool,
        reply: SyncSender<Result<Option<Received>, Error>>,
    },
    ReadImage {
        version: Version,
        reply: SyncSender<Result<Option<PipeReader>, Error>>,
    },
    Copy {
        content: Arc<Content>,
        version: Version,
        until: Instant,
        reply: SyncSender<Result<(), Error>>,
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

    fn call<T>(
        &self,
        build: impl FnOnce(SyncSender<Result<T, Error>>) -> Action,
    ) -> Result<T, Error> {
        let (reply, result) = mpsc::sync_channel(1);
        let sync = self.sync.get().ok_or(Error::Changed)?;
        sync(Request(build(reply)))?;
        result.recv_timeout(PATIENCE).map_err(|_| Error::Silent)?
    }

    /// Inspects the focused window's offer without opening a pipe.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if focus left or the Wayland thread did not answer in time.
    pub fn peek(&self) -> Result<Offered, Error> {
        self.call(|reply| Action::Peek { reply })
    }

    /// Reads the focused window's offer with the same limits and marks as data control.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if focus left or the owner failed to supply its content.
    pub fn read(&self, secrets: bool) -> Result<Held, Error> {
        match self.call(|reply| Action::Read { secrets, reply })? {
            Some(Received { version, transfer }) => {
                transfer.finish_or_image(|| self.call(|reply| Action::ReadImage { version, reply }))
            }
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
        self.copy_content(&Content::plain(text), version)
    }

    /// Offers plain text, formatted text, or a PNG picture on the window's selection.
    /// Wayland does not say whether the compositor accepted the offer.
    ///
    /// # Errors
    ///
    /// Returns [`Error::TooLarge`] if `content` exceeds the byte limit, or [`Error::Changed`] if
    /// the keyboard has not arrived or a newer selection intervened.
    pub fn copy_content(&self, content: &Content, version: Version) -> Result<(), Error> {
        check_content_size(content)?;
        let content = Arc::new(content.clone());
        self.call(|reply| Action::Copy {
            content,
            version,
            until: Instant::now() + PATIENCE,
            reply,
        })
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

    /// Takes the pipes now so the offer can be replaced while its owner writes.
    pub fn answer<D>(&mut self, request: &Request, queue: &QueueHandle<D>)
    where
        D: Dispatch<WlDataSource, Source> + 'static,
    {
        let Request(action) = request;
        match action {
            Action::Peek { reply } => {
                let result = self.peek();
                // The caller may already have timed out.
                drop(reply.send(result));
            }
            Action::Read { secrets, reply } => {
                let result = self.receive(*secrets);
                // The paste may already have expired.
                drop(reply.send(result));
            }
            Action::ReadImage { version, reply } => {
                let result = self.receive_image(*version);
                // The paste may already have expired.
                drop(reply.send(result));
            }
            Action::Copy {
                content,
                version,
                until,
                reply,
            } => {
                let result = if let Some(serial) = self.serial
                    && self.clipboard.version() == *version
                    && Instant::now() < *until
                {
                    let source = self
                        .manager
                        .create_data_source(queue, Source(Arc::clone(content)));
                    offer_formats(&source, content);
                    self.device.set_selection(Some(&source), serial);
                    // A compositor that ignored the last request may never cancel its source.
                    if let Some(old) = self.source.replace(source) {
                        old.destroy();
                    }
                    Ok(())
                } else {
                    Err(Error::Changed)
                };
                // The caller may already have timed out.
                drop(reply.send(result));
            }
        }
    }

    /// Releases the offered content once another application owns the clipboard.
    pub fn cancelled(&mut self, source: &WlDataSource) {
        if self.source.as_ref() == Some(source) {
            self.source = None;
            source.destroy();
        }
    }

    fn peek(&self) -> Result<Offered, Error> {
        if matches!(self.focus, Focus::Away | Focus::Offered) {
            return Err(Error::Changed);
        }
        if self.offer.is_none() {
            return Ok(Offered::Nothing);
        }
        Ok(classify_types(&self.types))
    }

    fn receive(&self, secrets: bool) -> Result<Option<Received>, Error> {
        if matches!(self.focus, Focus::Away | Focus::Offered) {
            return Err(Error::Changed);
        }
        let Some(offer) = &self.offer else {
            return Ok(None);
        };
        let version = self.clipboard.version();
        let transfer = offered(&self.types, secrets, |format| {
            let (reader, writer) = std::io::pipe().map_err(desktop)?;
            offer.receive(format.to_owned(), writer.as_fd());
            Ok(reader)
        })?;
        Ok(Some(Received { version, transfer }))
    }

    fn receive_image(&self, version: Version) -> Result<Option<PipeReader>, Error> {
        if matches!(self.focus, Focus::Away | Focus::Offered) || self.clipboard.version() != version
        {
            return Err(Error::Changed);
        }
        let Some(offer) = &self.offer else {
            return Ok(None);
        };
        let Some(format) = offered_image(&self.types) else {
            return Ok(None);
        };
        let (reader, writer) = std::io::pipe().map_err(desktop)?;
        offer.receive(format.to_owned(), writer.as_fd());
        Ok(Some(reader))
    }
}

fn offer_formats(source: &WlDataSource, content: &Content) {
    match content {
        Content::Text { html, .. } => {
            for format in PLAIN {
                source.offer(format.to_owned());
            }
            if html.as_deref().is_some_and(|html| !html.is_empty()) {
                source.offer(HTML.to_owned());
            }
        }
        Content::Image(_) => {
            source.offer(PNG.to_owned());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Png;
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

    impl Dispatch<WlDataSource, Source> for Desktop {
        fn event(
            _: &mut Self,
            _: &WlDataSource,
            event: <WlDataSource as Proxy>::Event,
            offered: &Source,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let wayland_client::protocol::wl_data_source::Event::Send { mime_type, fd } = event {
                let _ = (offered.bytes(&mime_type), fd);
            }
        }
    }

    fn tiny_png() -> Png {
        let mut out = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut out, 1, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&[10, 20, 30, 255]).unwrap();
        }
        Png::from_bytes(out).unwrap()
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
        expect_that!(selection.peek()?, eq(Offered::Nothing));
        expect_that!(selection.receive(false)?.is_none(), eq(true));

        let initial = clipboard.version();
        let offer = WlDataOffer::inert(connection.backend().downgrade());
        selection.select(
            Some(offer),
            vec![super::super::MARK.into(), "text/plain".into()],
        );
        expect_that!(selection.peek()?, eq(Offered::Secret));
        let held = selection.receive(false)?.unwrap().transfer.finish()?;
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
        expect_that!(matches!(selection.peek(), Err(Error::Changed)), eq(true));

        let copy = |selection: &mut Selection, content: Content, version| {
            let (reply, result) = mpsc::sync_channel(1);
            let action = Action::Copy {
                content: Arc::new(content),
                version,
                until: Instant::now() + PATIENCE,
                reply,
            };
            selection.answer(&Request(action), &queue);
            result.try_recv().unwrap()
        };
        expect_that!(
            matches!(
                copy(&mut selection, Content::plain("example"), initial),
                Err(Error::Changed)
            ),
            eq(true)
        );
        expect_that!(selection.source.is_none(), eq(true));
        let pending = clipboard.version();
        copy(
            &mut selection,
            Content::Text {
                plain: "example".into(),
                html: Some("<b>example</b>".into()),
            },
            pending,
        )?;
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
            matches!(
                copy(&mut selection, Content::plain("example"), pending),
                Err(Error::Changed)
            ),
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
            let held = selection.receive(false)?.unwrap().transfer.finish()?;
            expect_that!(held == Held::Secret(None), eq(true));
            expect_that!(clipboard.version(), eq(returned));
        }

        // Rich offers report their formats through peek without reading.
        let offer = WlDataOffer::inert(connection.backend().downgrade());
        selection.select(Some(offer), vec!["text/plain".into(), "image/png".into()]);
        expect_that!(selection.peek()?, eq(Offered::Text { html: false }));
        let received = selection.receive(false)?.unwrap();
        expect_that!(
            selection.receive_image(received.version)?.is_some(),
            eq(true)
        );

        let offer = WlDataOffer::inert(connection.backend().downgrade());
        selection.select(Some(offer), vec!["image/png".into()]);
        expect_that!(
            matches!(
                selection.receive_image(received.version),
                Err(Error::Changed)
            ),
            eq(true)
        );
        expect_that!(selection.peek()?, eq(Offered::Image));
        copy(
            &mut selection,
            Content::Image(tiny_png()),
            clipboard.version(),
        )?;
        expect_that!(selection.source.is_some(), eq(true));

        // An explicit empty selection is a change even after a transition with no offer.
        selection.select(None, Vec::new());
        expect_that!(selection.receive(false)?.is_none(), eq(true));
        expect_that!(clipboard.version().copies, eq(4));
        Ok(())
    }

    #[gtest]
    fn source_serves_only_matching_mime_types() {
        fn assert_send_sync<T: Send + Sync + 'static>() {}
        assert_send_sync::<Source>();

        let formatted = Source(Arc::new(Content::Text {
            plain: "hi".into(),
            html: Some("<b>hi</b>".into()),
        }));
        expect_that!(formatted.bytes("text/plain;charset=utf-8"), some(eq(b"hi")));
        expect_that!(formatted.bytes("UTF8_STRING"), some(eq(b"hi")));
        expect_that!(formatted.bytes("text/html"), some(eq(b"<b>hi</b>")));
        expect_that!(formatted.bytes("image/png"), none());

        let png = tiny_png();
        let expected = png.as_bytes().to_vec();
        let picture = Source(Arc::new(Content::Image(png)));
        expect_that!(picture.bytes("image/png"), some(eq(expected.as_slice())));
        expect_that!(picture.bytes("text/plain"), none());
    }
}
