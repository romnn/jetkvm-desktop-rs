//! What the viewer says briefly over the picture: something that just changed, which the user should
//! know and need not answer.
//!
//! It fades in, stays as long as it takes to read, and fades out, also where what it says lasts: that
//! is the side window's to show.
//! It is painted over everything and takes part in no hit testing, so the pointer and every key go to
//! the target as without it.
//! See [ADR 21](../../../adr/0021-a-viewer-and-a-side-window.md).

use std::borrow::Cow;
use std::f32::consts::FRAC_PI_2;
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::emath::easing;
use egui::epaint::MarginF32;
use egui::text::LayoutJob;
use egui::{
    Align, Color32, Galley, Id, LayerId, Mesh, Order, Painter, Rect, Stroke, StrokeKind, Vec2,
    pos2, vec2,
};
use jetkvm_desktop_client::state::VideoState;

use crate::audio::microphone::Light;
use crate::guest::Transfer;
use crate::side::path::Cable;
use crate::side::theme::{Face, Palette, ink_on, mix};
use crate::unfinished::Missed;
use crate::ways::Way;

const FADE_IN: Duration = Duration::from_millis(300);
const FADE_OUT: Duration = Duration::from_millis(400);
/// How strongly the picture behind the banner is blurred once that is there, as the standard deviation
/// of a Gaussian in shares of the picture's width: 4 pixels of 1920.
const BLUR: f32 = 1.0 / 480.0;
/// How long the banner takes to turn from one message into the next.
const TURN: Duration = Duration::from_millis(150);

/// How long a message stays for the user to notice it, and for each of its characters, which is about
/// the pace of a film's subtitles.
const NOTICE: Duration = Duration::from_secs(1);
const READ: Duration = Duration::from_millis(60);

/// The time between two draws of a fade right after a new picture.
///
/// The next picture of a stream of 30 or more a second comes sooner and brings the fade along, so it
/// never waits for a draw that only the notices need.
const STEP_OF_A_STREAM: Duration = Duration::from_millis(35);

/// The time in which words fade in, stay as long as it takes to read them, and fade out.
#[derive(Debug, Clone, Copy)]
struct Words {
    /// When they are all there.
    full: Instant,
    /// When they are gone.
    gone: Instant,
}

impl Words {
    /// Returns the time of words with this many `characters` that come at `now`, from the `level` of
    /// those whose place they take.
    fn new(characters: usize, level: f32, now: Instant) -> Self {
        let reading = READ * u32::try_from(characters).unwrap_or(u32::MAX);
        Self {
            full: now + FADE_IN.mul_f32(1.0 - level),
            gone: now + FADE_IN + NOTICE + reading + FADE_OUT,
        }
    }

    /// Returns how far they are there at `now`, from 0 to 1: as far as they came, or as far as is left
    /// until they are gone where that is less.
    fn level(self, now: Instant) -> f32 {
        let missing = self.full.saturating_duration_since(now);
        let left = self.gone.saturating_duration_since(now);
        (1.0 - missing.div_duration_f32(FADE_IN)).min(left.div_duration_f32(FADE_OUT))
    }

    /// Lets them fade out from `level` at `now` on, unless they are gone sooner.
    fn end(&mut self, level: f32, now: Instant) {
        self.gone = self.gone.min(now + FADE_OUT.mul_f32(level));
    }

    /// Returns how long after `now` they look different, or `None` once they are gone.
    fn next_change(self, now: Instant) -> Option<Duration> {
        let left = self.gone.saturating_duration_since(now);
        (!left.is_zero()).then(|| {
            if now < self.full {
                Duration::ZERO
            } else {
                left.saturating_sub(FADE_OUT)
            }
        })
    }
}

/// Returns the opacity of words at `level`, so that both fades ease in and out.
fn opacity(level: f32) -> f32 {
    easing::quadratic_in_out(level)
}

/// The window that the sizes below are for, in points.
const WINDOW: Vec2 = vec2(1280.0, 720.0);

/// Returns how many times as large everything is in `window` as it is in a small one, so that it
/// grows with the picture.
fn scale(window: Rect) -> f32 {
    (window.size() / WINDOW).min_elem().max(1.0)
}

/// The text size and the height of a line, for each of the two that a message can have.
const LINE: [f32; 2] = [17.0, 23.0];
const QUIET: [f32; 2] = [14.0, 19.0];
/// The space between the banner's edge and its text.
const PADDING: MarginF32 = MarginF32 {
    left: 22.0,
    right: 22.0,
    top: 11.0,
    bottom: 12.0,
};
const RADIUS: f32 = 14.0;
/// How much lower than the banner its shadow lies, how far that reaches beyond its edge, and how dark
/// it is in the middle.
const SHADOW_DROP: f32 = 6.0;
const SHADOW_REACH: f32 = 20.0;
const SHADOW_SHADE: f32 = 0.28;
/// The space that stays free beside the banner in a narrow window, both sides together.
const MARGIN: f32 = 16.0;

/// What the banner says: a line, and a quiet one with the reason or with what helps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    line: Cow<'static, str>,
    quiet: Option<&'static str>,
}

impl Message {
    pub const FILE_NOT_SENT: Self = Self {
        line: Cow::Borrowed("File not sent"),
        quiet: Some("The other computer cannot receive files"),
    };
    pub const UNCONFIRMED: Self = Self {
        line: Cow::Borrowed("File delivery unconfirmed"),
        quiet: Some("Settings says why"),
    };
    pub const FILE_FAILED: Self = Self {
        line: Cow::Borrowed("File not sent"),
        quiet: Some("Settings says why"),
    };
    pub const FILES_FAILED: Self = Self {
        line: Cow::Borrowed("Files not sent"),
        quiet: Some("Settings says why"),
    };
    pub const SOME_FAILED: Self = Self {
        line: Cow::Borrowed("Some files not sent"),
        quiet: Some("Settings says why"),
    };
    pub const SENDING: Self = Self {
        line: Cow::Borrowed("Sending to the Downloads folder"),
        quiet: Some("Settings shows how far it is"),
    };
    pub const RECEIVED: Self = Self {
        line: Cow::Borrowed("Saved in Downloads on this computer"),
        quiet: None,
    };
    pub const NOT_RECEIVED: Self = Self {
        line: Cow::Borrowed("Files not saved"),
        quiet: Some("Settings says why"),
    };
    pub const SENT: Self = Self {
        line: Cow::Borrowed("Sent to the Downloads folder"),
        quiet: None,
    };
    pub const TEXT_TOO_LONG: Self = Self {
        line: Cow::Borrowed("Copied text not shared"),
        quiet: Some("It is too long"),
    };
    pub const PASSWORD: Self = Self {
        line: Cow::Borrowed("Copied password not shared"),
        quiet: Some("The settings file can allow it"),
    };
    pub const NO_CLIPBOARD: Self = Self {
        line: Cow::Borrowed("The clipboard is not shared"),
        quiet: Some("Settings says why"),
    };

