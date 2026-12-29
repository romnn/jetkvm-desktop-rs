//! One job at a time paints the bars while the viewer keeps using the last image.

use std::time::Instant;

use egui::{
    Color32, ColorImage, Context, LayerId, Pos2, RawInput, Rect, TextureHandle, TextureOptions,
    Vec2,
};

use super::{Bars, Facts, Mark, Place, Region, Theme, pixels, region};
use crate::drawing::FRAME;
use crate::side::theme;
use crate::tasks::Tasks;
use crate::{UserEvent, WindowProxy};

/// What a change of window, picture or pointer can change.
#[derive(Clone, Copy, PartialEq)]
pub struct Display {
    pub place: Place,
    pub scale: f32,
    pub theme: Theme,
    pub hint: bool,
}

impl Display {
    pub(super) fn camera(self) -> Option<[Rect; 2]> {
        self.place
            .camera
            .filter(|&areas| super::camera_fits(self.theme, areas))
    }

    #[cfg(target_os = "macos")]
    pub fn same_camera(self, expected: Option<Self>) -> bool {
        let Some(areas) = self.camera() else {
            return false;
        };
        expected.is_some_and(|expected| {
            expected.camera() == Some(areas)
                && self.theme == expected.theme
                && self.scale.to_bits() == expected.scale.to_bits()
        })
    }
}

/// Only the next draw takes the newest image, so input alone never presents a change to the bars.
#[derive(Default)]
pub struct Layer {
    facts: Option<Facts>,
    display: Option<Display>,
    artist: Option<Box<Artist>>,
    busy: bool,
    changed: bool,
    next: Option<Instant>,
    image: Option<Image>,
    pub(super) pending: Option<Paint>,
    #[cfg(target_os = "macos")]
    pub camera: super::macos::Windows,
}

struct Image {
    display: Display,
    texture: TextureHandle,
    rect: Rect,
}

pub(super) struct Drawing {
    pub rect: Rect,
    pub pixels: ColorImage,
}

struct Artist {
    context: Context,
    bars: Bars,
    atlas: ColorImage,
    marks: Vec<(Mark, Color32)>,
    scale: f32,
    region: Option<Region>,
}

/// A finished job, sent back to the viewer that asked for it.
pub struct Ready {
    artist: Box<Artist>,
    update: Option<Paint>,
    next: Option<Instant>,
}

pub(super) struct Paint {
    pub display: Display,
    pub images: [Option<Drawing>; 2],
}

/// A finished bar paint waiting to be shown beside the camera.
#[cfg(target_os = "macos")]
pub struct CameraPaint(Paint);

impl std::fmt::Debug for Ready {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Ready").finish_non_exhaustive()
    }
}

impl Layer {
    pub fn tell(&mut self, mut facts: Option<Facts>) {
        if let Some(Facts {
            numbers: Ok(numbers),
            ..
        }) = &mut facts
        {
            let previous = self.facts.as_ref().and_then(|facts| facts.numbers.ok());
            *numbers = numbers.rested(previous);
        }
        if self.facts != facts {
            self.facts = facts;
            self.changed = true;
        }
    }

    pub fn wake_at(&self) -> Option<Instant> {
        self.next
    }

    /// Called between draws, after the window has taken all the input of this round.
    pub fn prepare(
        &mut self,
        display: Option<Display>,
        tasks: &mut Tasks,
        window: &WindowProxy,
    ) -> bool {
        #[cfg(target_os = "macos")]
        {
            self.camera.keep(display);
            if self
                .display
                .is_some_and(|before| before.camera().is_some() && !before.same_camera(display))
            {
                self.display = None;
            }
        }
        let now = Instant::now();
        let Some(display) = display else {
            self.display = None;
            self.next = None;
            return false;
        };
        if self.busy {
            return false;
        }
        if self.display == Some(display)
            && (display.hint || !self.changed)
            && self.next.is_none_or(|due| due > now)
        {
            return false;
        }
        let returning = self.display.replace(display).is_none();
        self.changed = false;
        self.next = None;
        self.busy = true;
        let artist = self.artist.take();
        let facts = self.facts.clone();
        let window = window.clone();
        tasks.spawn_blocking(move || {
            let mut artist = artist.unwrap_or_else(|| Box::new(Artist::new()));
            if returning && display.camera().is_some() {
                artist.region = None;
            }
            let ready = artist.draw(display, facts, now);
            window.tell(UserEvent::Bars(Box::new(ready)));
        });
        true
    }

