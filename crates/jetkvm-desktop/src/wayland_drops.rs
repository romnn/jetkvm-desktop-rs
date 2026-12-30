//! Files dropped on the viewer under Wayland, which winit 0.30 brings on every other system.
//!
//! winit 0.31 brings them on Wayland too, and this module goes away with it.
//!
//! GNOME tells only one `wl_data_device` of an app about a drag, so the one here has to stay the
//! only one on winit's connection.
//! egui-winit's `smithay-clipboard` would bring another for every window.
//! Without it, all copying and pasting goes through [`crate::clipboard::LocalClipboard`], which
//! uses its own connection to the desktop and needs Xwayland on GNOME.

use std::convert::Infallible;
use std::os::fd::AsFd as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use color_eyre::eyre;
use parking_lot::Mutex;
use tokio::io::AsyncReadExt as _;
use tokio::net::unix::pipe;
use tokio::runtime::Handle;
use wayland_client::backend::Backend;
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_data_device::{self, WlDataDevice};
use wayland_client::protocol::wl_data_device_manager::{DndAction, WlDataDeviceManager};
use wayland_client::protocol::wl_data_offer::{self, WlDataOffer};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::{
    Connection, Dispatch, Proxy as _, QueueHandle, WEnum, delegate_noop, event_created_child,
};
use winit::event::DropEvent;
use winit::event_loop::{ActiveEventLoop, OwnedDisplayHandle};
use winit::platform::x11::uri_list_entries;
use winit::raw_window_handle::{
    HasDisplayHandle as _, HasWindowHandle as _, RawDisplayHandle, RawWindowHandle,
};
use winit::window::Window;

use crate::{UserEvent, WindowProxy};

/// The format in which every file manager offers the files of a drag.
const FILE_LIST: &str = "text/uri-list";

/// How long an app may take to send the list of its files.
const LIST_PATIENCE: Duration = Duration::from_secs(5);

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

/// Tells the viewer that takes them of the files dropped on it, until the app ends, if that is on Wayland.
///
/// A thread waits for them, as winit's loop does not wake for the events of others.
pub fn watch(event_loop: &ActiveEventLoop, runtime: Handle) -> Taker {
    let viewer = Taker::default();
    let display = event_loop.owned_display_handle();
    let handle = display.display_handle().map(|it| it.as_raw());
    if !matches!(handle, Ok(RawDisplayHandle::Wayland(_))) {
        return viewer;
    }
    let drops = Drops {
        viewer: viewer.clone(),
        runtime,
        drag: None,
    };
    let started = std::thread::Builder::new()
        .name("dropped files".into())
        .spawn(move || {
            let Err(err) = drops.run(&display);
            tracing::warn!(%err, "the window takes no dropped files any more");
        });
    if let Err(err) = started {
        tracing::warn!(%err, "the window takes no dropped files");
    }
    viewer
}

struct Drops {
    viewer: Taker,
    runtime: Handle,
    /// The drag that is over one of the app's windows.
    drag: Option<Drag>,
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

/// Whether a data offer carries a list of files.
#[derive(Default)]
struct HasFiles(AtomicBool);

impl Drops {
    fn run(mut self, display: &OwnedDisplayHandle) -> eyre::Result<Infallible> {
        let RawDisplayHandle::Wayland(handle) = display.display_handle()?.as_raw() else {
            eyre::bail!("the display is not a wayland one");
        };
        // SAFETY: `display` keeps winit's connection open for longer than this function runs.
        #[expect(
            unsafe_code,
            reason = "winit gives its connection away as a pointer only"
        )]
        let backend = unsafe { Backend::from_foreign_display(handle.display.as_ptr().cast()) };
        let connection = Connection::from_backend(backend);
        let (globals, mut events) = registry_queue_init::<Self>(&connection)?;
        let queue = events.handle();
        let seat: WlSeat = globals.bind(&queue, 1..=1, ())?;
        // Version 3 brings the actions, without which a source does not know how a drop ended.
        let manager: WlDataDeviceManager = globals.bind(&queue, 3..=3, ())?;
        let _device: WlDataDevice = manager.get_data_device(&seat, &queue, ());
        loop {
            events.blocking_dispatch(&mut self)?;
        }
    }

    /// Takes the files of a drag that was dropped on `viewer`.
    fn take(&self, drag: &Drag, viewer: &WindowProxy, connection: &Connection) {
        // What the viewer does as they are dropped counts, and the list may take a while.
        viewer.tell(UserEvent::Drop(DropEvent::Began(drag.serial)));
        // Mutter can drop files that only the previous window accepted.
        // Only a negotiated copy allows us to finish the offer.
        let entries = if drag.copies {
            let list = self.runtime.block_on(read_list(&drag.offer, connection));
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
        viewer.tell(UserEvent::Drop(DropEvent::Files(drag.serial, entries)));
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
    tokio::time::timeout(LIST_PATIENCE, reader.read_to_end(&mut list)).await??;
    eyre::ensure!(reader.limit() > 0, "the list of files is too long");
    Ok(list)
}

impl Dispatch<WlDataDevice, ()> for Drops {
    event_created_child!(Self, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, HasFiles::default()),
    ]);

    fn event(
        drops: &mut Self,
        _: &WlDataDevice,
        event: wl_data_device::Event,
        (): &(),
        connection: &Connection,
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
                    .is_some_and(|HasFiles(files)| files.load(Ordering::Relaxed));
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
                        drops.take(&drag, &viewer, connection);
                    }
                    drag.offer.destroy();
                }
            }
            // The clipboard is read on its own connection.
            wl_data_device::Event::Selection { id: Some(offer) } => offer.destroy(),
            _ => {}
        }
    }
}

impl Dispatch<WlDataOffer, HasFiles> for Drops {
    fn event(
        drops: &mut Self,
        offer: &WlDataOffer,
        event: wl_data_offer::Event,
        HasFiles(files): &HasFiles,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_offer::Event::Offer { mime_type } if mime_type == FILE_LIST => {
                files.store(true, Ordering::Relaxed);
            }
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

delegate_noop!(Drops: ignore WlSeat);
delegate_noop!(Drops: WlDataDeviceManager);
