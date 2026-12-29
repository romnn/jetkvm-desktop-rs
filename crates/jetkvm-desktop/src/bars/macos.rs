//! Puts the painted bars in the viewer's native fullscreen space at the normal window level.

use egui::{ColorImage, Pos2, Rect, pos2};
use objc2::rc::Retained;
use objc2::runtime::NSObject;
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSBackingStoreType, NSBitmapImageRep, NSColor, NSDeviceRGBColorSpace, NSEvent, NSImage,
    NSImageScaling, NSImageView, NSResponder, NSScreen, NSView, NSWindow,
    NSWindowAnimationBehavior, NSWindowCollectionBehavior, NSWindowOrderingMode, NSWindowStyleMask,
};
use objc2_foundation::{NSObjectProtocol as _, NSPoint, NSRect, NSSize};
use winit::window::Window;

use super::Display;
use super::camera;
use super::layer::Drawing;
use crate::native::appkit_window;

#[derive(Default)]
pub struct Windows {
    screen: Option<Screen>,
    images: [Option<BarWindow>; 2],
    shown: Option<Display>,
}

struct Screen {
    parent: Retained<NSWindow>,
    areas: [Rect; 2],
    scale: f32,
    hovered: bool,
}

impl Windows {
    /// Reads the display of the fullscreen viewer, including the space that `AppKit` keeps above it.
    pub fn follow(&mut self, viewer: Option<&Window>) {
        self.screen = viewer.and_then(Screen::of);
    }

    pub fn place(&self) -> Option<([Rect; 2], f32, bool)> {
        let screen = self.screen.as_ref()?;
        Some((screen.areas, screen.scale, screen.hovered))
    }

    pub fn is_showing(&self) -> bool {
        self.images.iter().any(Option::is_some)
    }

    /// Removes the children even if the viewer stops drawing, for example when it leaves full screen.
    pub fn keep(&mut self, expected: Option<Display>) {
        if self.shown.is_some_and(|shown| !shown.same_camera(expected)) {
            self.images = [None, None];
            self.shown = None;
        }
    }

    /// A finished job can belong to a screen or theme that the viewer has already left.
    pub(super) fn present(
        &mut self,
        display: Display,
        expected: Option<Display>,
        images: &[Option<Drawing>; 2],
    ) {
        let Some(screen) = &self.screen else { return };
        if !display.same_camera(expected) {
            return;
        }
        for ((panel, drawing), area) in self.images.iter_mut().zip(images).zip(screen.areas) {
            if let Some(drawing) = drawing {
                if let Some(panel) = panel {
                    panel.paint(drawing);
                } else {
                    *panel = BarWindow::new(&screen.parent, area, drawing);
                }
            } else {
                *panel = None;
            }
        }
        self.shown = Some(display);
    }
}

impl Screen {
    fn of(viewer: &Window) -> Option<Self> {
        let parent = appkit_window(viewer).ok()?;
        if !parent.styleMask().contains(NSWindowStyleMask::FullScreen) || !parent.isOnActiveSpace()
        {
            return None;
        }
        let screen = parent.screen()?;
        // The safe area and both auxiliary areas arrived together in macOS 12.
        if !screen.respondsToSelector(sel!(safeAreaInsets)) {
            return None;
        }
        let inset = super::narrow(screen.safeAreaInsets().top);
        if inset <= 0.0 {
            return None;
        }
        let view = parent.contentView()?;
        let drawable = parent.convertRectToScreen(view.convertRect_toView(view.bounds(), None));
        let scale = super::narrow(screen.backingScaleFactor());
        let areas = camera::areas(
            rect(screen.frame()),
            rect(drawable),
            inset,
            [
                screen.auxiliaryTopLeftArea(),
                screen.auxiliaryTopRightArea(),
            ]
            .map(rect),
            scale,
        )?;
        let pointer = point(NSEvent::mouseLocation());
        let hovered = areas.iter().any(|area| area.contains(pointer));
        Some(Self {
            parent,
            areas,
            scale,
            hovered,
        })
    }
}

define_class!(
    // SAFETY: `CameraWindow` adds no instance variables and does not implement `Drop`.
    #[allow(
        unsafe_code,
        reason = "objc2::define_class! forwards only allow, not expect, to its generated unsafe impls"
    )]
    #[unsafe(super(NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    struct CameraWindow;

    impl CameraWindow {
        // Keeps the requested camera strip frame so AppKit never pushes the bar over the picture.
        // SAFETY: `constrainFrameRect:toScreen:` matches the signature declared by `NSWindow`.
        #[unsafe(method(constrainFrameRect:toScreen:))]
        fn constrain_frame_rect(
            _this: &Self,
            frame_rect: NSRect,
            _screen: Option<&NSScreen>,
        ) -> NSRect {
            frame_rect
        }
    }
);

