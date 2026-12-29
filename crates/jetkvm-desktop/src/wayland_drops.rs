//! One Wayland data device takes file drops and the clipboard for all the app's windows.
//! GNOME sends a drag to only one device, so egui must not open another for each window.

use std::convert::Infallible;
use std::os::fd::AsFd as _;
use std::sync::Arc;
use std::time::Duration;

use color_eyre::eyre;
use jetkvm_desktop_clipboard::window;
use parking_lot::Mutex;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::unix::pipe;
use tokio::runtime::Handle;
use wayland_client::backend::Backend;
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_callback::{self, WlCallback};
use wayland_client::protocol::wl_data_device::{self, WlDataDevice};
use wayland_client::protocol::wl_data_device_manager::{DndAction, WlDataDeviceManager};
use wayland_client::protocol::wl_data_offer::{self, WlDataOffer};
use wayland_client::protocol::wl_data_source::{self, WlDataSource};
use wayland_client::protocol::wl_keyboard::{self, WlKeyboard};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::{
    Connection, Dispatch, Proxy as _, QueueHandle, WEnum, delegate_noop, event_created_child,
};
use winit::event::DropEvent;
use winit::event_loop::OwnedDisplayHandle;
use winit::platform::x11::uri_list_entries;
use winit::raw_window_handle::{
    HasDisplayHandle as _, HasWindowHandle as _, RawDisplayHandle, RawWindowHandle,
};
use winit::window::Window;

use crate::{UserEvent, WindowProxy};

/// The format in which every file manager offers the files of a drag.
const FILE_LIST: &str = "text/uri-list";

/// How long an app may take to send its file list or read text we offered.
const PATIENCE: Duration = Duration::from_secs(5);

/// How large that list may be, which is enough for ten thousand files.
const LIST_LIMIT: u64 = 1 << 20;

/// The one viewer that takes files, which can change while the thread waits for them.
#[derive(Clone, Default)]
pub struct Taker(Arc<Mutex<Option<Viewer>>>);

struct Viewer {
    /// The address of its window's surface.
    surface: usize,
    proxy: WindowProxy,
}

impl Taker {
    /// Lets `window` take the files from now on, and `proxy` hear of them.
    pub fn set(&self, window: &Window, proxy: WindowProxy) {
        let handle = window.window_handle().map(|handle| handle.as_raw());
        if let Ok(RawWindowHandle::Wayland(handle)) = handle {
            let surface = handle.surface.addr().get();
            *self.0.lock() = Some(Viewer { surface, proxy });
        }
    }

    /// Lets nobody take files any more.
    pub fn clear(&self) {
        *self.0.lock() = None;
    }

    /// Returns who hears of the files that come in over `surface`.
    fn at(&self, surface: usize) -> Option<WindowProxy> {
        let viewer = self.0.lock();
        let viewer = viewer.as_ref().filter(|viewer| viewer.surface == surface)?;
        Some(viewer.proxy.clone())
    }
}

/// Starts the data device for the app's Wayland windows.
///
/// A thread waits for them, as winit's loop does not wake for the events of others.
pub fn watch(display: OwnedDisplayHandle, runtime: Handle) -> (Taker, Option<window::Clipboard>) {
    let viewer = Taker::default();
    let handle = display.display_handle().map(|it| it.as_raw());
    if !matches!(handle, Ok(RawDisplayHandle::Wayland(_))) {
        return (viewer, None);
    }
    let clipboard = window::Clipboard::fallback();
    let taker = viewer.clone();
    let window_clipboard = clipboard.clone();
    let started = std::thread::Builder::new()
        .name("wayland data device".into())
        .spawn(move || {
            let Err(err) = Drops::run(display, taker, runtime, window_clipboard);
            tracing::warn!(%err, "the wayland data device stopped");
        });
    if let Err(err) = started {
        tracing::warn!(%err, "the wayland data device failed to start");
    }
    (viewer, clipboard)
}

struct Drops {
    display: Display,
    viewer: Taker,
    runtime: Handle,
    /// The drag that is over one of the app's windows.
    drag: Option<Drag>,
    selection: Option<window::Selection>,
    keyboard: Option<WlKeyboard>,
}

#[derive(Clone)]
struct Display {
    /// The foreign connection must drop before the handle that keeps its display alive.
    connection: Connection,
    owner: OwnedDisplayHandle,
}