    /// Said instead of a paste, which would have pasted something older.
    pub const NOT_PASTED_YET: Self = Self::not_pasted("The copied text is still on its way");
    pub const NOT_PASTED_TOO_LONG: Self = Self::not_pasted("The copied text is too long");
    pub const NOT_PASTED_PASSWORD: Self =
        Self::not_pasted("A copied password stays on this computer");
    pub const NOT_PASTED_PRIVATE: Self =
        Self::not_pasted("Text copied for the viewer stays on this computer");
    pub const NOT_PASTED_KIND: Self = Self::not_pasted("Only text goes to the other computer");
    pub const NOT_PASTED_PRIMARY: Self =
        Self::not_pasted("The other computer cannot confirm Shift+Insert");
    pub const NOT_PASTED_FAILED: Self =
        Self::not_pasted("The other computer did not get the copied text");

    const fn not_pasted(why: &'static str) -> Self {
        Self {
            line: Cow::Borrowed("Not pasted"),
            quiet: Some(why),
        }
    }

    pub const NO_MOUSE: Self = Self {
        line: Cow::Borrowed("The mouse does not work on this display"),
        quiet: Some("Settings says why"),
    };
    pub const NO_INPUT: Self = Self {
        line: Cow::Borrowed("The target takes no keyboard or mouse yet"),
        quiet: Some("Settings says why"),
    };

    #[cfg(target_os = "linux")]
    pub const LOCK_UNCONFIRMED: Self = Self {
        line: Cow::Borrowed("Screen lock unconfirmed"),
        quiet: Some("Leave the viewer and lock this computer from the desktop"),
    };

    /// Said as the picture begins to fill the screen.
    pub const FULL_SCREEN: Self = Self {
        line: Cow::Borrowed("Full screen"),
        quiet: Some("To exit, press Ctrl+Escape or move the pointer to the top edge"),
    };

    pub const MICROPHONE_STOPPED: Self = Self {
        line: Cow::Borrowed("Microphone stopped"),
        quiet: Some("Settings says why"),
    };

    /// Said over the first picture after a code was right.
    pub const PAIRED: Self = Self {
        line: Cow::Borrowed("Paired"),
        quiet: Some("Next time, one click connects"),
    };

    pub fn power(label: &str, sent: bool) -> Self {
        let outcome = if sent { "sent" } else { "outcome unknown" };
        Self {
            line: format!("{label} · {outcome}").into(),
            quiet: None,
        }
    }

    /// Said where the JetKVM stands in for the direct way to the computer `name`.
    fn not_paired(name: &str) -> Self {
        Self {
            line: format!("Not paired with {name}").into(),
            quiet: Some("Pair in the side window, under Settings"),
        }
    }

    /// Says this of the computer that the user has left.
    pub fn left(line: String) -> Self {
        Self {
            line: line.into(),
            quiet: None,
        }
    }

    /// Keeps both lines of a warning when the next window shows it as plain text.
    pub fn append_to(&self, text: &mut Option<String>) {
        let text = text.get_or_insert_default();
        if !text.is_empty() {
            text.push(' ');
        }
        text.push_str(&self.line);
        if let Some(quiet) = self.quiet {
            text.push_str(". ");
            text.push_str(quiet);
            text.push('.');
        }
    }

    fn connected(way: Way) -> Self {
        let line = match way {
            Way::Direct => "Connected directly",
            Way::JetKvm => "Connected through the JetKVM",
        };
        Self {
            line: line.into(),
            quiet: None,
        }
    }

    fn comes_over(cable: Cable) -> Self {
        let line = match cable {
            Cable::Hdmi => "The picture comes over HDMI",
            Cable::Usb => "The picture comes from OS Services",
        };
        Self {
            line: line.into(),
            quiet: None,
        }
    }

    /// Whether it says where the picture comes from, which the side window shows all the time.
    fn names_source(&self) -> bool {
        let sources = [Cable::Hdmi, Cable::Usb].map(Self::comes_over);
        sources.contains(self)
    }

    fn characters(&self) -> usize {
        let lines = [Some(self.line.as_ref()), self.quiet];
        lines
            .iter()
            .flatten()
            .map(|line| line.chars().count())
            .sum()
    }

    /// Lays it out for `window`.
    fn layout(&self, painter: &Painter, window: Rect) -> Arc<Galley> {
        let scale = scale(window);
        let palette = Palette::of(egui::Theme::Dark);
        let format = |face: Face, [size, height]: [f32; 2], ink| egui::TextFormat {
            line_height: Some(scale * height),
            ..face.format(scale * size, ink)
        };
        let mut job = LayoutJob {
            halign: Align::Center,
            ..LayoutJob::default()
        };
        job.wrap.max_width = window.width() - MARGIN - (PADDING * scale).sum().x;
        let ink = |ink| ink_added_to(palette.floating, ink);
        let line = format(Face::Medium, LINE, ink(palette.ink));
        job.append(&self.line, 0.0, line);
        if let Some(quiet) = self.quiet {
            let quiet_ink = mix(palette.quiet, palette.ink, 0.4);
            let format = format(Face::Regular, QUIET, ink(quiet_ink));
            job.append("\n", 0.0, format.clone());
            job.append(quiet, 0.0, format);
        }
        painter.layout_job(job)
    }
}

/// What the viewer says now, and what it last knew, to tell what is new.
#[derive(Default)]
pub struct Notices {
    reports: Vec<Report>,
    /// The outcome of the last drop until its own banner is on the screen.
    delivery: Option<Message>,
    missed: Missed,
    banner: Option<Banner>,
    way: Option<Way>,
    /// Where the last picture that the user has seen in this session came from, or the one that was
    /// said to come next.
    cable: Option<Cable>,
    /// Whether it was said that the computer is not paired.
    said_not_paired: bool,
    input: Option<Message>,
    light: Light,
    /// What the microphone's label says since its light changed last.
    label: Option<Label>,
}

/// Lock failures and unfinished work stay visible below any question or missing picture.
struct Report {
    message: Message,
    shown: Option<Words>,
}

