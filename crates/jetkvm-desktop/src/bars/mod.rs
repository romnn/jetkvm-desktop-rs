//! The black bars beside the picture in full screen show how the connection is.
//!
//! While all is well, only digits change, at most once a second.
//! See [ADR 81](../../../../adr/0081-the-bars-beside-the-picture.md).

mod facts;
mod layer;
mod pixels;
mod sheet;
mod table;
mod themes;

#[cfg(any(target_os = "macos", test))]
mod camera;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(test)]
mod preview;

use std::time::Instant;

use egui::{Color32, Context, LayerId, Rect, pos2};
use serde::{Deserialize, Serialize};
use strum::VariantArray as _;

pub use self::facts::{Facts, Jetkvm, Numbers, Stopped};
pub use self::layer::{Display, Layer, Ready};
use self::sheet::{Ink, Mark, Slot};
use self::table::{LYING, Room, STANDING};
use self::themes::{Scene, Shape};
use crate::measure::Part;
use crate::motion::{AT_ONCE, Motion};
use crate::side::theme::{Palette, mix};

/// How the bars look.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    strum::IntoStaticStr,
    strum::VariantArray,
)]
#[serde(rename_all = "kebab-case")]
pub enum Theme {
    /// The name and the latency, small in the corner.
    #[default]
    Quiet,
    /// Black, until something is bad or the microphone is on.
    Alert,
    /// The same in plain words.
    Sentence,
    /// A small card.
    Widget,
    /// The way of the picture as a line.
    Path,
    /// Every number, in green and in a fixed width.
    Terminal,
    /// Nothing at all.
    Off,
}

/// Where the bars are, and how they are looked at.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Place {
    /// The whole screen, in points.
    pub screen: Rect,
    /// The picture in it.
    pub picture: Rect,
    /// The two areas beside the camera, in screen coordinates, when they can hold the bars.
    pub camera: Option<[Rect; 2]>,
    /// Whether everything is bright, as the mouse is over a bar.
    pub is_looked_at: bool,
}

/// What stands beside the picture.
#[derive(Default)]
pub struct Bars {
    theme: Theme,
    /// What is said, once something is known.
    facts: Option<Facts>,
    layout: Option<Layout>,
    /// How long the line of each part is, in milliseconds, and how red it is.
    lengths: Motion<3>,
    alarms: Motion<3>,
    /// How strong everything is, and how much lighter its gray is for that.
    light: Motion<2>,
    /// How far what comes and goes is there, by [`Slot::index`].
    slots: [Motion<1>; Slot::COUNT],
}

/// What is laid out, and what for.
struct Layout {
    theme: Theme,
    region: Region,
    facts: Facts,
    lengths: [f32; 3],
    pixels_per_point: f32,
    /// How much of egui's texture of glyphs was in use.
    ///
    /// Once that is almost full, egui begins a new one, in which these glyphs are elsewhere.
    glyphs: f32,
    marks: Vec<Mark>,
}

impl Bars {
    pub fn new(theme: Theme) -> Self {
        Self {
            theme,
            ..Self::default()
        }
    }

    pub fn set_theme(&mut self, theme: Theme) {
        if self.theme != theme {
            *self = Self::new(theme);
        }
    }

