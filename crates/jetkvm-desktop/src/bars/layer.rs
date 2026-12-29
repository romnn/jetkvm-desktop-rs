//! One job at a time paints the bars while the viewer keeps using the last image.

use std::time::Instant;

use egui::{
    Color32, ColorImage, Context, LayerId, Pos2, RawInput, Rect, TextureHandle, TextureOptions,
    Vec2,
};

use super::{Bars, Facts, Mark, Place, Theme, area, pixels};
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
    pending: Update,
}

struct Image {
    display: Display,
    texture: TextureHandle,
    rect: Rect,
}

struct Artist {
    context: Context,
    bars: Bars,
    atlas: ColorImage,
    marks: Vec<(Mark, Color32)>,
    scale: f32,
    bar: Rect,
}

/// A finished job, sent back to the viewer that asked for it.
pub struct Ready {
    artist: Box<Artist>,
    update: Update,
    next: Option<Instant>,
}

#[derive(Default)]
enum Update {
    #[default]
    Same,
    Clear,
    Paint {
        display: Display,
        rect: Rect,
        pixels: ColorImage,
    },
}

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
        let now = Instant::now();
        if self.busy {
            return false;
        }
        let Some(display) = display else {
            self.display = None;
            self.next = None;
            return false;
        };
        if self.display == Some(display)
            && (display.hint || !self.changed)
            && self.next.is_none_or(|due| due > now)
        {
            return false;
        }
        self.display = Some(display);
        self.changed = false;
        self.next = None;
        self.busy = true;
        let artist = self.artist.take();
        let facts = self.facts.clone();
        let window = window.clone();
        tasks.spawn_blocking(move || {
            let artist = artist.unwrap_or_else(|| Box::new(Artist::new()));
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
        if matches!(ready.update, Update::Same) {
            return false;
        }
        self.pending = ready.update;
        self.image.is_some() || matches!(self.pending, Update::Paint { .. })
    }

    /// Give egui only the latest image, even if several changes finished between pictures.
    pub fn present(&mut self, context: &Context) {
        let options = TextureOptions::NEAREST;
        match std::mem::take(&mut self.pending) {
            Update::Same => {}
            Update::Clear => self.image = None,
            Update::Paint {
                display,
                rect,
                pixels,
            } => {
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
        }
    }

    /// A resize or another theme can put the old image over the picture.
    pub fn show(&self, context: &Context, display: Display) {
        display.place.edge(context);
        let Some(image) = &self.image else { return };
        if image.display.theme != display.theme
            || image.display.scale.to_bits() != display.scale.to_bits()
        {
            return;
        }
        let Some((bar, _)) = area(display.theme, &display.place) else {
            return;
        };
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
            bar: Rect::NOTHING,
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
        let bar = area(theme, &place).map_or(Rect::NOTHING, |(bar, _)| bar);
        let update = if same_theme
            && self.marks == marks
            && self.scale.to_bits() == scale.to_bits()
            && self.bar == bar
        {
            Update::Same
        } else {
            self.marks = marks;
            self.scale = scale;
            self.bar = bar;
            match pixels::draw(&self.marks, &self.atlas, bar, scale) {
                Some((rect, pixels)) => Update::Paint {
                    display,
                    rect,
                    pixels,
                },
                None => Update::Clear,
            }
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
        let (bar, _) = area(tall.theme, &tall.place).or_fail()?;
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
        expect_false!(matches!(start.update, Update::Paint { .. }));
        let end = start
            .artist
            .draw(display, Some(facts), now + Duration::from_millis(300));
        expect_that!(end.next, none());
        let Update::Paint { pixels, .. } = end.update else {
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
            let Update::Paint { rect, pixels, .. } = ready.update else {
                return fail!("no hint for {theme:?}");
            };
            let (bar, _) = area(theme, &display.place).or_fail()?;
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
}