    /// The next picture can carry the change, or a still picture needs a redraw of its own.
    pub fn take(&mut self, ready: Ready) -> bool {
        self.busy = false;
        self.next = ready.next;
        self.artist = Some(ready.artist);
        let Some(Paint { images, .. }) = &ready.update else {
            return false;
        };
        let changed = self.image.is_some() || images.iter().any(Option::is_some);
        #[cfg(target_os = "macos")]
        let changed = changed || self.camera.is_showing();
        self.pending = ready.update;
        changed
    }

    /// Give egui only the latest image, even if several changes finished between pictures.
    pub fn present(&mut self, context: &Context) {
        let Some(Paint { display, images }) = self
            .pending
            .take_if(|paint| paint.display.camera().is_none())
        else {
            return;
        };
        let [first, _] = images;
        let Some(Drawing { rect, pixels }) = first else {
            self.image = None;
            return;
        };
        let options = TextureOptions::NEAREST;
        let texture = if let Some(Image { mut texture, .. }) = self.image.take() {
            if texture.resolution() == pixels.resolution() {
                texture.set_partial([0, 0], pixels, options);
            } else {
                texture.set(pixels, options);
            }
            texture
        } else {
            context.load_texture("full screen bars", pixels, options)
        };
        self.image = Some(Image {
            display,
            texture,
            rect,
        });
    }

    /// Takes the pending paint for the camera strip, if one is waiting.
    #[cfg(target_os = "macos")]
    pub fn take_camera(&mut self) -> Option<CameraPaint> {
        self.pending
            .take_if(|paint| paint.display.camera().is_some())
            .map(CameraPaint)
    }

    #[cfg(target_os = "macos")]
    pub fn present_camera(&mut self, paint: CameraPaint, expected: Option<Display>) {
        let CameraPaint(Paint { display, images }) = paint;
        self.camera.present(display, expected, &images);
    }

    /// A resize or another theme can put the old image over the picture.
    pub fn show(&self, context: &Context, display: Display) {
        let Some(Region::BesidePicture(bar, _)) = region(display.theme, &display.place) else {
            return;
        };
        display.place.edge(context);
        let Some(image) = &self.image else { return };
        if image.display.theme != display.theme
            || image.display.scale.to_bits() != display.scale.to_bits()
        {
            return;
        }
        if !bar.contains_rect(image.rect) {
            return;
        }
        let uv = Rect::from_min_size(Pos2::ZERO, Vec2::splat(1.0));
        context
            .layer_painter(LayerId::background())
            .with_clip_rect(bar)
            .image(image.texture.id(), image.rect, uv, Color32::WHITE);
    }
}

impl Artist {
    fn new() -> Self {
        let context = Context::default();
        theme::dress(&context);
        Self {
            context,
            bars: Bars::default(),
            atlas: ColorImage::default(),
            marks: Vec::new(),
            scale: 0.0,
            region: None,
        }
    }