struct BarWindow {
    window: Retained<CameraWindow>,
    view: Retained<NSImageView>,
    area: Rect,
}

impl BarWindow {
    fn new(parent: &NSWindow, area: Rect, drawing: &Drawing) -> Option<Self> {
        let main = MainThreadMarker::from(parent);
        let frame = frame(area);
        let contents = image_frame(area, drawing.rect);
        let image = image(&drawing.pixels, contents.size, main)?;
        let this = CameraWindow::alloc(main).set_ivars(());
        // SAFETY: The window is initialized on the main thread and its owned reference controls its lifetime.
        #[expect(unsafe_code, reason = "AppKit creates the borderless child window")]
        let window = unsafe {
            let window: Retained<CameraWindow> = msg_send![
                super(this),
                initWithContentRect: frame,
                styleMask: NSWindowStyleMask::Borderless,
                backing: NSBackingStoreType::Buffered,
                defer: false,
            ];
            window.setReleasedWhenClosed(false);
            window
        };
        window.setCollectionBehavior(NSWindowCollectionBehavior::FullScreenAuxiliary);
        window.setAnimationBehavior(NSWindowAnimationBehavior::None);
        window.setHasShadow(false);
        window.setOpaque(false);
        window.setBackgroundColor(Some(&NSColor::clearColor()));
        window.setIgnoresMouseEvents(true);
        window.setExcludedFromWindowsMenu(true);
        let view = NSImageView::imageViewWithImage(&image, main);
        view.setImageScaling(NSImageScaling::ScaleNone);
        view.setFrame(contents);
        let content =
            NSView::initWithFrame(NSView::alloc(main), NSRect::new(NSPoint::ZERO, frame.size));
        content.addSubview(&view);
        window.setContentView(Some(&content));
        window.setFrame_display(frame, false);
        // SAFETY: The newly created child has no descendants, so the attachment cannot form a cycle.
        #[expect(
            unsafe_code,
            reason = "AppKit attaches the child to its fullscreen parent"
        )]
        unsafe {
            parent.addChildWindow_ordered(&window, NSWindowOrderingMode::Above);
        }
        Some(Self { window, view, area })
    }

    fn paint(&self, drawing: &Drawing) {
        let frame = image_frame(self.area, drawing.rect);
        let main = MainThreadMarker::from(&*self.window);
        if let Some(image) = image(&drawing.pixels, frame.size, main) {
            self.view.setImage(Some(&image));
            self.view.setFrame(frame);
        }
    }
}

impl Drop for BarWindow {
    fn drop(&mut self) {
        // Ordering out also detaches the window from the fullscreen parent.
        self.window.orderOut(None);
    }
}

fn image(pixels: &ColorImage, size: NSSize, main: MainThreadMarker) -> Option<Retained<NSImage>> {
    let [width, height] = pixels.resolution();
    let bytes = pixels.as_raw();
    let width = isize::try_from(width).ok()?;
    let height = isize::try_from(height).ok()?;
    // SAFETY: A null plane pointer makes AppKit allocate the requested packed RGBA buffer.
    #[expect(
        unsafe_code,
        reason = "AppKit allocates the bitmap and lends its pixel buffer"
    )]
    let bitmap = unsafe {
        let bitmap = NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            main.alloc(), std::ptr::null_mut(), width, height, 8, 4, true, false,
            NSDeviceRGBColorSpace, width * 4, 32,
        )?;
        // SAFETY: The allocated bitmap has exactly four bytes per pixel and has not been shared.
        bitmap
            .bitmapData()
            .copy_from_nonoverlapping(bytes.as_ptr(), bytes.len());
        bitmap
    };
    bitmap.setSize(size);
    let image = NSImage::initWithSize(main.alloc(), size);
    image.addRepresentation(&bitmap);
    Some(image)
}

fn point(point: NSPoint) -> Pos2 {
    pos2(super::narrow(point.x), super::narrow(-point.y))
}

fn rect(rect: NSRect) -> Rect {
    Rect::from_min_max(
        point(NSPoint::new(
            rect.origin.x,
            rect.origin.y + rect.size.height,
        )),
        point(NSPoint::new(rect.origin.x + rect.size.width, rect.origin.y)),
    )
}

fn frame(rect: Rect) -> NSRect {
    NSRect::new(
        NSPoint::new(f64::from(rect.left()), f64::from(-rect.bottom())),
        NSSize::new(f64::from(rect.width()), f64::from(rect.height())),
    )
}

fn image_frame(area: Rect, drawing: Rect) -> NSRect {
    frame(drawing.translate(-area.left_bottom().to_vec2()))
}
