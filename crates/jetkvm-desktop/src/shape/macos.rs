use color_eyre::eyre::{self, OptionExt as _};
use jetkvm_desktop_video::FrameSize;
use objc2::runtime::NSObjectProtocol as _;
use objc2::sel;
use objc2_app_kit::NSView;
use objc2_core_foundation::CGSize;
use winit::dpi::PhysicalSize;
use winit::raw_window_handle::{HasWindowHandle as _, RawWindowHandle};
use winit::window::Window;

pub(super) fn constrain(
    window: &Window,
    picture: FrameSize,
    inner: Option<PhysicalSize<u32>>,
) -> eyre::Result<Option<PhysicalSize<u32>>> {
    let RawWindowHandle::AppKit(handle) = window.window_handle()?.as_raw() else {
        eyre::bail!("the viewer has no AppKit view");
    };
    // SAFETY: winit lends its live NSView on the main thread for the lifetime of the window.
    #[expect(unsafe_code, reason = "winit hands out the view as a pointer")]
    let view = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
    let native = view.window().ok_or_eyre("the view has no window")?;
    let size = inner.and_then(|inner| {
        // A tiled window need not be zoomed.
        let tiled = native.respondsToSelector(sel!(cascadingReferenceFrame))
            && native.frame() != native.cascadingReferenceFrame();
        if window.fullscreen().is_some()
            || tiled
            || native.inLiveResize()
            || native.isZoomed()
            || native.isMiniaturized()
        {
            return None;
        }
        super::fit(picture, inner, super::room_below(window, inner)?)
    });
    native.setContentAspectRatio(CGSize::new(
        f64::from(picture.width),
        f64::from(picture.height),
    ));
    Ok(size)
}
