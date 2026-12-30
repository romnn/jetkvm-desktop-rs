//! The desktop cursor over a picture that leaves the pointer to the viewer.
//!
//! It is the one of the user's own desktop, which is where a click made now lands.
//! So nothing here ever moves it: only its shape comes from the target, and may come late.

use std::io;

use egui::CursorIcon;
use image::imageops::{self, FilterType};
use image::{ImageFormat, ImageReader, ImageResult, Limits, RgbaImage};
use jetkvm_desktop_client::pointer::{Look, Shape};
use winit::event_loop::ActiveEventLoop;
#[cfg(target_os = "macos")]
use winit::platform::macos::CustomCursorSourceExtMacOS as _;
use winit::window::{CustomCursor, CustomCursorSource, Window};

use crate::graphics;

/// The longest side of an image that is taken from the target.
const MOST_PIXELS: u32 = 512;

/// What both sides of a cursor are a multiple of under Wayland.
///
/// A compositor there can end the whole program over one that the scale of a display does not divide, or
/// that is smaller than a point.
/// Which scale counts there only winit knows, and this fits all of 1 to 4.
const SIDE_STEP: u32 = 12;

/// What the window shows over the video.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Pointer {
    Hidden,
    Local(f64),
}

/// The cursor of the viewer's window, which egui sets over its panels.
#[derive(Default)]
pub struct Cursor {
    /// The target's last shape, or `None` for the arrow of this desktop.
    image: Option<Image>,
    /// Whether the target hid it, and the user has not moved it since.
    hidden: bool,
    /// The image as the window needs it, as far as it takes that.
    fitted: Option<(Fit, Option<CustomCursor>)>,
    /// The icon that egui gave the window last; `None` once the mouse has left, as egui sets it anew then.
    egui: Option<CursorIcon>,
    set: Set,
}

/// What the image is made for.
#[derive(Clone, Copy, PartialEq)]
struct Fit {
    size: (u32, u32),
    /// How many pixels the display has for a point, which macOS wants to know.
    #[cfg(target_os = "macos")]
    pixels_per_point: f64,
}

/// What the window's cursor is.
#[derive(Default, PartialEq)]
enum Set {
    /// What egui chose.
    #[default]
    Egui,
    Hidden,
    Image(CustomCursor),
}

impl Cursor {
    /// Takes how the pointer looks on the target.
    pub fn take(&mut self, look: &Look) {
        self.hidden = matches!(look, Look::Hidden | Look::Caught);
        let shape = match look {
            // It comes back with the shape it had.
            Look::Hidden | Look::Caught => return,
            Look::Unknown => None,
            Look::Shape(shape) => Some(shape),
        };
        self.fitted = None;
        self.image = shape.and_then(|shape| {
            Image::read(shape)
                .inspect_err(|err| tracing::warn!(%err, "the computer's pointer has no image"))
                .ok()
        });
    }

    /// Shows it again: whoever moves the mouse has to see where it is.
    pub fn on_move(&mut self) {
        self.hidden = false;
    }

    /// Moving the mouse can reveal a hidden local pointer only on a picture that calls for one.
    pub fn over_picture(&self, local_pointer: bool, scale: f64) -> Pointer {
        if local_pointer && !self.hidden {
            Pointer::Local(scale)
        } else {
            Pointer::Hidden
        }
    }

    /// Gives the window its cursor, after egui has handled the output of a pass with `icon`, which is
    /// `None` when the mouse is elsewhere.
    ///
    /// Outside the video and over panels, `pointer` is `None`.
    ///
    /// egui sets a cursor only when it wants another one, and this does the same: on Wayland, winit copies
    /// the image each time, and a pass follows every move.
    pub fn show(
        &mut self,
        window: &Window,
        event_loop: &ActiveEventLoop,
        icon: Option<CursorIcon>,
        pointer: Option<Pointer>,
        held: bool,
    ) {
        let was_hidden = self.set == Set::Hidden;
        if self.egui != icon {
            self.egui = icon;
            self.set = Set::Egui;
        }
        let wanted = match pointer.filter(|_| !held && icon == Some(CursorIcon::Default)) {
            Some(Pointer::Local(scale)) => self
                .fitted(window, event_loop, scale)
                .map_or(Set::Egui, Set::Image),
            Some(Pointer::Hidden) => Set::Hidden,
            None if held => Set::Hidden,
            None => Set::Egui,
        };
        if wanted == self.set {
            if was_hidden && wanted != Set::Hidden {
                window.set_cursor_visible(true);
            }
            return;
        }
        match &wanted {
            // Only its default icon gives way to another cursor.
            Set::Egui => window.set_cursor(winit::window::CursorIcon::Default),
            Set::Image(image) => window.set_cursor(image.clone()),
            Set::Hidden => {}
        }
        window.set_cursor_visible(wanted != Set::Hidden);
        self.set = wanted;
    }