/// The message in the middle of the picture.
struct Banner {
    message: Message,
    stage: Stage,
}

/// A message goes from the first stage to the second and never back.
#[derive(Clone, Copy)]
enum Stage {
    /// Nobody saw it yet.
    Waiting {
        /// The plate whose place it takes.
        over: Option<Plate>,
    },
    /// It was painted.
    Shown {
        words: Words,
        turn: Turn,
        last: Plate,
    },
}

/// How a plate was painted last.
#[derive(Clone, Copy)]
struct Plate {
    /// See [`Words::level`].
    level: f32,
    /// How much of the [`Turn`] was over, from 0 to 1.
    turned: f32,
    /// The size of what is inside of its padding, in a window of [`WINDOW`].
    size: Vec2,
}

/// The change from one message to the next, in which the plate goes from one size to the other and the
/// new text fades in.
#[derive(Clone, Copy)]
struct Turn {
    from: Vec2,
    /// Since when it goes on, or `None` where it stays as it was painted last.
    since: Option<Instant>,
}

#[derive(Clone, Copy)]
struct Label {
    text: &'static str,
    words: Words,
    /// The level that it was painted with last.
    last: f32,
}

impl Notices {
    pub fn report(&mut self, message: Message) {
        self.reports.retain(|report| report.message != message);
        self.reports.push(Report {
            message,
            shown: None,
        });
    }

    /// A pass that only measures the panels cannot start the time to read a report.
    pub fn presented(&mut self) {
        for Report { message, shown } in &mut self.reports {
            shown.get_or_insert_with(|| Words::new(message.characters(), 1.0, Instant::now()));
        }
        if let Some(Banner {
            message,
            stage: Stage::Shown { last, .. },
        }) = &self.banner
            && last.level >= 1.0
            && last.turned >= 1.0
        {
            if *message == Message::NOT_RECEIVED {
                self.missed.paste_failed = false;
            } else if self.delivery.as_ref() == Some(message) {
                self.delivery = None;
            }
        }
    }

    pub fn paste(&mut self, message: Message, now: Instant) {
        self.missed.paste_failed |= message == Message::NOT_RECEIVED;
        self.say(message, now);
    }

    pub fn delivery(&mut self, message: Message, now: Instant) {
        self.delivery = (message != Message::SENT).then(|| message.clone());
        self.say(message, now);
    }

    /// Keeps the outcome when another drop or another computer takes its place.
    pub fn finish_drop(&mut self, transfers: &mut Vec<Transfer>) {
        if transfers.iter().all(|file| file.outcome.is_some()) {
            if self.delivery.take().is_some() {
                self.missed.count(transfers);
            }
            transfers.clear();
        }
    }

    pub fn missed(self) -> Missed {
        self.missed
    }

    /// Hands unseen reports on if the viewer never presented a frame.
    pub fn unseen(&self) -> Option<String> {
        let mut text = None;
        for report in &self.reports {
            if report.shown.is_none() {
                report.message.append_to(&mut text);
            }
        }
        text
    }

    /// Says `message` at `now`, in the place of the one that shows.
    ///
    /// Repeating a message never extends its time.
    /// A change of source never displaces a different kind of message.
    pub fn say(&mut self, message: Message, now: Instant) {
        if let Some(banner) = &self.banner
            && !matches!(banner.stage, Stage::Shown { words, .. } if now >= words.gone)
            && (banner.message == message
                || (message.names_source() && !banner.message.names_source()))
        {
            return;
        }
        self.say_anew(message, now);
    }

    /// Starts a fresh reading time even if the same message is still fading.
    pub fn say_anew(&mut self, message: Message, now: Instant) {
        let over = self.banner.as_ref().and_then(|banner| match banner.stage {
            Stage::Shown { words, last, .. } => (now < words.gone).then_some(last),
            Stage::Waiting { over } => over,
        });
        let stage = Stage::Waiting { over };
        self.banner = Some(Banner { message, stage });
    }

    /// The hint has room beside the picture, so it needs no banner over it.
    pub fn take_full_screen_hint(&mut self) -> bool {
        self.banner
            .take_if(|banner| banner.message == Message::FULL_SCREEN)
            .is_some()
    }

    /// Takes `message` back at `now`, as what it says is over.
    pub fn withdraw(&mut self, message: &Message, now: Instant) {
        let banner = self.banner.as_mut();
        if let Some(banner) = banner.filter(|banner| banner.message == *message) {
            match &mut banner.stage {
                Stage::Waiting { .. } => self.banner = None,
                Stage::Shown { words, turn, last } => {
                    words.end(last.level, now);
                    turn.since = None;
                }
            }
        }
    }

    /// Takes the `way` of the session that is in use from `now` on, and says so if it was the other one
    /// before.
    ///
    /// The first way of all needs no word, as the picture comes with it.
    pub fn use_way(&mut self, way: Way, now: Instant) {
        let before = self.way.replace(way);
        if before.is_some_and(|before| before != way) {
            self.say(Message::connected(way), now);
        }
    }

    /// Forgets where the picture came from as the session ends, and what is said of it.
    pub fn end_session(&mut self) {
        self.cable = None;
        self.banner.take_if(|banner| banner.message.names_source());
    }

    /// Takes the device's `new` report at `now`, and says where the picture comes from if the last one that
    /// the user saw came from elsewhere.
    ///
    /// One that `is_shown` came from where the `old` report says, which is nowhere while that changes.
    pub fn use_video(&mut self, is_shown: bool, old: &VideoState, new: &VideoState, now: Instant) {
        self.cable = Cable::of(old).filter(|_| is_shown).or(self.cable);
        if let Some(cable) = Cable::of(new)
            && self.cable.is_some_and(|known| known != cable)
        {
            self.cable = Some(cable);
            self.say(Message::comes_over(cable), now);
        }
    }

    /// Says that the computer `name` is not paired, the first time only.
    pub fn not_paired(&mut self, name: &str, now: Instant) {
        if !std::mem::replace(&mut self.said_not_paired, true) {
            self.say(Message::not_paired(name), now);
        }
    }

    /// Takes what there is to say of the keyboard and mouse by what the target said last, and says it
    /// if that is new.
    pub fn use_input(&mut self, message: Option<Message>, now: Instant) {
        if self.input == message {
            return;
        }
        let before = std::mem::replace(&mut self.input, message.clone());
        if let Some(message) = message {
            self.say(message, now);
        } else if let Some(before) = before {
            self.withdraw(&before, now);
        }
    }