    fn draw(mut self: Box<Self>, display: Display, facts: Option<Facts>, now: Instant) -> Ready {
        let Display {
            place,
            scale,
            theme,
            hint,
        } = display;
        let same_theme = self.bars.theme == theme;
        self.bars.set_theme(theme);
        self.bars.tell(facts, now);
        let mut input = RawInput {
            screen_rect: Some(place.screen),
            ..RawInput::default()
        };
        if let Some(viewport) = input.viewports.get_mut(&egui::ViewportId::ROOT) {
            viewport.native_pixels_per_point = Some(scale);
        }
        let mut marks = Vec::new();
        let mut output = self.context.run_pass(input, |context| {
            marks = self.bars.paint(context, &place, now, hint);
        });
        if !output.textures_delta.set.is_empty() {
            self.context.fonts(|fonts| self.atlas = fonts.image());
        }
        output.textures_delta.clear();
        let next = self.bars.moves(now).then_some(now + FRAME);
        let region = region(theme, &place);
        let update = if same_theme
            && self.marks == marks
            && self.scale.to_bits() == scale.to_bits()
            && self.region == region
        {
            None
        } else {
            self.marks = marks;
            self.scale = scale;
            self.region = region;
            let clips = region.map_or([Rect::NOTHING; 2], Region::clips);
            let images = clips.map(|clip| {
                if !clip.is_positive() {
                    return None;
                }
                let (rect, pixels) = pixels::draw(&self.marks, &self.atlas, clip, scale)?;
                Some(Drawing { rect, pixels })
            });
            Some(Paint { display, images })
        };
        Ready {
            artist: self,
            update,
            next,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use googletest::prelude::*;

    use super::*;
    use crate::bars::preview::{Free, State, themes};

    fn display(theme: Theme, free: Free) -> Display {
        Display {
            place: free.place(theme, Pos2::ZERO, egui::vec2(1920.0, 1080.0)),
            scale: 1.5,
            theme,
            hint: false,
        }
    }

    /// Input alone leaves a finished image pending, and a larger picture displaces the old image.
    #[gtest]
    fn only_a_draw_with_room_shows_the_image() -> googletest::Result<()> {
        let context = Context::default();
        let image = |layer: &Layer, display: Display| {
            let output = context.run_pass(RawInput::default(), |ctx| layer.show(ctx, display));
            let clip = output.shapes.iter().find_map(|shape| {
                matches!(shape.shape, egui::Shape::Mesh(_)).then_some(shape.clip_rect)
            });
            output.drop_without_applying_deltas();
            clip
        };
        let tall = display(Theme::Widget, Free::Below(138.0));
        let ready = Box::new(Artist::new()).draw(tall, Some(State::Well.facts()), Instant::now());
        let mut layer = Layer::default();
        expect_true!(layer.take(ready));
        expect_that!(image(&layer, tall), none());
        layer.present(&context);
        let [bar, _] = region(tall.theme, &tall.place).or_fail()?.clips();
        expect_that!(image(&layer, tall), some(eq(bar)));
        let low = display(Theme::Widget, Free::Below(28.0));
        expect_that!(image(&layer, low), none());
        Ok(())
    }

    /// Only Metrics announces a slow connection.
    #[gtest]
    fn a_warning_in_the_bars_is_silent() -> googletest::Result<()> {
        let context = Context::default();
        context.enable_accesskit();
        let display = display(Theme::Alert, Free::Beside(240.0));
        let ready = Box::new(Artist::new()).draw(display, Some(State::Bad.facts()), Instant::now());
        let mut layer = Layer::default();
        expect_true!(layer.take(ready));
        layer.present(&context);
        let mut output = context.run_pass(RawInput::default(), |ctx| layer.show(ctx, display));
        output.textures_delta.clear();
        let tree = output.platform_output.accesskit_update.or_fail()?;
        expect_false!(tree.nodes.iter().any(|(_, node)| node.live().is_some()));
        Ok(())
    }

    /// The microphone is invisible at the start of its fade, even though it needs another draw.
    #[gtest]
    fn the_microphone_wakes_a_black_alert_bar() -> googletest::Result<()> {
        let display = display(Theme::Alert, Free::Beside(96.0));
        let now = Instant::now();
        let well = Box::new(Artist::new()).draw(display, Some(State::Well.facts()), now);
        let facts = State::Microphone.facts();
        let start = well.artist.draw(display, Some(facts.clone()), now);
        expect_that!(start.next, some(eq(now + FRAME)));
        expect_true!(start.update.is_none());
        let end = start
            .artist
            .draw(display, Some(facts), now + Duration::from_millis(300));
        expect_that!(end.next, none());
        let Some(Paint {
            images: [Some(Drawing { pixels, .. }), _],
            ..
        }) = end.update
        else {
            return fail!("the microphone never appeared");
        };
        expect_true!(pixels.pixels().iter().any(|pixel| *pixel != Color32::BLACK));
        Ok(())
    }

    #[gtest]
    fn the_hint_uses_the_corner_of_its_theme() -> googletest::Result<()> {
        for theme in themes() {
            let mut display = display(theme, Free::Below(138.0));
            display.hint = true;
            let ready = Box::new(Artist::new()).draw(display, None, Instant::now());
            let Some(Paint {
                images: [Some(Drawing { rect, pixels }), _],
                ..
            }) = ready.update
            else {
                return fail!("no hint for {theme:?}");
            };
            let [bar, _] = region(theme, &display.place).or_fail()?.clips();
            expect_true!(bar.contains_rect(rect));
            expect_true!(pixels.pixels().iter().any(|pixel| pixel.r() > 100));
            let right = matches!(theme, Theme::Widget | Theme::Path);
            let bottom = matches!(theme, Theme::Quiet | Theme::Alert);
            expect_that!(rect.center().x > bar.center().x, eq(right), "{theme:?}");
            expect_that!(
                rect.center().y > bar.center().y + 10.0,
                eq(bottom),
                "{theme:?}"
            );
        }
        Ok(())
    }

    #[gtest]
    fn camera_bars_fit_at_retina_scale_with_no_space_around_the_picture() -> googletest::Result<()>
    {
        use strum::VariantArray as _;

        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(1280.0, 830.0));
        let picture = screen.with_min_y(30.0);
        let strip = screen.with_max_y(picture.top());
        let auxiliary = [strip.with_max_x(560.0), strip.with_min_x(720.0)];
        let areas = super::super::camera::areas(screen, picture, 30.0, auxiliary, 2.0).or_fail()?;
        for theme in themes() {
            for &state in State::VARIANTS {
                let display = Display {
                    theme,
                    place: Place {
                        screen,
                        picture,
                        camera: Some(areas),
                        is_looked_at: false,
                    },
                    scale: 2.0,
                    hint: false,
                };
                let facts = Facts {
                    name: "Studio editing workstation with a very long name".to_owned(),
                    ..state.facts()
                };
                let ready = Box::new(Artist::new()).draw(display, Some(facts), Instant::now());
                let paint = ready.update.or_fail()?;
                for (area, drawing) in areas.into_iter().zip(&paint.images) {
                    if let Some(Drawing { rect, .. }) = drawing {
                        expect_true!(area.contains_rect(*rect), "{theme:?} {state:?}");
                        expect_false!(rect.intersect(picture).is_positive(), "{theme:?} {state:?}");
                    }
                }
                for (mark, _) in &ready.artist.marks {
                    let bounds = pixels::bounds(mark);
                    expect_true!(
                        areas.iter().any(|area| area.contains_rect(bounds)),
                        "{theme:?} {state:?} {bounds:?}"
                    );
                }
                if matches!(
                    theme,
                    Theme::Quiet | Theme::Widget | Theme::Path | Theme::Terminal
                ) {
                    expect_true!(
                        paint.images.iter().all(Option::is_some),
                        "{theme:?} {state:?}"
                    );
                }
            }
        }
        Ok(())
    }

    /// Short labels on opposite sides of the camera produce two tight bitmaps rather than spanning the gap.
    #[gtest]
    fn camera_bitmaps_only_cover_their_own_marks() -> googletest::Result<()> {
        let (screen, viewer, auxiliary) = super::super::camera::preview_areas();
        let areas = super::super::camera::areas(screen, viewer, 37.0, auxiliary, 2.0).or_fail()?;
        let display = Display {
            theme: Theme::Quiet,
            place: Place {
                screen,
                picture: viewer,
                camera: Some(areas),
                is_looked_at: false,
            },
            scale: 2.0,
            hint: false,
        };
        let ready =
            Box::new(Artist::new()).draw(display, Some(State::Well.facts()), Instant::now());
        let [Some(left), Some(right)] = ready.update.or_fail()?.images else {
            return fail!("quiet camera bars should paint both sides");
        };
        let [left_area, right_area] = areas;
        expect_true!(left_area.contains_rect(left.rect));
        expect_true!(right_area.contains_rect(right.rect));
        // Neither bitmap reaches across the empty half of its rectangle toward the camera notch.
        expect_that!(left.rect.width(), lt(left_area.width() * 0.5));
        expect_that!(right.rect.width(), lt(right_area.width() * 0.5));
        Ok(())
    }

    /// At 1024-point scaling, Terminal falls back to the bar below a 1080p picture instead of clipping.
    #[gtest]
    fn terminal_falls_back_below_the_picture_when_camera_areas_are_too_narrow()
    -> googletest::Result<()> {
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(1024.0, 665.0));
        let viewer = screen.with_min_y(25.0);
        let strip = screen.with_max_y(viewer.top());
        let auxiliary = [strip.with_max_x(448.0), strip.with_min_x(576.0)];
        let areas = super::super::camera::areas(screen, viewer, 25.0, auxiliary, 2.0).or_fail()?;
        // A 1080p picture centered in the 1024x640 viewer leaves 32 points below it.
        let picture = Rect::from_min_size(egui::pos2(0.0, 32.0), egui::vec2(1024.0, 576.0));
        let viewer_screen = Rect::from_min_size(Pos2::ZERO, viewer.size());
        let display = Display {
            theme: Theme::Terminal,
            place: Place {
                screen: viewer_screen,
                picture,
                camera: Some(areas),
                is_looked_at: false,
            },
            scale: 2.0,
            hint: false,
        };
        let below = Rect::from_min_max(egui::pos2(0.0, picture.bottom()), viewer_screen.max);
        expect_false!(super::super::camera_fits(Theme::Terminal, areas));
        expect_that!(
            region(Theme::Terminal, &display.place),
            some(eq(Region::BesidePicture(below, super::super::Shape::Low)))
        );
        // Painting and presenting through `Layer` shows Terminal in the bar below the picture.
        let ready = Box::new(Artist::new()).draw(
            display,
            Some(State::EncodeUnknown.facts()),
            Instant::now(),
        );
        let Some(Paint {
            images: [Some(Drawing { rect, .. }), None],
            ..
        }) = &ready.update
        else {
            return fail!("expected a single bar image below the picture");
        };
        expect_true!(below.contains_rect(*rect));
        let mut has_name = false;
        let mut has_decode = false;
        for (mark, _) in &ready.artist.marks {
            expect_true!(below.contains_rect(pixels::bounds(mark)));
            if let super::super::sheet::Form::Text(galley) = &mark.form {
                has_name |= galley.text() == "workbench";
                has_decode |= galley.text() == "decode";
            }
        }
        expect_true!(has_name);
        expect_true!(has_decode);
        let mut layer = Layer::default();
        expect_true!(layer.take(ready));
        let context = Context::default();
        layer.present(&context);
        let output = context.run_pass(RawInput::default(), |ctx| layer.show(ctx, display));
        let drew_below = output
            .shapes
            .iter()
            .any(|shape| matches!(shape.shape, egui::Shape::Mesh(_)) && shape.clip_rect == below);
        output.drop_without_applying_deltas();
        expect_true!(drew_below);

        // With no room below or beside the picture, Terminal stays off while Quiet still fits.
        let filled = Place {
            screen: viewer_screen,
            picture: viewer_screen,
            camera: Some(areas),
            is_looked_at: false,
        };
        expect_false!(filled.fits(Theme::Terminal));
        expect_that!(
            region(Theme::Quiet, &filled),
            some(eq(Region::BesideCamera(areas)))
        );

        // Both camera rectangles must fit: a wide left side and narrow right side still falls back.
        let asymmetric = [
            strip.with_max_x(668.0),
            strip.with_min_x(668.0).with_max_x(1024.0),
        ];
        expect_false!(super::super::camera_fits(Theme::Terminal, asymmetric));
        Ok(())
    }
}