    /// Takes what is known as of `now`, or that nothing is.
    pub fn tell(&mut self, facts: Option<Facts>, now: Instant) {
        let Some(new) = facts else {
            *self = Self::new(self.theme);
            return;
        };
        let before = self.facts.as_ref();
        let timing = |timing| if before.is_some() { timing } else { AT_ONCE };
        if let Ok(numbers) = new.numbers {
            let mut lengths = self.lengths.goal();
            for (length, &part) in lengths.iter_mut().zip(Part::VARIANTS) {
                // A part that nobody measures has the length of a usual one.
                let value = numbers.latency.of(part).unwrap_or(table::UNKNOWN);
                *length = narrow(if before.is_some() {
                    facts::length(f64::from(*length), value)
                } else {
                    value
                });
            }
            self.lengths.aim(lengths, now, timing(table::CHANGE));
        } else if before.is_none() {
            self.lengths.aim([narrow(table::UNKNOWN); 3], now, AT_ONCE);
        }
        let mut alarms = [0.0; 3];
        for (alarm, &part) in alarms.iter_mut().zip(Part::VARIANTS) {
            let is_bad = new.numbers.is_ok() && new.verdict.bad() == Some(part);
            *alarm = f32::from(u8::from(is_bad));
        }
        self.alarms.aim(alarms, now, timing(table::CHANGE));

        let shows_numbers =
            new.numbers.is_ok() && (self.theme != Theme::Alert || new.verdict.bad().is_some());
        for (slot, is_there) in [
            (Slot::Numbers, shows_numbers),
            (
                Slot::Slow,
                shows_numbers && new.verdict != crate::verdict::Verdict::Good,
            ),
            (Slot::Stopped, new.numbers.is_err()),
            (Slot::Microphone, new.microphone),
        ] {
            // It is gone at once.
            let (level, timing) = if is_there {
                (1.0, timing(table::APPEAR))
            } else {
                (0.0, AT_ONCE)
            };
            if let Some(motion) = self.slots.get_mut(slot.index()) {
                motion.aim([level], now, timing);
            }
        }
        self.facts = Some(new);
    }

    /// Paints the bars as of `now`.
    fn paint(
        &mut self,
        context: &Context,
        place: &Place,
        now: Instant,
        hint: bool,
    ) -> Vec<(Mark, Color32)> {
        let Some(region) = region(self.theme, place) else {
            self.layout = None;
            return Vec::new();
        };
        let keys;
        let marks = if hint && let Region::BesideCamera(areas) = region {
            self.layout = None;
            self.light.aim([1.0, 0.0], now, AT_ONCE);
            let painter = context.layer_painter(LayerId::background());
            keys = themes::hint_at_camera(&painter, areas, self.theme);
            &keys
        } else {
            self.shine(place.is_looked_at || hint, now);
            self.lay_out(context, region, now);
            let Some(layout) = &self.layout else {
                return Vec::new();
            };
            &layout.marks
        };
        let colors = Colors::new(self, now);
        marks
            .iter()
            .filter_map(|mark| {
                let color = colors.color(mark);
                (color != Color32::TRANSPARENT).then(|| (mark.clone(), color))
            })
            .collect()
    }

    /// Makes everything bright or lets it rest.
    fn shine(&mut self, is_looked_at: bool, now: Instant) {
        let is_bad = self
            .facts
            .as_ref()
            .is_some_and(|facts| facts.numbers.is_err() || facts.verdict.bad().is_some());
        let (light, timing) = if is_looked_at {
            ([1.0, 0.0], table::TO_BRIGHT)
        } else if is_bad {
            ([table::REST_BAD, 0.0], table::TO_REST)
        } else {
            ([table::REST, 1.0], table::TO_REST)
        };
        let [brightness, _] = self.light.goal();
        let is_first = brightness == 0.0;
        let timing = if is_first { AT_ONCE } else { timing };
        self.light.aim(light, now, timing);
    }

    /// Lays the bars out, unless they are as they were.
    fn lay_out(&mut self, context: &Context, region: Region, now: Instant) {
        let Some(facts) = &self.facts else {
            return;
        };
        let lengths = self.lengths.at(now);
        let pixels_per_point = context.pixels_per_point();
        let glyphs = context.fonts(glyphs_used);
        if let Some(layout) = &mut self.layout
            && layout.theme == self.theme
            && layout.region == region
            && layout.pixels_per_point.to_bits() == pixels_per_point.to_bits()
            && layout.lengths.map(f32::to_bits) == lengths.map(f32::to_bits)
            && layout.glyphs <= glyphs
            && layout.facts == *facts
        {
            layout.glyphs = glyphs;
            return;
        }
        let painter = context.layer_painter(LayerId::background());
        let [area, right] = region.clips();
        let scene = Scene {
            painter: &painter,
            facts,
            lengths,
            shape: region.shape(),
            area,
            right_of_camera: matches!(region, Region::BesideCamera(_)).then_some(right),
        };
        let mut marks = match self.theme {
            Theme::Quiet => scene.quiet(),
            Theme::Alert => scene.alert(),
            Theme::Sentence => scene.sentence(),
            Theme::Widget => scene.widget(),
            Theme::Path => scene.path(),
            Theme::Terminal => scene.terminal(),
            Theme::Off => Vec::new(),
        };
        if let Region::BesidePicture([_, other], shape) = region {
            marks.extend(themes::hint(&painter, other, shape, self.theme));
        }
        self.layout = Some(Layout {
            theme: self.theme,
            region,
            facts: facts.clone(),
            lengths,
            pixels_per_point,
            glyphs: context.fonts(glyphs_used),
            marks,
        });
    }