    /// Takes the microphone's `light`, and has its label say so if it changed.
    pub fn use_microphone(&mut self, light: Light, now: Instant) {
        if self.light == light {
            return;
        }
        self.light = light;
        if let Some(text) = light.text() {
            let last = self.label.map_or(0.0, |label| label.last);
            let words = Words::new(text.chars().count(), last, now);
            self.label = Some(Label { text, words, last });
        } else if let Some(Label { words, last, .. }) = &mut self.label {
            words.end(*last, now);
        }
    }

    /// Paints what is shown as of `now`.
    ///
    /// The banner needs the middle, where what else can be there lasts or waits for the user.
    pub fn paint(&mut self, context: &egui::Context, now: Instant, middle_is_free: bool) {
        let window = context.content_rect();
        let layer = LayerId::new(Order::Foreground, Id::unique("notices"));
        let painter = |level| {
            let mut painter = context.layer_painter(layer);
            painter.set_opacity(opacity(level));
            painter
        };
        let banner = self.banner.as_ref().filter(|_| middle_is_free);
        let text = banner.map(|banner| banner.message.layout(&painter(1.0), window));
        self.begin_draw(now, text.as_ref().map(|text| text.size() / scale(window)));
        if let Some(Label { text, last, .. }) = self.label {
            paint_label(&painter(last), window, text);
        }
        if let Some(text) = text
            && let Some(Stage::Shown { last, .. }) = self.banner.as_ref().map(|banner| banner.stage)
        {
            paint_banner(
                &mut painter(last.level),
                window,
                text,
                last,
                window.center(),
            );
        }
        let mut bottom = window.center_bottom();
        for report in self.reports.iter().rev() {
            let level = report.shown.map_or(1.0, |words| words.level(now));
            let mut painter = painter(level);
            let text = report.message.layout(&painter, window);
            let size = text.size() / scale(window);
            let plate = Plate {
                level,
                turned: 1.0,
                size,
            };
            let height = scale(window) * (size.y + PADDING.sum().y);
            let center = bottom - vec2(0.0, 0.5 * height + MARGIN);
            bottom.y -= height + MARGIN;
            paint_banner(&mut painter, window, text, plate, center);
        }
    }

    /// Brings everything to `now`, for a draw in which the banner's text has the size `text`, or `None`
    /// where the middle is taken.
    ///
    /// The banner's time begins with the first draw that has a place for it.
    /// Without one, a message that nobody saw waits, and one that was shown is over.
    fn begin_draw(&mut self, now: Instant, text: Option<Vec2>) {
        self.reports
            .retain(|report| report.shown.is_none_or(|words| now < words.gone));
        self.label = self.label.filter(|label| now < label.words.gone);
        if let Some(Label { words, last, .. }) = &mut self.label {
            *last = words.level(now);
        }
        let Some(banner) = &mut self.banner else {
            return;
        };
        let Some(text) = text else {
            match &mut banner.stage {
                Stage::Waiting { over } => *over = None,
                Stage::Shown { .. } => self.banner = None,
            }
            return;
        };
        let characters = banner.message.characters();
        let (words, turn, turned) = match banner.stage {
            Stage::Waiting { over: None } => {
                let (from, since) = (text, None);
                (Words::new(characters, 0.0, now), Turn { from, since }, 1.0)
            }
            Stage::Waiting { over: Some(over) } => {
                let (from, since) = (over.size, Some(now));
                let words = Words::new(characters, over.level, now);
                (words, Turn { from, since }, 0.0)
            }
            Stage::Shown { words, turn, last } => (words, turn, last.turned),
        };
        if now >= words.gone {
            self.banner = None;
            return;
        }
        let turned = turn.since.map_or(turned, |since| {
            let over = now.saturating_duration_since(since);
            easing::sin_out(over.div_duration_f32(TURN).min(1.0))
        });
        let last = Plate {
            level: words.level(now),
            turned,
            size: turn.from + turned * (text - turn.from),
        };
        banner.stage = Stage::Shown { words, turn, last };
    }

    /// Returns how much the picture is blurred in the draw that [`Self::paint`] was for, as it comes
    /// and goes with the banner.
    pub fn blur(&self) -> f32 {
        match self.banner.as_ref().map(|banner| banner.stage) {
            Some(Stage::Shown { last, .. }) => BLUR * opacity(last.level),
            _ => 0.0,
        }
    }

    /// Returns how long after a draw at `now` the window has to be drawn again for the notices, if at
    /// all.
    ///
    /// A fade takes a draw for each `refresh` of the display, unless the draw at `now` `showed_new`
    /// picture.
    pub fn next_draw(
        &self,
        now: Instant,
        showed_new: bool,
        refresh: impl FnOnce() -> Duration,
    ) -> Option<Duration> {
        let banner = self.banner.as_ref().and_then(|banner| match banner.stage {
            Stage::Waiting { .. } => None,
            Stage::Shown { words, turn, last } => {
                let turns = turn.since.is_some() && last.turned < 1.0;
                let change = words.next_change(now)?;
                Some(if turns { Duration::ZERO } else { change })
            }
        });
        let label = self.label.and_then(|label| label.words.next_change(now));
        let reports = self
            .reports
            .iter()
            .filter_map(|report| report.shown?.next_change(now));
        let change = reports.chain(banner).chain(label).min()?;
        let step = if showed_new {
            STEP_OF_A_STREAM
        } else {
            refresh()
        };
        Some(change.max(step))
    }
}

/// Paints the banner at `center` with the size and opacity of `plate`.
fn paint_banner(
    painter: &mut Painter,
    window: Rect,
    text: Arc<Galley>,
    plate: Plate,
    center: egui::Pos2,
) {
    let Plate { size, turned, .. } = plate;
    let scale = scale(window);
    let palette = Palette::of(egui::Theme::Dark);
    let padding = PADDING * scale;
    let plate = Rect::from_center_size(center, scale * size + padding.sum());

    let radius = scale * RADIUS;
    painter.add(shadow(plate, radius));
    let edge = Stroke::new(1.0, mix(palette.floating, palette.ink, 0.2));
    painter.rect(plate, radius, palette.floating, edge, StrokeKind::Inside);
    painter.shrink_clip_rect(plate);
    painter.multiply_opacity(turned);
    let middle = plate.center().y + 0.5 * (padding.top - padding.bottom);
    let top = pos2(plate.center().x, middle - 0.5 * text.size().y);
    painter.galley(top, text, palette.ink);
}