    /// Returns the image for a picture that is drawn at `scale`.
    fn fitted(
        &mut self,
        window: &Window,
        event_loop: &ActiveEventLoop,
        scale: f64,
    ) -> Option<CustomCursor> {
        let image = self.image.as_ref()?;
        let fit = Fit {
            size: image.size_at(scale),
            #[cfg(target_os = "macos")]
            pixels_per_point: window.scale_factor(),
        };
        if self
            .fitted
            .as_ref()
            .is_none_or(|(before, _)| *before != fit)
        {
            let mut image = image.resized(fit.size);
            // winit passes the pixels on as they are: X11 and macOS want them premultiplied, these not.
            let is_on_wayland = graphics::is_on_wayland(window);
            if cfg!(windows) || is_on_wayland {
                image.divide_by_alpha();
            }
            if is_on_wayland {
                image = image.padded();
            }
            let source = image.into_source();
            #[cfg(target_os = "macos")]
            let source = source.map(|source| source.with_scale_factor(fit.pixels_per_point));
            let cursor = source.map(|source| event_loop.create_custom_cursor(source));
            self.fitted = Some((fit, cursor));
        }
        self.fitted.as_ref()?.1.clone()
    }
}

/// The image of a pointer.
#[derive(Debug, Clone, PartialEq)]
struct Image {
    /// Premultiplied with alpha, so that scaling takes no color from a pixel that nobody sees.
    pixels: RgbaImage,
    hot_spot: (u32, u32),
}

impl Image {
    fn read(shape: &Shape) -> ImageResult<Self> {
        let mut reader = ImageReader::with_format(io::Cursor::new(&shape.png), ImageFormat::Png);
        let mut limits = Limits::default();
        limits.max_image_width = Some(MOST_PIXELS);
        limits.max_image_height = Some(MOST_PIXELS);
        reader.limits(limits);
        let mut pixels = reader.decode()?.into_rgba8();
        for pixel in pixels.pixels_mut() {
            let [colors @ .., alpha] = &mut pixel.0;
            for color in colors {
                *color = share(u16::from(*color) * u16::from(*alpha), u8::MAX);
            }
        }
        Ok(Self {
            pixels,
            hot_spot: shape.hot_spot,
        })
    }

    /// Returns its width and height in a picture that is drawn at `scale`.
    fn size_at(&self, scale: f64) -> (u32, u32) {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a side has far fewer pixels than u32 can count, and not less than one"
        )]
        let scaled = |side: u32| (f64::from(side) * scale).round().max(1.0) as u32;
        let (width, height) = self.pixels.dimensions();
        (scaled(width), scaled(height))
    }

    fn resized(&self, (width, height): (u32, u32)) -> Self {
        // The middle of the pixel that points is inside the one that points afterwards.
        let at = |place: u32, before: u32, side: u32| {
            let place = (2 * u64::from(place) + 1) * u64::from(side) / (2 * u64::from(before));
            u32::try_from(place).unwrap_or(u32::MAX).min(side - 1)
        };
        let (x, y) = self.hot_spot;
        Self {
            pixels: imageops::resize(&self.pixels, width, height, FilterType::Triangle),
            hot_spot: (
                at(x, self.pixels.width(), width),
                at(y, self.pixels.height(), height),
            ),
        }
    }

    /// Adds clear pixels on the right and at the bottom, up to the next [`SIDE_STEP`].
    fn padded(self) -> Self {
        let [width, height] = [self.pixels.width(), self.pixels.height()]
            .map(|side| side.next_multiple_of(SIDE_STEP));
        let mut pixels = RgbaImage::new(width, height);
        imageops::replace(&mut pixels, &self.pixels, 0, 0);
        Self { pixels, ..self }
    }

    fn divide_by_alpha(&mut self) {
        for pixel in self.pixels.pixels_mut() {
            let [colors @ .., alpha] = &mut pixel.0;
            for color in colors {
                *color = share(u16::from(*color) * u16::from(u8::MAX), *alpha);
            }
        }
    }

    /// Returns `None` where it is too large for a cursor.
    fn into_source(self) -> Option<CustomCursorSource> {
        let (width, height) = self.pixels.dimensions();
        let (x, y) = self.hot_spot;
        let [width, height, x, y] =
            [width, height, x, y].map(|pixels| u16::try_from(pixels).unwrap_or(u16::MAX));
        CustomCursor::from_rgba(self.pixels.into_raw(), width, height, x, y)
            .inspect_err(|err| tracing::warn!(%err, "the computer's pointer does not fit"))
            .ok()
    }
}