    /// Whether the bars look different after `now` by themselves.
    pub fn moves(&self, now: Instant) -> bool {
        let Some(layout) = &self.layout else {
            return false;
        };
        let lengths = self.theme == Theme::Widget
            || self.theme == Theme::Path && layout.region.shape().lies();
        self.light.moves(now)
            || matches!(self.theme, Theme::Widget | Theme::Path) && self.alarms.moves(now)
            || lengths && self.lengths.moves(now)
            || layout
                .marks
                .iter()
                .filter_map(|mark| self.slots.get(mark.slot?.index()))
                .any(|slot| slot.moves(now))
    }
}

impl Place {
    pub fn fits(&self, theme: Theme) -> bool {
        region(theme, self).is_some()
    }

    fn edge(&self, context: &Context) {
        let painter = context.layer_painter(LayerId::background());
        let picture = self.picture;
        let outside = picture.expand(table::EDGE);
        let edges = if picture.height() < self.screen.height() {
            [
                outside.with_max_y(picture.top()),
                outside.with_min_y(picture.bottom()),
            ]
        } else {
            [
                outside.with_max_x(picture.left()),
                outside.with_min_x(picture.right()),
            ]
        };
        for edge in edges {
            painter
                .with_clip_rect(edge)
                .rect_filled(edge, 0.0, Color32::from_white_alpha(15));
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Region {
    /// The bar of the theme, and the one on the other side of the picture.
    BesidePicture([Rect; 2], Shape),
    BesideCamera([Rect; 2]),
}

impl Region {
    fn shape(self) -> Shape {
        match self {
            Self::BesidePicture(_, shape) => shape,
            Self::BesideCamera(_) => Shape::Low,
        }
    }

    fn clips(self) -> [Rect; 2] {
        match self {
            Self::BesidePicture(areas, _) | Self::BesideCamera(areas) => areas,
        }
    }
}

/// Returns whether the two areas beside the camera can hold `theme`.
pub fn camera_fits(theme: Theme, areas: [Rect; 2]) -> bool {
    match theme {
        Theme::Off => false,
        Theme::Terminal => themes::terminal_fits_camera(areas),
        _ => true,
    }
}

/// Returns the first place that has room for the theme.
fn region(theme: Theme, place: &Place) -> Option<Region> {
    if theme == Theme::Off {
        return None;
    }
    if let Some(areas) = place.camera
        && camera_fits(theme, areas)
    {
        return Some(Region::BesideCamera(areas));
    }
    let Place {
        screen, picture, ..
    } = *place;
    let below = Rect::from_min_max(pos2(screen.left(), picture.bottom()), screen.max);
    let lies = below.height() > screen.right() - picture.right();
    let (areas, thickness, Room { least, thick }, shapes) = if lies {
        let above = Rect::from_min_max(screen.min, pos2(screen.right(), picture.top()));
        (
            [below, above],
            below.height(),
            LYING,
            [Shape::Low, Shape::Tall],
        )
    } else {
        let left = Rect::from_min_max(screen.min, pos2(picture.left(), screen.bottom()));
        let right = Rect::from_min_max(pos2(picture.right(), screen.top()), screen.max);
        // What has the most to say is out of the way of what the picture ends with.
        let areas = if theme == Theme::Terminal {
            [left, right]
        } else {
            [right, left]
        };
        (areas, right.width(), STANDING, [Shape::Slim, Shape::Wide])
    };
    let [thin_shape, thick_shape] = shapes;
    let shape = if thickness < thick {
        thin_shape
    } else {
        thick_shape
    };
    (thickness >= least).then_some(Region::BesidePicture(areas, shape))
}

/// The color of everything at one moment.
struct Colors {
    palette: Palette,
    light: f32,
    /// How much lighter the gray is, so that it can be read while everything is darker.
    lighter: f32,
    alarms: [f32; 3],
    slots: [f32; Slot::COUNT],
}

impl Colors {
    fn new(bars: &Bars, now: Instant) -> Self {
        let [light, lighter] = bars.light.at(now);
        Self {
            palette: Palette::of(egui::Theme::Dark),
            light,
            lighter,
            alarms: bars.alarms.at(now),
            slots: bars.slots.map(|slot| {
                let [level] = slot.at(now);
                level
            }),
        }
    }

    fn of(&self, ink: Ink) -> Color32 {
        let palette = &self.palette;
        let color = match ink {
            Ink::Strong => palette.ink,
            Ink::Quiet => mix(palette.quiet, table::QUIET_AT_REST, self.lighter),
            Ink::Bad => palette.trouble_ink,
            Ink::Part(part) => {
                let (own, alarm) = match (part, self.alarms) {
                    (Part::Encode, [alarm, _, _]) => (palette.encode, alarm),
                    (Part::Network, [_, alarm, _]) => (palette.network, alarm),
                    (Part::Decode, [_, _, alarm]) => (palette.client, alarm),
                };
                mix(own, palette.trouble, alarm)
            }
            Ink::Idle => palette.idle,
            Ink::Card => table::CARD,
            Ink::CardIdle => table::CARD_IDLE,
            Ink::Black => Color32::BLACK,
            Ink::Key => Color32::from_gray(71),
            Ink::Label => mix(table::LABEL, table::LABEL_AT_REST, self.lighter),
            Ink::Value => table::VALUE,
            Ink::Latency => table::LATENCY,
        };
        // Everything gets darker as one, also what stands on a card, so the color stays opaque.
        mix(Color32::BLACK, color, self.light)
    }

    fn color(&self, mark: &Mark) -> Color32 {
        let level = mark
            .slot
            .and_then(|slot| self.slots.get(slot.index()))
            .copied()
            .unwrap_or(1.0);
        self.of(mark.ink).gamma_multiply(level)
    }
}

fn glyphs_used(fonts: &egui::epaint::FontsView<'_>) -> f32 {
    fonts.font_atlas_fill_ratio()
}

fn narrow(value: f64) -> f32 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a length on the screen needs no more than f32's precision"
    )]
    let value = value as f32;
    value
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use googletest::prelude::*;

