use color_eyre::eyre::{self, OptionExt as _};
use jetkvm_desktop_video::FrameSize;
use winit::dpi::PhysicalSize;
use winit::raw_window_handle::{
    HasDisplayHandle as _, HasWindowHandle as _, RawDisplayHandle, RawWindowHandle,
};
use winit::window::Window;
use x11_dl::xlib_xcb::Xlib_xcb;
use x11rb::connection::Connection as _;
use x11rb::properties::{AspectRatio, WmSizeHints};
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};
use x11rb::xcb_ffi::XCBConnection;

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        state: b"_NET_WM_STATE".as_slice(),
        vertical: b"_NET_WM_STATE_MAXIMIZED_VERT".as_slice(),
        horizontal: b"_NET_WM_STATE_MAXIMIZED_HORZ".as_slice(),
        hidden: b"_NET_WM_STATE_HIDDEN".as_slice(),
        fullscreen: b"_NET_WM_STATE_FULLSCREEN".as_slice(),
    }
}

pub(super) fn constrain(
    window: &Window,
    picture: FrameSize,
    inner: Option<PhysicalSize<u32>>,
) -> eyre::Result<Option<PhysicalSize<u32>>> {
    let (RawDisplayHandle::Xlib(display), RawWindowHandle::Xlib(handle)) = (
        window.display_handle()?.as_raw(),
        window.window_handle()?.as_raw(),
    ) else {
        eyre::bail!("the viewer has no X11 window");
    };
    let id = u32::try_from(handle.window)?;
    let display = display
        .display
        .ok_or_eyre("the viewer has no X11 display")?;
    let xlib = Xlib_xcb::open()?;
    // SAFETY: winit owns the display and its XCB connection for the lifetime of the borrowed window.
    #[expect(unsafe_code, reason = "Xlib lends its XCB connection as a pointer")]
    let connection = unsafe {
        let xcb = (xlib.XGetXCBConnection)(display.as_ptr().cast());
        XCBConnection::from_raw_xcb_connection(xcb, false)?
    };
    // Request the atoms and size hints in the same round trip.
    let atoms = Atoms::new(&connection)?;
    let hints = WmSizeHints::get_normal_hints(&connection, id)?;
    let proposed =
        inner.and_then(|inner| super::fit(picture, inner, super::room_below(window, inner)?));
    let inner = inner.unwrap_or_else(|| window.inner_size());
    let mut hints = hints.reply()?.unwrap_or_default();
    let had_aspect = hints.aspect.is_some();
    let arranged = arranged(&connection, id, atoms.reply()?)?;
    let size = constrain_hints(&mut hints, picture, inner, proposed, arranged)?;
    if had_aspect || hints.aspect.is_some() {
        hints.set_normal_hints(&connection, id)?.ignore_error();
        connection.flush()?;
    }
    Ok(size)
}

/// A window manager may resize the window as soon as it sees an aspect hint.
fn constrain_hints(
    hints: &mut WmSizeHints,
    picture: FrameSize,
    inner: PhysicalSize<u32>,
    proposed: Option<PhysicalSize<u32>>,
    arranged: bool,
) -> eyre::Result<Option<PhysicalSize<u32>>> {
    let target = proposed.unwrap_or(inner);
    hints.aspect = if !arranged && target.height == super::picture_height(picture, target.width) {
        let ratio = AspectRatio::new(picture.width.try_into()?, picture.height.try_into()?);
        Some((ratio, ratio))
    } else {
        None
    };
    Ok(proposed.filter(|_| !arranged))
}

/// A window that fills even one axis can be a tile.
fn arranged(connection: &XCBConnection, id: u32, atoms: Atoms) -> eyre::Result<bool> {
    let state = connection
        .get_property(false, id, atoms.state, AtomEnum::ATOM, 0, u32::MAX)?
        .reply()?;
    let arranged = [
        atoms.vertical,
        atoms.horizontal,
        atoms.hidden,
        atoms.fullscreen,
    ];
    Ok(state
        .value32()
        .is_some_and(|mut states| states.any(|atom| arranged.contains(&atom))))
}

#[cfg(test)]
mod tests {
    use super::super::tests::{TALL, WIDE};
    use super::*;
    use googletest::prelude::*;

    #[gtest]
    fn the_desktop_controls_both_the_size_and_the_hint() -> eyre::Result<()> {
        let inner = PhysicalSize::new(800, 600);
        let fit = PhysicalSize::new(800, 450);
        let mut hints = WmSizeHints::default();
        let size = constrain_hints(&mut hints, WIDE, inner, Some(fit), true)?;
        expect_that!(size, none());
        expect_that!(hints.aspect, none());

        let size = constrain_hints(&mut hints, WIDE, inner, Some(fit), false)?;
        expect_that!(size, some(eq(fit)));
        expect_that!(hints.aspect, some(anything()));

        // Even a matching ratio must leave a maximized window free.
        constrain_hints(&mut hints, WIDE, fit, None, true)?;
        expect_that!(hints.aspect, none());
        Ok(())
    }

    #[gtest]
    fn a_height_limited_by_the_screen_releases_the_old_hint() -> eyre::Result<()> {
        let inner = PhysicalSize::new(800, 450);
        let mut hints = WmSizeHints {
            min_size: Some((320, 200)),
            ..WmSizeHints::default()
        };
        constrain_hints(&mut hints, WIDE, inner, None, false)?;
        expect_that!(hints.aspect, some(anything()));
        let capped = PhysicalSize::new(800, 700);
        let size = constrain_hints(&mut hints, TALL, inner, Some(capped), false)?;
        expect_that!(size, some(eq(capped)));
        expect_that!(hints.aspect, none());
        expect_that!(hints.min_size, some(eq((320, 200))));
        Ok(())
    }
}