struct Drag {
    offer: WlDataOffer,
    /// The number of the event that brought it.
    serial: u32,
    /// The viewer can change between entering its window and releasing the files.
    surface: Option<usize>,
    /// Whether the desktop settled on a copy, without which `finish` is an error that ends the
    /// whole app.
    copies: bool,
}

impl Drag {
    /// Tells the desktop that the viewer takes the files, without which there is no drop.
    ///
    /// Mutter, GNOME's compositor, applies a late answer of the window that the drag was over before
    /// to the whole drag, so the viewer's answer is repeated.
    fn accept(&self) {
        if self.surface.is_none() {
            return;
        }
        self.offer.accept(self.serial, Some(FILE_LIST.into()));
        if !self.copies {
            // Mutter tells only of a change, and there is none if the other window chose a copy too.
            self.offer
                .set_actions(DndAction::empty(), DndAction::empty());
        }
        self.offer.set_actions(DndAction::Copy, DndAction::Copy);
    }
}

/// Only the event after the formats tells whether they describe a drag or the clipboard.
#[derive(Default)]
struct Formats(Mutex<Vec<String>>);

impl Drops {
    fn run(
        owner: OwnedDisplayHandle,
        viewer: Taker,
        runtime: Handle,
        clipboard: Option<window::Clipboard>,
    ) -> eyre::Result<Infallible> {
        let RawDisplayHandle::Wayland(handle) = owner.display_handle()?.as_raw() else {
            eyre::bail!("the display is not a wayland one");
        };
        // SAFETY: Each user of the foreign connection keeps a clone of its owning display handle.
        #[expect(
            unsafe_code,
            reason = "winit gives its connection away as a pointer only"
        )]
        let backend = unsafe { Backend::from_foreign_display(handle.display.as_ptr().cast()) };
        let display = Display {
            connection: Connection::from_backend(backend),
            owner,
        };
        let (globals, mut events) = registry_queue_init::<Self>(&display.connection)?;
        let queue = events.handle();
        let seat: WlSeat = globals.bind(&queue, 1..=1, ())?;
        // Version 3 brings the actions, without which a source does not know how a drop ended.
        let manager: WlDataDeviceManager = globals.bind(&queue, 3..=3, ())?;
        let device = manager.get_data_device(&seat, &queue, ());
        let selection = clipboard.map(|clipboard| {
            clipboard.attach(
                &display.connection,
                &queue,
                manager,
                device,
                display.owner.clone(),
            )
        });
        let mut drops = Self {
            display: display.clone(),
            viewer,
            runtime,
            drag: None,
            selection,
            keyboard: None,
        };
        loop {
            events.blocking_dispatch(&mut drops)?;
        }
    }

    /// Takes the files of a drag that was dropped on `viewer`.
    fn take(&self, drag: Drag, viewer: WindowProxy) {
        // What the viewer does as they are dropped counts, and the list may take a while.
        viewer.tell(UserEvent::Drop(DropEvent::Began(drag.serial)));
        let display = self.display.clone();
        // The data device must keep taking clipboard events while the file manager writes.
        self.runtime.spawn(async move {
            let display = display;
            let connection = &display.connection;
            // Mutter can drop files that only the previous window accepted.
            // Only a negotiated copy allows us to finish the offer.
            let entries = if drag.copies {
                let list = read_list(&drag.offer, connection).await;
                // The other window may have answered during the read.
                drag.accept();
                drag.offer.finish();
                match list {
                    Ok(list) => Some(uri_list_entries(&list)),
                    Err(err) => {
                        tracing::warn!(%err, "taking the dropped files failed");
                        None
                    }
                }
            } else {
                None
            };
            drag.offer.destroy();
            let _ = connection.flush();
            viewer.tell(UserEvent::Drop(DropEvent::Files(drag.serial, entries)));
        });
    }
}

/// Reads the list of files in `offer`, which ends once the other app has written it.
async fn read_list(offer: &WlDataOffer, connection: &Connection) -> eyre::Result<Vec<u8>> {
    let reader = {
        let (reader, writer) = std::io::pipe()?;
        offer.receive(FILE_LIST.into(), writer.as_fd());
        reader
    };
    connection.flush()?;
    let mut list = Vec::new();
    let mut reader = pipe::Receiver::from_owned_fd(reader.into())?.take(LIST_LIMIT);
    tokio::time::timeout(PATIENCE, reader.read_to_end(&mut list)).await??;
    eyre::ensure!(reader.limit() > 0, "the list of files is too long");
    Ok(list)
}