    use super::preview::{Free, State, themes};
    use super::sheet::Form;
    use super::*;

    const FORMS: [Free; 4] = [
        Free::Below(60.0),
        Free::Below(138.0),
        Free::Beside(96.0),
        Free::Beside(240.0),
    ];

    /// A text that a bar shows, and where.
    #[derive(Debug, Clone, PartialEq)]
    struct Said {
        text: String,
        place: Rect,
    }

    impl Said {
        fn is_number(&self) -> bool {
            self.text
                .chars()
                .all(|c| c.is_ascii_digit() || " .%ms".contains(c))
        }
    }

    /// The bars of a screen in full HD, and the time in them.
    struct Screen {
        context: Context,
        bars: Bars,
        place: Place,
        now: Instant,
    }

    impl Screen {
        fn new(theme: Theme, free: Free) -> Self {
            let context = Context::default();
            crate::side::theme::dress(&context);
            Self {
                context,
                bars: Bars::new(theme),
                place: free.place(egui::Pos2::ZERO, egui::vec2(1920.0, 1080.0)),
                now: Instant::now(),
            }
        }

        fn paint(&mut self) {
            let Self {
                context,
                bars,
                place,
                now,
            } = self;
            let mut output = context.run_ui(egui::RawInput::default(), |ui| {
                bars.paint(ui.ctx(), place, *now, false);
            });
            output.textures_delta.clear();
        }

        /// Shows `facts` for a second, and returns what it says then.
        fn show(&mut self, facts: Facts) -> Vec<Said> {
            self.bars.tell(Some(facts), self.now);
            self.paint();
            self.now += Duration::from_secs(1);
            self.paint();
            let marks = self.bars.layout.iter().flat_map(|layout| &layout.marks);
            marks
                .filter_map(|mark| match &mark.form {
                    Form::Text(galley) => Some(Said {
                        text: galley.text().to_owned(),
                        place: Rect::from_min_size(mark.at.to_pos2(), galley.size()),
                    }),
                    _ => None,
                })
                .collect()
        }
    }

