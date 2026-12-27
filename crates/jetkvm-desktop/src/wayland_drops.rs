//! Files dropped on the viewer under Wayland, which winit 0.30 brings on every other system.
//!
//! winit 0.31 brings them on Wayland too, and this module goes away with it.
//!
//! GNOME tells only one `wl_data_device` of an app about a drag, so the one here has to stay the
//! only one on winit's connection.
//! egui-winit's `smithay-clipboard` would bring another for every window.
//! Without it, all copying and pasting goes through `arboard`, which has a connection of its own,
//! and on GNOME needs Xwayland.

use std::convert::Infallible;
use std::io::PipeReader;
use std::os::fd::AsFd as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use color_eyre::eyre;
use url::Url;
use wayland_client::backend::Backend;
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_data_device::{self, WlDataDevice};
use wayland_client::protocol::wl_data_device_manager::{DndAction, WlDataDeviceManager};
use wayland_client::protocol::wl_data_offer::{self, WlDataOffer};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::{
    Connection, Dispatch, Proxy as _, QueueHandle, delegate_noop, event_created_child,
};
use winit::event_loop::{ActiveEventLoop, OwnedDisplayHandle};
use winit::raw_window_handle::{
    HasDisplayHandle as _, HasWindowHandle as _, RawDisplayHandle, RawWindowHandle,
};
use winit::window::Window;

/// The format in which every file manager offers the files of a drag.
const FILE_LIST: &str = "text/uri-list";

/// Hands `dropped` each file that is dropped on `window` from now on, if that is on Wayland.
///
/// A thread waits for them, as winit's loop does not wake for the events of others.
pub fn watch(
    window: &Window,
    event_loop: &ActiveEventLoop,
    dropped: impl Fn(PathBuf) + Send + 'static,
) {
    let Ok(RawWindowHandle::Wayland(handle)) = window.window_handle().map(|it| it.as_raw()) else {
        return;
    };
    let drops = Drops {
        viewer: handle.surface.addr().get(),
        dropped: Box::new(dropped),
        drag: None,
    };
    let display = event_loop.owned_display_handle();
    let started = std::thread::Builder::new()
        .name("dropped files".into())
        .spawn(move || {
            let Err(err) = drops.run(&display);
            tracing::warn!(%err, "the window takes no dropped files any more");
        });
    if let Err(err) = started {
        tracing::warn!(%err, "the window takes no dropped files");
    }
}

struct Drops {
    /// The address of the viewer's surface, the only one that takes files.
    viewer: usize,
    dropped: Box<dyn Fn(PathBuf) + Send>,
    /// The drag that is over one of the app's windows.
    drag: Option<Drag>,
}

struct Drag {
    offer: WlDataOffer,
    /// The number of the event that brought it.
    serial: u32,
    /// Whether it has files and is over the viewer.
    wanted: bool,
}

impl Drag {
    /// Tells the desktop that a drop would be taken, without which it brings none.
    ///
    /// On GNOME, the window that the drag left can still answer for it a moment later and undo this,
    /// so it is told again whenever the pointer moves.
    fn accept(&self) {
        if self.wanted {
            self.offer.accept(self.serial, Some(FILE_LIST.into()));
            self.offer.set_actions(DndAction::Copy, DndAction::Copy);
        }
    }
}

/// Whether an offer has a list of files.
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
        manager.get_data_device(&seat, &queue, ());
        loop {
            events.blocking_dispatch(&mut self)?;
        }
    }

    /// Takes the files of the `offer` that was dropped.
    ///
    /// An app that never sends their list holds up later drops, and nothing else.
    fn take(&self, offer: &WlDataOffer, connection: &Connection) -> eyre::Result<()> {
        let list = std::io::read_to_string(request_list(offer, connection)?)?;
        offer.finish();
        for file in files(&list) {
            (self.dropped)(file);
        }
        Ok(())
    }
}

/// Asks for the list of files in `offer`, which ends once the other app has written it.
fn request_list(offer: &WlDataOffer, connection: &Connection) -> eyre::Result<PipeReader> {
    let (list, writer) = std::io::pipe()?;
    offer.receive(FILE_LIST.into(), writer.as_fd());
    connection.flush()?;
    Ok(list)
}

/// Returns the local files in a `text/uri-list`, which has one address to a line.
fn files(list: &str) -> impl Iterator<Item = PathBuf> {
    list.lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|address| {
            let url = Url::parse(address)
                .ok()
                .filter(|url| url.scheme() == "file");
            let path = url.and_then(|url| url.to_file_path().ok());
            if path.is_none() {
                tracing::warn!(address, "only local files can be dropped");
            }
            path
        })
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
                let over_viewer = surface.id().as_ptr().addr() == drops.viewer;
                let has_files = offer
                    .data()
                    .is_some_and(|HasFiles(files)| files.load(Ordering::Relaxed));
                let drag = Drag {
                    offer,
                    serial,
                    wanted: over_viewer && has_files,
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
                if let Some(Drag { offer, .. }) = drops.drag.take() {
                    offer.destroy();
                }
            }
            wl_data_device::Event::Drop => {
                if let Some(Drag { offer, wanted, .. }) = drops.drag.take() {
                    // GNOME can drop what only the window before this one accepted.
                    if wanted && let Err(err) = drops.take(&offer, connection) {
                        tracing::warn!(%err, "taking the dropped files failed");
                    }
                    offer.destroy();
                }
            }
            // The clipboard is `arboard`'s.
            wl_data_device::Event::Selection { id: Some(offer) } => offer.destroy(),
            _ => {}
        }
    }
}

impl Dispatch<WlDataOffer, HasFiles> for Drops {
    fn event(
        _: &mut Self,
        _: &WlDataOffer,
        event: wl_data_offer::Event,
        HasFiles(files): &HasFiles,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_offer::Event::Offer { mime_type } = event
            && mime_type == FILE_LIST
        {
            files.store(true, Ordering::Relaxed);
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

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// A file manager's list gives the paths of its files, whatever they are called.
    #[test]
    fn a_list_gives_the_paths_of_its_files() {
        let list = "# copied\r\nfile:///home/me/a%20b.txt\r\nfile://localhost/tmp/%C3%BCber\r\n\
                    trash:///c.txt\r\nfile://elsewhere/d.txt\r\n/tmp/no-address\r\n\
                    file:///tmp/folder/\r\n";
        assert_that!(
            files(list).collect::<Vec<_>>(),
            elements_are![eq("/home/me/a b.txt"), eq("/tmp/über"), eq("/tmp/folder")]
        );
    }
}