impl Dispatch<WlDataDevice, ()> for Drops {
    event_created_child!(Self, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, Formats::default()),
    ]);

    fn event(
        drops: &mut Self,
        _: &WlDataDevice,
        event: wl_data_device::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_device::Event::Enter {
                serial,
                surface,
                id: Some(offer),
                ..
            } => {
                let surface = surface.id().as_ptr().addr();
                let has_files = offer
                    .data()
                    .is_some_and(|Formats(types)| types.lock().iter().any(|ty| ty == FILE_LIST));
                let drag = Drag {
                    offer,
                    serial,
                    surface: (has_files && drops.viewer.at(surface).is_some()).then_some(surface),
                    copies: false,
                };
                drag.accept();
                drops.drag = Some(drag);
            }
            wl_data_device::Event::Motion { .. } => {
                if let Some(drag) = &drops.drag {
                    drag.accept();
                }
            }
            wl_data_device::Event::Leave => {
                if let Some(drag) = drops.drag.take() {
                    drag.offer.destroy();
                }
            }
            wl_data_device::Event::Drop => {
                if let Some(drag) = drops.drag.take() {
                    if let Some(viewer) = drag.surface.and_then(|surface| drops.viewer.at(surface))
                    {
                        drops.take(drag, viewer);
                    } else {
                        drag.offer.destroy();
                    }
                }
            }
            wl_data_device::Event::Selection { id } => {
                if let Some(selection) = &mut drops.selection {
                    let types = id
                        .as_ref()
                        .and_then(|offer| offer.data::<Formats>())
                        .map(|Formats(types)| std::mem::take(&mut *types.lock()))
                        .unwrap_or_default();
                    selection.select(id, types);
                } else if let Some(offer) = id {
                    offer.destroy();
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlDataOffer, Formats> for Drops {
    fn event(
        drops: &mut Self,
        offer: &WlDataOffer,
        event: wl_data_offer::Event,
        Formats(types): &Formats,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_offer::Event::Offer { mime_type } => types.lock().push(mime_type),
            wl_data_offer::Event::Action { dnd_action } => {
                if let Some(drag) = &mut drops.drag
                    && drag.offer == *offer
                {
                    drag.copies = dnd_action == WEnum::Value(DndAction::Copy);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for Drops {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlSeat, ()> for Drops {
    fn event(
        drops: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        (): &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        if drops.selection.is_some()
            && let wl_seat::Event::Capabilities {
                capabilities: WEnum::Value(capabilities),
            } = event
            && capabilities.contains(wl_seat::Capability::Keyboard)
        {
            drops
                .keyboard
                .get_or_insert_with(|| seat.get_keyboard(queue, ()));
        }
    }
}

impl Dispatch<WlKeyboard, ()> for Drops {
    fn event(
        drops: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        (): &(),
        connection: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        if let Some(selection) = &mut drops.selection {
            selection.keyboard(&event, connection, queue);
        }
    }
}

impl Dispatch<WlCallback, ()> for Drops {
    fn event(
        drops: &mut Self,
        callback: &WlCallback,
        _: wl_callback::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Some(selection) = &mut drops.selection {
            selection.entered(callback);
        }
    }
}

impl Dispatch<WlCallback, window::Request> for Drops {
    fn event(
        drops: &mut Self,
        _: &WlCallback,
        _: wl_callback::Event,
        request: &window::Request,
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        if let Some(selection) = &mut drops.selection {
            selection.answer(request, queue);
        }
    }
}

impl Dispatch<WlDataSource, window::Source> for Drops {
    fn event(
        drops: &mut Self,
        source: &WlDataSource,
        event: wl_data_source::Event,
        offered: &window::Source,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_source::Event::Cancelled => {
                if let Some(selection) = &mut drops.selection {
                    selection.cancelled(source);
                }
            }
            wl_data_source::Event::Send { mime_type, fd } => {
                let offered = offered.clone();
                drops.runtime.spawn(async move {
                    let Some(bytes) = offered.bytes(&mime_type) else {
                        return;
                    };
                    if let Ok(mut writer) = pipe::Sender::from_owned_fd(fd) {
                        let write = writer.write_all(bytes);
                        if !matches!(tokio::time::timeout(PATIENCE, write).await, Ok(Ok(()))) {
                            tracing::debug!("the application stopped reading the clipboard");
                        }
                    }
                });
            }
            _ => {}
        }
    }
}

delegate_noop!(Drops: WlDataDeviceManager);