    /// Returns the facts of a good connection whose parts take this long.
    fn well(encode: f64, network: f64, decode: f64, frames: f64) -> Facts {
        let mut facts = State::Well.facts();
        facts.numbers = Ok(Numbers {
            latency: crate::measure::Latency {
                encode: Some(encode),
                network,
                decode,
            },
            frames,
            loss: Some(0.4),
            rate: Some(9.0),
        });
        facts
    }

    /// Rounding across a half does not make the last digit flicker.
    #[gtest]
    fn numbers_rest_until_the_measurement_moves() -> googletest::Result<()> {
        let first = well(7.0, 8.0, 8.0, 60.0).numbers.ok().or_fail()?;
        let nearby = well(7.6, 7.3, 8.7, 59.4).numbers.ok().or_fail()?;
        expect_that!(nearby.rested(Some(first)), eq(first));
        let changed = well(8.0, 7.0, 9.0, 59.0).numbers.ok().or_fail()?;
        expect_that!(nearby.rested(None), eq(changed));
        expect_that!(changed.rested(Some(first)), eq(changed));
        Ok(())
    }

    /// Small changes in latency and frame rate only change digits.
    #[gtest]
    fn nothing_moves_while_all_is_well() {
        for theme in themes() {
            for free in FORMS {
                let mut screen = Screen::new(theme, free);
                let words = |said: Vec<Said>| -> Vec<Said> {
                    said.into_iter().filter(|said| !said.is_number()).collect()
                };
                let before = words(screen.show(well(7.0, 8.0, 8.0, 60.0)));
                for facts in [
                    well(8.0, 9.0, 9.0, 59.0),
                    well(6.0, 7.0, 9.0, 8.0),
                    well(9.0, 10.0, 7.0, 60.0),
                ] {
                    let after = words(screen.show(facts));
                    // The unit follows its number where that is part of a sentence.
                    if theme != Theme::Sentence {
                        expect_that!(after, eq(&before), "{theme:?} {free:?}");
                    }
                    expect_false!(screen.bars.moves(screen.now), "{theme:?} {free:?}");
                }
            }
        }
    }

    #[gtest]
    fn only_horizontal_paths_animate_the_length_of_a_stroke() {
        for free in FORMS {
            let mut screen = Screen::new(Theme::Path, free);
            screen.show(State::Well.facts());
            screen
                .bars
                .tell(Some(well(7.0, 20.0, 8.0, 60.0)), screen.now);
            screen.paint();
            expect_that!(
                screen.bars.moves(screen.now),
                eq(matches!(free, Free::Below(_)))
            );
        }
    }

    /// The word before an unknown encode time leaves less room for the digits beside the frame rate.
    #[gtest]
    fn the_widget_fits_both_numbers_in_one_row() -> googletest::Result<()> {
        let mut screen = Screen::new(Theme::Widget, Free::Beside(240.0));
        for frames in [60.0, 120.0] {
            let mut facts = State::EncodeUnknown.facts();
            let numbers = facts.numbers.as_mut().ok().or_fail()?;
            numbers.latency.network = 122.0;
            numbers.frames = frames;
            let said = screen.show(facts);
            let word = |text: &str| {
                said.iter()
                    .find(|word| word.text == text)
                    .map(|word| word.place)
            };
            let over = word("over").or_fail()?;
            let latency = word("130").or_fail()?;
            let unit = word("ms").or_fail()?;
            let frames = word(&frames.to_string()).or_fail()?;
            expect_that!(over.right(), lt(latency.left()));
            expect_that!(latency.right(), lt(unit.left()));
            expect_that!(unit.right(), lt(frames.left()));
        }
        Ok(())
    }

    /// A warning leaves the name in place except where the line beside it grows.
    #[gtest]
    fn trouble_moves_nothing() {
        for theme in themes() {
            for free in FORMS {
                if theme == Theme::Path && matches!(free, Free::Below(_)) {
                    continue;
                }
                let mut screen = Screen::new(theme, free);
                let named = |said: &[Said]| {
                    let name = said.iter().find(|said| said.text == "workbench");
                    name.map(|name| name.place)
                };
                let well = screen.show(State::Well.facts());
                for state in [State::Slow, State::Bad] {
                    let said = screen.show(state.facts());
                    if theme != Theme::Alert {
                        expect_that!(named(&said), eq(named(&well)), "{theme:?} {free:?}");
                        expect_that!(named(&said), some(anything()), "{theme:?} {free:?}");
                    }
                }
            }
        }
    }