/// Returns the shadow of `plate`, whose corners have `radius`.
///
/// It is only around the plate, as it would show through that while it fades.
fn shadow(plate: Rect, radius: f32) -> Mesh {
    /// The steps that each round corner is drawn in.
    const STEPS: u8 = 8;
    let inner = plate.shrink(radius);
    let corners = [
        inner.right_bottom(),
        inner.left_bottom(),
        inner.left_top(),
        inner.right_top(),
    ];
    let mut mesh = Mesh::default();
    for (quarter, corner) in (0_u8..).zip(corners) {
        for step in 0..=STEPS {
            let quarters = f32::from(quarter) + f32::from(step) / f32::from(STEPS);
            let outward = Vec2::angled(quarters * FRAC_PI_2);
            // The shadow fades from as far inside of its own edge as it reaches beyond that, and its
            // edge lies lower than the plate's.
            let left = 0.5 + 0.5 * outward.y * SHADOW_DROP / SHADOW_REACH;
            let shade = Color32::BLACK.gamma_multiply(left * SHADOW_SHADE);
            mesh.colored_vertex(corner + radius * outward, shade);
            let end = corner + vec2(0.0, SHADOW_DROP) + (radius + SHADOW_REACH) * outward;
            mesh.colored_vertex(end, Color32::TRANSPARENT);
        }
    }
    let count = 2 * 4 * (u32::from(STEPS) + 1);
    for start in (0..count).step_by(2) {
        let next = (start + 2) % count;
        mesh.add_triangle(start, start + 1, next);
        mesh.add_triangle(start + 1, next, next + 1);
    }
    mesh
}

/// Returns the color that adds up to `ink` where it is painted over `fill`, which is darker.
///
/// So the words fade as one with what they stand on, also while that is still half transparent.
fn ink_added_to(fill: Color32, ink: Color32) -> Color32 {
    let [red, green, blue, _] = fill.to_array();
    let [ink_red, ink_green, ink_blue, _] = ink.to_array();
    Color32::from_rgb_additive(
        ink_red.saturating_sub(red),
        ink_green.saturating_sub(green),
        ink_blue.saturating_sub(blue),
    )
}

