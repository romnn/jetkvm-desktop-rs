use color_eyre::eyre;
use jetkvm_desktop_video::FrameSize;
use objc2::runtime::NSObjectProtocol as _;
use objc2::sel;
use objc2_core_foundation::CGSize;
use winit::dpi::PhysicalSize;
use winit::window::Window;

pub(super) fn constrain(
    window: &Window,
    picture: FrameSize,
    inner: Option<PhysicalSize<u32>>,
) -> eyre::Result<Option<PhysicalSize<u32>>> {
    let native = crate::native::appkit_window(window)?;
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