    /// Even the narrowest bar leaves room around the words and cuts a long name short.
    #[gtest]
    fn everything_has_room() {
        for theme in themes() {
            for free in FORMS {
                for &state in State::VARIANTS {
                    for name in ["workbench", "a-name-much-longer-than-the-space-available"] {
                        let mut screen = Screen::new(theme, free);
                        let facts = Facts {
                            name: name.into(),
                            ..state.facts()
                        };
                        let said = screen.show(facts);
                        let layout = screen.bars.layout.as_ref();
                        let bars = layout.map(|layout| layout.region.clips());
                        for Said { text, place } in said {
                            let has_room = bars
                                .iter()
                                .flatten()
                                .any(|bar| bar.shrink2(egui::vec2(9.5, 4.0)).contains_rect(place));
                            expect_true!(
                                has_room,
                                "{theme:?} {free:?} {state:?}: {text} {place:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    /// The black theme says nothing but what is bad, that the microphone is on, and the way out.
    #[gtest]
    fn alert_is_black_until_something_is_bad() {
        for free in FORMS {
            for (state, says) in [
                (State::Well, false),
                (State::Slow, false),
                (State::Bad, true),
                (State::Silent, true),
                (State::Reconnecting, true),
                (State::Microphone, true),
            ] {
                let mut screen = Screen::new(Theme::Alert, free);
                screen.show(state.facts());
                let says_more = screen.bars.layout.as_ref().is_some_and(|layout| {
                    let [bar, _] = layout.region.clips();
                    let mut marks = layout.marks.iter();
                    marks.any(|mark| bar.contains(mark.at.to_pos2()))
                });
                expect_that!(says_more, eq(says), "{state:?}");
            }
        }
    }

    /// A picture that is drawn costs no new layout while nothing changed, and neither does the brightness.
    #[gtest]
    fn a_picture_lays_nothing_out() {
        let mut screen = Screen::new(Theme::Terminal, Free::Below(60.0));
        screen.show(State::Well.facts());
        let mark = |screen: &mut Screen| {
            let layout = screen.bars.layout.as_mut();
            layout.map(|layout| std::mem::take(&mut layout.marks).len())
        };
        expect_that!(mark(&mut screen), some(gt(10)));
        // What was taken out stays out until something is laid out again.
        screen.place.is_looked_at = true;
        screen.now += Duration::from_millis(50);
        screen.paint();
        expect_true!(screen.bars.moves(screen.now));
        expect_that!(mark(&mut screen), some(eq(0)));
        screen.show(State::Slow.facts());
        expect_that!(mark(&mut screen), some(gt(10)));
    }

    /// A bar that is too thin for a theme stays black, and so does everything without one.
    #[gtest]
    fn a_thin_bar_stays_black() {
        for (theme, free, shows) in [
            (Theme::Quiet, Free::Below(28.0), true),
            (Theme::Quiet, Free::Below(27.0), false),
            (Theme::Quiet, Free::Beside(96.0), true),
            (Theme::Quiet, Free::Beside(95.0), false),
            (Theme::Off, Free::Below(60.0), false),
        ] {
            let mut screen = Screen::new(theme, free);
            screen.show(State::Well.facts());
            expect_that!(
                screen.bars.layout.is_some(),
                eq(shows),
                "{theme:?} {free:?}"
            );
        }
    }

    /// Everything rests until the mouse is over a bar, and what is bad rests less.
    #[gtest]
    fn it_is_bright_while_it_is_looked_at() {
        let mut screen = Screen::new(Theme::Quiet, Free::Below(60.0));
        let light = |screen: &Screen| {
            let [light, _] = screen.bars.light.at(screen.now);
            light
        };
        screen.show(State::Well.facts());
        expect_that!(light(&screen), eq(table::REST));
        screen.place.is_looked_at = true;
        screen.show(State::Well.facts());
        expect_that!(light(&screen), eq(1.0));
        screen.place.is_looked_at = false;
        screen.show(State::Bad.facts());
        expect_that!(light(&screen), eq(table::REST_BAD));
    }
}