/// Paints the microphone's label, which says `text`, in the top left corner of `window`.
fn paint_label(painter: &Painter, window: Rect, text: &str) {
    let scale = scale(window);
    let fill = Palette::of(egui::Theme::Dark).trouble;
    let ink = ink_added_to(fill, ink_on(fill));
    let format = Face::Medium.format(scale * 13.0, ink);
    let galley = painter.layout_job(LayoutJob::single_section(text.into(), format));
    let corner = window.left_top() + scale * vec2(8.0, 8.0);
    let label = Rect::from_min_size(corner, galley.size() + scale * vec2(20.0, 10.0));
    painter.rect_filled(label, scale * 8.0, fill);
    painter.galley(corner + scale * vec2(10.0, 5.0), galley, ink);
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use color_eyre::eyre;
    use egui::{Pos2, Theme};
    use googletest::prelude::*;
    use jetkvm_desktop_offscreen::Gpu;

    use super::*;
    use crate::side::{hero, preview};

    #[gtest]
    fn a_report_waits_for_presentation_but_needs_no_video() {
        let now = Instant::now();
        let waiting = || {
            let mut notices = Notices::default();
            notices.report(Message::left("Earlier report".into()));
            notices.say(Message::PAIRED, now);
            notices.begin_draw(now, None);
            notices
        };
        expect_that!(waiting().unseen(), some(eq("Earlier report")));
        let mut notices = waiting();
        notices.presented();
        expect_that!(notices.next_draw(now, false, || REFRESH), some(anything()));
        expect_that!(notices.unseen(), none());
    }

    #[test]
    fn showing_a_paste_failure_leaves_an_unseen_drop_for_the_next_window() {
        let now = Instant::now();
        let mut notices = Notices::default();
        notices.delivery(Message::UNCONFIRMED, now);
        notices.paste(Message::NOT_RECEIVED, now);
        notices.begin_draw(now, Some(WINDOW));
        notices.presented();
        assert!(notices.missed.paste_failed);
        notices.begin_draw(now + FADE_IN, Some(WINDOW));
        notices.presented();
        assert!(!notices.missed.paste_failed);
        assert_eq!(notices.delivery, Some(Message::UNCONFIRMED));
    }

    #[gtest]
    fn only_a_visible_delivery_banner_finishes_a_drop() {
        let now = Instant::now();
        let mut notices = Notices::default();
        notices.delivery(Message::UNCONFIRMED, now);
        // The connection error takes the middle of the window.
        notices.begin_draw(now, None);
        notices.presented();
        expect_that!(notices.delivery.is_some(), eq(true));

        // Even the second frame at 120 Hz can be completely transparent.
        for elapsed in [Duration::ZERO, Duration::from_secs(1) / 120] {
            notices.begin_draw(now + elapsed, Some(WINDOW));
            notices.presented();
            expect_that!(notices.delivery.is_some(), eq(true));
        }
        let full = now + FADE_IN;
        notices.begin_draw(full, Some(WINDOW));
        expect_that!(notices.delivery.is_some(), eq(true));
        notices.presented();
        expect_that!(notices.delivery.is_some(), eq(false));

        // A banner already at full opacity still has to turn to show the new text.
        notices.delivery(Message::FILE_FAILED, full);
        notices.begin_draw(full, Some(WINDOW));
        notices.begin_draw(full + TURN / 2, Some(WINDOW));
        notices.presented();
        expect_that!(notices.delivery.is_some(), eq(true));
        notices.begin_draw(full + TURN, Some(WINDOW));
        notices.presented();
        expect_that!(notices.delivery.is_some(), eq(false));
    }

    #[cfg(target_os = "linux")]
    #[gtest]
    fn an_unseen_lock_warning_keeps_the_recovery_instructions_across_a_switch() {
        let mut notices = Notices::default();
        notices.report(Message::left("Earlier report.".into()));
        notices.report(Message::LOCK_UNCONFIRMED);
        let text = "Earlier report. Screen lock unconfirmed. Leave the viewer and lock this computer from the desktop.";
        expect_that!(notices.unseen(), some(eq(text)));
    }

    #[cfg(target_os = "linux")]
    #[gtest]
    fn a_lock_warning_shows_without_video_alongside_unfinished_work() {
        let now = Instant::now();
        let mut notices = Notices::default();
        notices.report(Message::left("Earlier report".into()));
        notices.report(Message::LOCK_UNCONFIRMED);
        notices.report(Message::LOCK_UNCONFIRMED);
        notices.begin_draw(now, None);
        notices.presented();
        expect_that!(notices.reports.len(), eq(2));
        expect_that!(
            notices.reports.iter().all(|report| report.shown.is_some()),
            eq(true)
        );
        notices.begin_draw(Instant::now() + Duration::from_secs(10), None);
        expect_that!(notices.reports.len(), eq(0));
    }

    /// The notices of a window that is drawn at times after its start, in milliseconds.
    struct Window {
        start: Instant,
        notices: Notices,
        /// What the device reported last.
        video: VideoState,
        /// The size of the banner's text.
        text: Vec2,
        /// Whether nothing else is in the middle.
        free: bool,
    }

    /// The opacity of the banner in a draw, and how long the window waits for the next one.
    type Draw = (f32, Option<Duration>);

    impl Window {
        fn new() -> Self {
            Self {
                start: Instant::now(),
                notices: Notices::default(),
                video: VideoState::default(),
                text: vec2(200.0, 42.0),
                free: true,
            }
        }

        fn at(&self, milliseconds: u64) -> Instant {
            self.start + Duration::from_millis(milliseconds)
        }

        fn draw_at(&mut self, milliseconds: u64, showed_new: bool) -> Draw {
            let now = self.at(milliseconds);
            self.notices.begin_draw(now, self.free.then_some(self.text));
            (
                self.notices.blur() / BLUR,
                self.notices.next_draw(now, showed_new, || REFRESH),
            )
        }

        /// Draws a still picture.
        fn draw(&mut self, milliseconds: u64) -> Draw {
            self.draw_at(milliseconds, false)
        }

        fn say(&mut self, milliseconds: u64, message: Message) {
            self.notices.say(message, self.at(milliseconds));
        }

        /// Takes a report that names `source`, which finds a picture on the screen or not.
        fn report(&mut self, milliseconds: u64, is_shown: bool, source: &str) {
            let video = VideoState {
                source: source.into(),
                ..VideoState::default()
            };
            let now = self.at(milliseconds);
            let old = std::mem::replace(&mut self.video, video);
            self.notices.use_video(is_shown, &old, &self.video, now);
        }

        /// Takes whether the target takes the mouse.
        fn mouse(&mut self, milliseconds: u64, works: bool) {
            let message = (!works).then_some(Message::NO_MOUSE);
            self.notices.use_input(message, self.at(milliseconds));
        }

        fn message(&self) -> Option<Message> {
            self.notices
                .banner
                .as_ref()
                .map(|banner| banner.message.clone())
        }

        /// The banner as it was painted last.
        fn plate(&self) -> Option<Plate> {
            match self.notices.banner.as_ref()?.stage {
                Stage::Shown { last, .. } => Some(last),
                Stage::Waiting { .. } => None,
            }
        }

        /// The width that its text had room for.
        fn width(&self) -> Option<f32> {
            self.plate().map(|plate| plate.size.x)
        }

        /// The opacity of its text.
        fn text_opacity(&self) -> f32 {
            let of_text = |plate: Plate| opacity(plate.level) * plate.turned;
            self.plate().map_or(0.0, of_text)
        }
    }

    const REFRESH: Duration = Duration::from_millis(16);
    /// What a draw returns that shows no banner and leaves nothing to draw.
    const NOTHING: Draw = (0.0, None);

    /// The approved times of a message: 0.3 s to come, a second and 60 ms for each of the 27 characters
    /// to read it, and 0.4 s to go.
    ///
    /// A still picture is drawn for the fades only, and once more without the banner.
    #[gtest]
    fn a_message_comes_and_goes() {
        let mut window = Window::new();
        window.notices.use_way(Way::Direct, window.start);
        expect_that!(window.draw(0), eq(NOTHING));

        window.notices.use_way(Way::JetKvm, window.at(1000));
        for (at, seen, next) in [
            (1000, 0.0, Some(REFRESH)),
            (1075, 0.125, Some(REFRESH)),
            (1150, 0.5, Some(REFRESH)),
            (1300, 1.0, Some(Duration::from_millis(2680))),
            (3980, 1.0, Some(REFRESH)),
            (4180, 0.5, Some(REFRESH)),
            (4380, 0.0, None),
        ] {
            let (seen_then, next_then) = window.draw(at);
            expect_that!(seen_then, near(seen, 1e-3), "at {at}");
            expect_that!(next_then, eq(next), "at {at}");
        }
    }

    /// The pictures of a stream bring the fade along, and where they stop, the window goes on by itself.
    #[gtest]
    fn a_stream_that_stops_leaves_no_fade_behind() {
        let mut window = Window::new();
        window.say(0, Message::SENT);
        for at in (0..=132).step_by(33) {
            let (_, next) = window.draw_at(at, true);
            expect_that!(next, eq(Some(STEP_OF_A_STREAM)), "at {at}");
        }
        let (seen, next) = window.draw(167);
        expect_that!(seen, all!(gt(0.5), lt(1.0)));
        expect_that!(next, eq(Some(REFRESH)));
        expect_that!(window.draw(300).0, near(1.0, 1e-3));
    }

    /// Another message goes on from the brightness that was painted last, half of the way in as half of
    /// the way out, and has its whole time.
    #[gtest]
    fn another_message_takes_the_place() {
        // The first one goes from 0.3 + 1 + 0.06 × 59 s on.
        for at in [150, 5040] {
            let mut window = Window::new();
            window.say(0, Message::SENDING);
            window.draw(0);
            expect_that!(window.draw(at).0, near(0.5, 1e-3));
            window.say(at + 5, Message::SENT);
            expect_that!(window.draw(at + 10).0, near(0.5, 1e-3));
            expect_that!(window.draw(at + 160).0, near(1.0, 1e-3));
            // 0.3 + 1 + 0.06 × 28 s, and 0.4 s to go
            expect_that!(window.draw(at + 2990).0, near(1.0, 1e-3));
            expect_that!(window.draw(at + 3390), eq(NOTHING));
        }
    }

    /// The plate turns from the size it was painted with last, also where another message comes before it
    /// got to the next one, or where the user never saw the one between.
    #[gtest]
    fn the_plate_does_not_jump() {
        let mut window = Window::new();
        window.text.x = 100.0;
        window.say(0, Message::SENT);
        window.draw(0);
        window.draw(300);

        window.say(1000, Message::PASSWORD);
        window.say(1001, Message::NO_INPUT);
        window.text.x = 300.0;
        let (_, next) = window.draw(1010);
        expect_that!(next, eq(Some(REFRESH)));
        expect_that!(window.message(), some(eq(&Message::NO_INPUT)));
        expect_that!(window.width(), some(near(100.0, 0.1)));
        window.draw(1060);
        let between = window.width().unwrap_or_default();
        expect_that!(between, all!(gt(150.0), lt(290.0)));

        window.say(1061, Message::SENT);
        window.text.x = 100.0;
        window.draw(1070);
        expect_that!(window.width(), some(near(between, 0.1)));
        window.draw(1220);
        expect_that!(window.width(), some(near(100.0, 0.1)));
    }

    /// While something else is in the middle, the newest message waits, neither painted nor drawn for,
    /// and has its whole time once that is gone.
    #[gtest]
    fn a_message_waits_for_its_place() {
        let mut window = Window::new();
        window.say(0, Message::SENT);
        window.draw(0);
        window.draw(300);
        window.say(400, Message::SENDING);
        window.say(400, Message::FILE_FAILED);
        window.say(400, Message::FILE_FAILED);
        window.free = false;
        for at in [400, 500, 60_000] {
            expect_that!(window.draw(at), eq(NOTHING), "at {at}");
        }
        window.free = true;
        // As dark as any that is new, whatever showed before
        expect_that!(window.draw(70_000), eq((0.0, Some(REFRESH))));
        expect_that!(window.message(), some(eq(&Message::FILE_FAILED)));
        // 0.3 + 1 + 0.06 × 30 s, and 0.4 s to go
        expect_that!(window.draw(73_100).0, near(1.0, 1e-3));
        expect_that!(window.draw(73_500), eq(NOTHING));
    }

    /// Entering full screen again while the hint fades gives it the full reading time.
    #[gtest]
    fn a_message_can_come_anew() {
        let mut window = Window::new();
        window.say(0, Message::FULL_SCREEN);
        window.draw(0);
        window.draw(1000);
        window
            .notices
            .withdraw(&Message::FULL_SCREEN, window.at(1000));
        window.draw(1200);
        window
            .notices
            .say_anew(Message::FULL_SCREEN, window.at(1200));
        window.draw(1200);
        let (opacity, _) = window.draw(2500);
        expect_that!(opacity, near(1.0, 1e-3));
    }

    /// A message that was shown is over once something else takes the middle, and does not come back.
    #[gtest]
    fn a_message_is_shown_once() {
        // While it comes, stays and goes
        for at in [100, 1000, 3100] {
            let mut window = Window::new();
            window.say(0, Message::SENT);
            window.draw(0);
            expect_that!(window.draw(at).0, gt(0.0));
            window.free = false;
            expect_that!(window.draw(at + 10), eq(NOTHING), "at {at}");
            window.free = true;
            expect_that!(window.draw(at + 20), eq(NOTHING), "at {at}");
        }
    }

    /// The same message said again changes nothing until the first one is gone.
    #[gtest]
    fn the_same_message_does_not_stay_longer() {
        let mut window = Window::new();
        // It goes from 0.3 + 1 + 0.06 × 28 s on.
        for at in [0, 100, 1000, 3100] {
            window.say(at, Message::SENT);
            window.draw(at);
        }
        expect_that!(window.draw(3180).0, near(0.5, 1e-3));
        // Gone, though not drawn since
        window.say(3380, Message::SENT);
        expect_that!(window.draw(3380), eq((0.0, Some(REFRESH))));
        expect_that!(window.draw(3680).0, near(1.0, 1e-3));
    }

    /// What is over early fades from where it was painted last, never gets brighter, and is drawn for no
    /// longer than that takes; what nobody saw does not come at all.
    #[gtest]
    fn what_is_over_early_only_fades() {
        let mut window = Window::new();
        window.mouse(0, false);
        window.mouse(1, true);
        expect_that!(window.draw(2), eq(NOTHING));

        window.mouse(10, false);
        window.draw(10);
        expect_that!(window.draw(160).0, near(0.5, 1e-3));
        // Half of the way in leaves half of the way out, whatever comes and goes meanwhile.
        window.mouse(200, true);
        let (mut before, _) = window.draw(200);
        expect_that!(before, near(0.5, 1e-3));
        for at in (216..400).step_by(16) {
            window.mouse(at - 10, false);
            window.mouse(at - 5, true);
            let (seen, next) = window.draw(at);
            expect_that!(seen, all!(gt(0.0), lt(before)), "at {at}");
            expect_that!(next, eq(Some(REFRESH)), "at {at}");
            before = seen;
        }
        expect_that!(window.draw(400), eq(NOTHING));

        // What says something else meanwhile stays.
        window.mouse(1000, false);
        window.draw(1000);
        window.say(1100, Message::SENT);
        window.mouse(1200, true);
        expect_that!(window.message(), some(eq(&Message::SENT)));
    }

    /// A message that is over while it takes the place of another gets no more of its text.
    #[gtest]
    fn what_is_over_early_stops_turning() {
        let mut window = Window::new();
        window.say(0, Message::SENT);
        window.draw(0);
        window.draw(300);
        window.mouse(1000, false);
        window.draw(1000);
        window.draw(1016);
        let mut before = window.text_opacity();
        expect_that!(before, all!(gt(0.1), lt(0.3)));
        window.mouse(1020, true);
        for at in (1032..1420).step_by(16) {
            expect_that!(window.draw(at).0, gt(0.0), "at {at}");
            expect_that!(window.text_opacity(), lt(before), "at {at}");
            before = window.text_opacity();
        }
        expect_that!(window.draw(1420), eq(NOTHING));
    }

    /// A problem is said when it begins, and not again for as long as it lasts.
    #[gtest]
    fn a_problem_is_said_once() {
        let mut window = Window::new();
        for (at, works, said) in [
            (0, true, None),
            (10_000, false, Some(Message::NO_MOUSE)),
            (20_000, false, None),
            (30_000, true, None),
            (40_000, false, Some(Message::NO_MOUSE)),
        ] {
            window.mouse(at, works);
            window.draw(at);
            expect_that!(window.message(), eq(&said), "at {at}");
        }
    }

    /// Only another source than that of the last picture is said, and of several in a row the last one
    /// alone is left.
    #[gtest]
    fn another_source_is_said() {
        let (hdmi, usb) = (Some(Cable::Hdmi), Some(Cable::Usb));
        let mut window = Window::new();
        for (at, is_shown, source, said) in [
            // Neither had a picture.
            (0, false, "guest", None),
            (50, false, "physical", None),
            // The first picture is here before the report that names its source.
            (100, false, "switching_to_guest", None),
            (150, true, "guest", None),
            // On the way to the other one, and back
            (200, true, "switching_to_physical", None),
            (300, false, "guest", None),
            (400, true, "switching_to_physical", None),
            // The picture pauses while it changes.
            (500, false, "physical", hdmi),
            (600, false, "physical", hdmi),
            (700, true, "switching_to_guest", hdmi),
            (800, true, "guest", usb),
            (900, true, "physical", hdmi),
        ] {
            window.report(at, is_shown, source);
            window.draw(at);
            let said = said.map(Message::comes_over);
            expect_that!(window.message(), eq(&said), "at {at}");
        }
        // 0.3 + 1 + 0.06 × 27 s, and 0.4 s to go
        expect_that!(window.draw(4220), eq(NOTHING));
        // Still without a picture
        window.report(5000, false, "physical");
        expect_that!(window.message(), none());
    }

    /// What was said of the source ends with the session, whether the user saw it or not.
    #[gtest]
    fn the_next_session_says_nothing_of_the_last() {
        for free in [false, true] {
            let mut window = Window::new();
            window.free = free;
            window.report(0, false, "physical");
            window.report(100, true, "guest");
            window.draw(100);
            window.draw(400);
            expect_that!(window.message(), some(eq(&Message::comes_over(Cable::Usb))));

            window.notices.end_session();
            window.video = VideoState::default();
            window.free = true;
            window.report(500, false, "physical");
            expect_that!(window.draw(500), eq(NOTHING), "free: {free}");
        }
    }

    /// The source takes the place of its own kind only, and every other message takes that of all.
    #[gtest]
    fn the_source_pushes_nothing_out() {
        let connected = Message::connected(Way::JetKvm);
        for other in [
            Message::FILE_NOT_SENT,
            connected.clone(),
            Message::FULL_SCREEN,
        ] {
            let mut window = Window::new();
            window.say(0, other.clone());
            window.report(0, false, "physical");
            for (at, source) in [(100, "guest"), (200, "physical")] {
                window.report(at, true, source);
                window.draw(at);
                expect_that!(window.message(), some(eq(&other)));
            }
            // What was left out does not come later, and the next change is said again.
            expect_that!(window.draw(20_000), eq(NOTHING));
            window.report(20_100, true, "guest");
            expect_that!(window.message(), some(eq(&Message::comes_over(Cable::Usb))));
            window.say(20_200, other.clone());
            expect_that!(window.message(), some(eq(&other)));
        }

        let mut window = Window::new();
        window.notices.use_way(Way::Direct, window.at(0));
        window.say(0, Message::FILE_NOT_SENT);
        window.notices.use_way(Way::JetKvm, window.at(100));
        expect_that!(window.message(), some(eq(&connected)));
    }

    /// Every new attempt meets the same computer, and says nothing more of it.
    #[gtest]
    fn an_unpaired_computer_is_said_once() {
        let mut window = Window::new();
        window.notices.not_paired("office", window.at(0));
        expect_that!(window.message(), some(eq(&Message::not_paired("office"))));
        window.draw(0);
        window.draw(10_000);
        window.notices.not_paired("office", window.at(10_000));
        expect_that!(window.message(), none());
    }

    /// The microphone's label shows each change of it for as long as that takes to read, whatever is in
    /// the middle, and never gets brighter once nothing records.
    #[gtest]
    fn the_label_goes_while_the_microphone_stays_on() {
        let mut window = Window::new();
        window.free = false;
        let mut label = |light, milliseconds| {
            window
                .notices
                .use_microphone(light, window.at(milliseconds));
            let (blurred, next) = window.draw(milliseconds);
            expect_that!(blurred, eq(0.0));
            let painted = window.notices.label.map(|label| (label.text, label.last));
            (painted, next)
        };
        expect_that!(label(Light::Off, 0), eq((None, None)));
        // 0.3 + 1 + 0.06 × 16 s, and 0.4 s to go
        for (at, seen, next) in [
            (0, 0.0, REFRESH),
            (300, 1.0, Duration::from_millis(1960)),
            (2260, 1.0, REFRESH),
        ] {
            let (painted, then) = label(Light::On, at);
            let is_on = (eq("Microphone is on"), near(seen, 1e-3));
            expect_that!(painted, some(is_on), "at {at}");
            expect_that!(then, some(eq(next)), "at {at}");
        }
        expect_that!(label(Light::On, 2660), eq((None, None)));

        label(Light::Stopping, 9000);
        let turning_off = |level| some((eq("Microphone is turning off"), near(level, 1e-3)));
        expect_that!(label(Light::Stopping, 9060).0, turning_off(0.2));
        // It goes from there on, however much later the next draw is.
        expect_that!(label(Light::Off, 9100).0, turning_off(0.2));
        expect_that!(label(Light::Off, 9140).0, turning_off(0.1));
        expect_that!(label(Light::Off, 9180), eq((None, None)));
    }

    /// Writes messages in windows of three sizes, over a light and a dark screen, to `target/notices`.
    #[test]
    #[ignore = "draws on a GPU, for a person to look at"]
    fn draw_the_notices() -> eyre::Result<()> {
        let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/notices");
        std::fs::create_dir_all(&directory)?;
        let gpu = Gpu::new(wgpu::Features::empty())?;
        let jetkvm = Message::connected(Way::JetKvm);
        for (theme, desktop) in [("light", hero::LIGHT), ("dark", hero::DARK)] {
            for (name, size, message) in [
                ("one-line", [1280, 720], jetkvm.clone()),
                ("source", [1280, 720], Message::comes_over(Cable::Usb)),
                ("two-lines", [1280, 720], Message::FILE_NOT_SENT),
                ("large-one-line", [2560, 1440], jetkvm.clone()),
                ("large-two-lines", [2560, 1440], Message::FILE_NOT_SENT),
                ("narrow", [320, 480], Message::NO_INPUT),
            ] {
                let file = directory.join(format!("{theme}-{name}.png"));
                let mut notices = Notices::default();
                let said = Instant::now();
                notices.say(message, said);
                notices.use_microphone(Light::On, said);
                notices.begin_draw(said, Some(Vec2::ZERO));
                preview::draw(&gpu, &file, size, Theme::Dark, &[], |ui, _| {
                    let screen = Rect::from_min_size(Pos2::ZERO, size.map(f32::from).into());
                    desktop.show(ui, screen);
                    notices.paint(ui.ctx(), said + FADE_IN, true);
                })?;
            }
        }
        Ok(())
    }
}