/// Returns `amount / whole`, rounded and at most 255, and nothing of nothing.
fn share(amount: u16, whole: u8) -> u8 {
    let whole = u16::from(whole);
    let rounded = amount.saturating_add(whole / 2).checked_div(whole);
    u8::try_from(rounded.unwrap_or(0)).unwrap_or(u8::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use image::Rgba;

    const RED: Rgba<u8> = Rgba([255, 0, 0, 255]);
    /// Its color shows nowhere.
    const CLEAR_GREEN: Rgba<u8> = Rgba([0, 255, 0, 0]);

    fn shape(pixels: &RgbaImage, hot_spot: (u32, u32)) -> googletest::Result<Shape> {
        let mut png = io::Cursor::new(Vec::new());
        pixels.write_to(&mut png, ImageFormat::Png)?;
        Ok(Shape {
            png: png.into_inner(),
            hot_spot,
        })
    }

    /// Red on the left and clear on the right, pointing with the last red column.
    fn half_red() -> googletest::Result<Shape> {
        let half = |x, _| if x < 20 { RED } else { CLEAR_GREEN };
        shape(&RgbaImage::from_fn(40, 30, half), (19, 7))
    }

    /// The size follows the picture, the same place points, and no color comes out of what is clear.
    #[gtest]
    fn an_image_has_the_scale_of_the_picture() -> googletest::Result<()> {
        let image = Image::read(&half_red()?)?;
        for (scale, size, hot_spot) in [
            (1.0, (40, 30), (19, 7)),
            (0.5, (20, 15), (9, 3)),
            (1.5, (60, 45), (29, 11)),
            (0.001, (1, 1), (0, 0)),
        ] {
            let mut scaled = image.resized(image.size_at(scale));
            assert_that!(scaled.pixels.dimensions(), eq(size));
            assert_that!(scaled.hot_spot, eq(hot_spot));
            scaled.divide_by_alpha();
            for Rgba([red, green, blue, alpha]) in scaled.pixels.pixels().copied() {
                assert_that!((green, blue), eq((0, 0)));
                assert_that!(red, eq(if alpha == 0 { 0 } else { 255 }));
            }
        }
        Ok(())
    }

    /// The shape keeps its size and its place in an image that every Wayland compositor takes.
    #[gtest]
    fn a_cursor_has_sides_that_every_scale_divides() -> googletest::Result<()> {
        let image = Image::read(&half_red()?)?;
        for (size, sides) in [
            ((1, 1), (12, 12)),
            ((24, 13), (24, 24)),
            ((67, 50), (72, 60)),
        ] {
            let resized = image.resized(size);
            let padded = resized.clone().padded();
            assert_that!(padded.pixels.dimensions(), eq(sides));
            assert_that!(padded.hot_spot, eq(resized.hot_spot));
            for (x, y, pixel) in padded.pixels.enumerate_pixels() {
                let before = resized.pixels.get_pixel_checked(x, y);
                assert_that!(pixel, eq(before.unwrap_or(&Rgba([0; 4]))));
            }
        }
        Ok(())
    }

    /// Typing hides it there and so here, until the hand moves, and it comes back as it was.
    #[gtest]
    fn a_hidden_pointer_comes_back_with_the_hand() -> googletest::Result<()> {
        let mut cursor = Cursor::default();
        cursor.take(&Look::Shape(half_red()?));
        let image = cursor.image.clone();
        assert_that!(image, some(anything()));
        cursor.take(&Look::Hidden);
        assert_that!((cursor.hidden, &cursor.image), eq((true, &image)));
        cursor.on_move();
        assert_that!((cursor.hidden, &cursor.image), eq((false, &image)));
        Ok(())
    }

    /// A shape can arrive before the first picture without a pointer and outlast it when a TV joins.
    #[gtest]
    fn only_the_picture_can_hand_the_pointer_to_the_viewer() -> googletest::Result<()> {
        let mut cursor = Cursor::default();
        assert_that!(cursor.over_picture(false, 1.0), eq(Pointer::Hidden));
        cursor.take(&Look::Shape(half_red()?));
        assert_that!(cursor.over_picture(false, 1.0), eq(Pointer::Hidden));
        assert_that!(cursor.over_picture(true, 0.5), eq(Pointer::Local(0.5)));
        cursor.take(&Look::Hidden);
        assert_that!(cursor.over_picture(true, 0.5), eq(Pointer::Hidden));
        cursor.on_move();
        assert_that!(cursor.over_picture(false, 0.5), eq(Pointer::Hidden));
        assert_that!(cursor.over_picture(true, 0.5), eq(Pointer::Local(0.5)));
        Ok(())
    }

    /// An image that cannot be read, or a huge one, leaves the arrow.
    #[gtest]
    fn without_a_usable_image_there_is_the_arrow() -> googletest::Result<()> {
        let broken = Shape {
            png: b"no image".to_vec(),
            hot_spot: (0, 0),
        };
        let huge = shape(&RgbaImage::new(MOST_PIXELS + 1, 1), (0, 0))?;
        for look in [Look::Shape(broken), Look::Shape(huge), Look::Unknown] {
            let mut cursor = Cursor::default();
            cursor.take(&Look::Shape(half_red()?));
            cursor.take(&look);
            assert_that!(cursor.image, none());
        }
        Ok(())
    }
}
