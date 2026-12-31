//! What the user is asked about one computer, and for the password of its JetKVM or of this viewer: in place
//! of the list, or in the viewer.

mod connections;
mod dialog;
mod password;

pub use connections::{Connections, Reply};
pub use dialog::{Dialog, Outcome, Task, Work};
pub use password::{Gate, Password, Unlocking};

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::text::LayoutJob;
use egui::text_selection::visuals::paint_text_cursor;
use egui::{
    Align, Align2, Color32, CornerRadius, Galley, Id, Key, Rect, Sense, Stroke, TextFormat, Ui,
    Vec2, pos2, vec2,
};

use jetkvm_desktop_client::pairing::{self, Code, PublicKey};

use self::password::{Entry, Form};
use crate::connection::Request;
use crate::pairing::{KnownBy, PairFailure, PairOptions, Partner, Reason};
use crate::side::snapshot::sentence;
use crate::side::theme::{Face, Palette, mix};
use crate::side::view::{INSET, TEXT, button, fade, write};

/// How many digits a code has, in two groups.
const DIGITS: usize = 8;
const GROUP: usize = 4;
/// The size of a digit, the space before each, and the one before the second group.
const DIGIT: f32 = 24.0;
const SPACE: f32 = 6.0;
const GAP: f32 = 22.0;
const CARET: f32 = 26.0;

/// The most that a line of text takes, in points.
const WIDTH: f32 = 280.0;
const FIELD: Vec2 = vec2(236.0, 48.0);
/// The room between the field and the button, for two lines.
const NOTE: f32 = 50.0;
const BUTTON: Vec2 = vec2(114.0, 30.0);
/// The space between two buttons.
const BETWEEN: f32 = 8.0;

/// What the user is asked before this viewer connects to a computer or forgets one.
#[derive(Debug, Clone)]
pub enum Question {
    /// The computer does not know this viewer.
    Pair(Pairing),
    /// The viewer named `by` is connected to the computer.
    TakeOver { by: String },
    /// The computer asks for its password, and the `gate` says why the last one did not do.
    Password { entry: Password, gate: Gate },
    /// The viewer goes on by itself then, as the computer looks at no other password before.
    Wait { until: Instant },
    /// What answers does not prove that it is the computer that this viewer knows by its key.
    AnotherKey { by: KnownBy, partner: Partner },
    /// The user wants the computer with this key forgotten, which a code made known.
    Forget { key: PublicKey, state: Forgetting },
    /// The user wants a computer forgotten whose key is in this settings file.
    Declared { file: PathBuf },
}

/// How far the user is with forgetting a computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Forgetting {
    Asked,
    /// The user agreed, and it is being done.
    Agreed,
    /// It did not work, for this reason.
    Failed(String),
}

/// What the user answered.
#[derive(Debug, Clone)]
pub enum Answer {
    /// Goes back to where the user was before the question.
    Cancel,
    Pair(PairOptions),
    TakeOver,
    /// Connects with this password of the computer.
    Password(pairing::Password),
    /// Asks for the code of what answers now, which only the user's own computer shows.
    PairAgain(Partner),
    /// Forgets the computer with this key.
    Forget(PublicKey),
}

/// The exchange that makes the computer and this viewer known to each other.
#[derive(Debug, Clone)]
pub struct Pairing {
    /// Who has to know the code.
    partner: Partner,
    /// The digits of the code so far.
    typed: String,
    state: State,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    /// The user has to enter the code, once more if there is a reason.
    Asking(Option<Again>),
    /// The computer checks it, and connects if it is right.
    Checking,
}

/// What the user reads who has to enter a code once more.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Again {
    Reason(Reason),
    /// A sentence on what else went wrong.
    Failure(String),
}

impl Question {
    /// Asks for the code of `partner`, once more if there is a `reason`.
    pub fn pair(partner: Partner, reason: Option<Reason>) -> Self {
        Self::Pair(Pairing {
            partner,
            typed: String::new(),
            state: State::Asking(reason.map(Again::Reason)),
        })
    }

    /// Returns what a connection asks with this `request`.
    pub fn of(request: &Request) -> Self {
        match request {
            Request::Code { partner, forgotten } => {
                Self::pair(partner.clone(), forgotten.then_some(Reason::Forgotten))
            }
            Request::AnotherKey { known, partner } => Self::AnotherKey {
                by: known.by.clone(),
                partner: partner.clone(),
            },
            Request::Place { by } => Self::TakeOver { by: by.to_string() },
            Request::Password { was_wrong } => Self::Password {
                entry: Password::default(),
                gate: Gate::Open {
                    reason: was_wrong.then(|| "wrong password".into()),
                },
            },
            Request::Wait { until } => Self::Wait { until: *until },
        }
    }

    /// Asks once more after this `failure`.
    pub fn fail(&mut self, failure: PairFailure) {
        match self {
            Self::Pair(pairing) => pairing.fail(failure),
            Self::Forget { state, .. } => {
                *state = Forgetting::Failed(sentence(&failure.to_string()));
            }
            Self::TakeOver { .. }
            | Self::Password { .. }
            | Self::Wait { .. }
            | Self::AnotherKey { .. }
            | Self::Declared { .. } => {}
        }
    }

    /// Asks about the computer `name` in the middle of the window, in the colors of `palette`; returns
    /// the answer once there is one.
    ///
    /// Its buttons are those of `id`, of which each question has one of its own.
    pub fn show(
        &mut self,
        context: &egui::Context,
        id: Id,
        name: &str,
        palette: &Palette,
    ) -> Option<Answer> {
        let palette = *palette;
        let title = self.title(name);
        let accented = accented(&palette);
        frame(context, id, &title, &palette, |ui| match self {
            Self::Pair(pairing) => pairing.show(ui, id, name, &palette),
            Self::TakeOver { by } => Decision {
                text: &format!("If you take over, {by} is disconnected."),
                ink: palette.quiet,
                verb: "Take Over",
                answer: Some(Answer::TakeOver),
                // The other one can take it back.
                looks: [accented, palette],
            }
            .show(ui, id),
            Self::Password { entry, gate } => ask_for_password(ui, id, entry, gate, &palette),
            Self::Wait { until } => {
                let left = until.saturating_duration_since(Instant::now());
                let seconds = left.as_secs() + 1;
                ui.ctx()
                    .request_repaint_after(Duration::from_nanos(left.subsec_nanos().into()));
                ui.add_space(8.0);
                let text = format!("The viewer tries again in {seconds} s.");
                paragraph(ui, [(&text, Face::Regular.format(TEXT, palette.quiet))]);
                ui.add_space(18.0);
                back(ui, id, "Cancel", &palette)
            }
            Self::AnotherKey {
                by: KnownBy::Code,
                partner,
            } => Decision {
                text: &format!(
                    "If {name} was set up again, pair anew. Otherwise, something else \
                             answers there."
                ),
                ink: palette.quiet,
                verb: "Pair Again",
                answer: Some(Answer::PairAgain(partner.clone())),
                looks: [palette, accented],
            }
            .show(ui, id),
            Self::Forget { key, state } => {
                let is_asked = *state != Forgetting::Agreed;
                let (text, ink) = match state {
                    Forgetting::Failed(reason) => (reason.as_str(), palette.trouble_ink),
                    Forgetting::Asked | Forgetting::Agreed => {
                        ("To connect again, you need a new code.", palette.quiet)
                    }
                };
                let answer = Decision {
                    text,
                    ink,
                    verb: "Forget",
                    answer: is_asked.then_some(Answer::Forget(*key)),
                    looks: [palette, accented],
                }
                .show(ui, id)?;
                if let Answer::Forget(_) = answer {
                    *state = Forgetting::Agreed;
                }
                Some(answer)
            }
            Self::AnotherKey {
                by: KnownBy::Settings { file },
                ..
            } => {
                let text = format!("If {name} was set up again, change its key in");
                point_to(ui, id, &text, file, &palette)
            }
            Self::Declared { file } => {
                point_to(ui, id, "To forget it, remove its key from", file, &palette)
            }
        })
    }

    fn title(&self, name: &str) -> String {
        match self {
            Self::Pair(_) => format!("Enter the code from {name}"),
            Self::TakeOver { by } => format!("{by} is connected to {name}"),
            Self::Password { .. } => format!("Enter the password of {name}"),
            Self::Wait { .. } => "Too many wrong passwords".into(),
            Self::AnotherKey { .. } => format!("This may not be {name}"),
            Self::Forget { .. } => format!("Forget {name}?"),
            Self::Declared { .. } => format!("{name} is in your settings"),
        }
    }
}

/// Shows a question in the middle of the window, with the `title` above what `show` draws; returns what
/// that returned.
fn frame<T>(
    context: &egui::Context,
    id: Id,
    title: &str,
    palette: &Palette,
    show: impl FnOnce(&mut Ui) -> T,
) -> T {
    let window = context.content_rect();
    egui::Area::new(id)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .show(context, |ui| {
            ui.set_width((window.width() - 2.0 * INSET).min(WIDTH));
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            paragraph(ui, [(title, Face::Medium.format(17.0, palette.ink))]);
            show(ui)
        })
        .inner
}

/// Asks for the password of a computer; returns what the user decided.
fn ask_for_password(
    ui: &mut Ui,
    id: Id,
    entry: &mut Password,
    gate: &mut Gate,
    palette: &Palette,
) -> Option<Answer> {
    let form = Form {
        gate,
        hint: "Not the one for signing in there.",
        verb: "Connect",
        can_cancel: true,
    };
    let typed = match entry.ask(ui, id, &form, palette)? {
        Entry::Cancelled => return Some(Answer::Cancel),
        Entry::Sent(typed) => typed,
    };
    match pairing::Password::new(&typed) {
        Ok(password) => Some(Answer::Password(password)),
        // No computer has such a long one.
        Err(err) => {
            *entry = Password::default();
            *gate = Gate::Open {
                reason: Some(err.to_string()),
            };
            None
        }
    }
}

/// Writes `text` and the `file` that it is about, which the user has to change; returns the answer
/// once the user has read it.
fn point_to(ui: &mut Ui, id: Id, text: &str, file: &Path, palette: &Palette) -> Option<Answer> {
    let file = from_home(file);
    ui.add_space(8.0);
    let quiet = Face::Regular.format(TEXT, palette.quiet);
    let path = Face::Number.format(12.0, palette.ink);
    paragraph(ui, [(text, quiet.clone()), ("\n", quiet), (&file, path)]);
    ui.add_space(18.0);
    back(ui, id, "OK", palette)
}

/// Returns `file` as text, from the `~` of a shell on where it is the user's own.
fn from_home(file: &Path) -> String {
    let own = std::env::home_dir().and_then(|home| file.strip_prefix(home).ok());
    match own {
        Some(own) => Path::new("~").join(own).display().to_string(),
        None => file.display().to_string(),
    }
}

/// A question to go on or not.
struct Decision<'a> {
    text: &'a str,
    ink: Color32,
    /// The label of the button that goes on, and what that answers, unless the user has pressed it.
    verb: &'a str,
    answer: Option<Answer>,
    /// The colors of that button and of the one that cancels.
    looks: [Palette; 2],
}

impl Decision<'_> {
    /// Draws it, and returns what the user decided.
    ///
    /// No key goes on, unless the user moved to that button, so nobody does so by habit.
    fn show(self, ui: &mut Ui, id: Id) -> Option<Answer> {
        let Self {
            text,
            ink,
            verb,
            answer,
            looks: [go_on, cancel],
        } = self;
        ui.add_space(8.0);
        paragraph(ui, [(text, Face::Regular.format(TEXT, ink))]);
        ui.add_space(18.0);
        let [left, right] = buttons(ui);
        let went_on = press(ui, left, id.with("go on"), verb, answer.is_some(), &go_on);
        if push(ui, right, id.with("cancel"), "Cancel", &cancel) || escaped(ui) {
            return Some(Answer::Cancel);
        }
        answer.filter(|_| went_on)
    }
}

impl Pairing {
    /// Asks once more after this `failure`.
    fn fail(&mut self, failure: PairFailure) {
        let again = match failure {
            PairFailure::WrongCode { at } => {
                self.partner.leave_for_last(at);
                Again::Reason(Reason::Wrong)
            }
            PairFailure::NoneShown => Again::Reason(Reason::NoneShown),
            PairFailure::NoAnswer(reason) => {
                tracing::warn!(%reason, "the computer to pair with does not answer");
                Again::Reason(Reason::NoAnswer)
            }
            PairFailure::Other(text) => Again::Failure(sentence(&text)),
        };
        self.typed.clear();
        self.state = State::Asking(Some(again));
    }

    /// Asks for the code; returns it with its last digit, and shows from then on that it is checked.
    fn show(&mut self, ui: &mut Ui, id: Id, name: &str, palette: &Palette) -> Option<Answer> {
        ui.add_space(16.0);
        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), FIELD.y), Sense::hover());
        let rect = Rect::from_center_size(row.center(), FIELD);
        let code = self.field(ui, id.with("code"), rect, palette);

        let (note, _) = ui.allocate_exact_size(vec2(ui.available_width(), NOTE), Sense::hover());
        let note = note.with_min_y(note.top() + 10.0);
        ui.new_child(egui::UiBuilder::new().max_rect(note))
            .scope(|ui| self.note(ui, name, palette));

        let pair = code.map(|code| {
            Answer::Pair(PairOptions {
                partner: self.partner.clone(),
                code,
            })
        });
        back(ui, id, "Cancel", palette).or(pair)
    }

    /// Draws the field for the digits in `rect`, which has the keyboard while a code is asked for;
    /// returns the code once it is complete.
    fn field(&mut self, ui: &mut Ui, id: Id, rect: Rect, palette: &Palette) -> Option<Code> {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(10), palette.raised);
        let asking = matches!(self.state, State::Asking(_));
        let ink = if asking { palette.ink } else { palette.quiet };

        let whole = masked(ui, DIGITS, ink);
        let place = Align2::CENTER_CENTER.anchor_size(rect.center(), whole.size());
        let mut layouter = |ui: &Ui, text: &dyn egui::TextBuffer, _: f32| {
            masked(ui, text.as_str().chars().count(), ink)
        };
        let field = egui::TextEdit::singleline(&mut self.typed)
            .password(true)
            .id(id)
            .frame(egui::Frame::NONE)
            .margin(egui::Margin::ZERO)
            .desired_width(place.width())
            .layouter(&mut layouter)
            .interactive(asking);
        let mut inside = ui.new_child(egui::UiBuilder::new().max_rect(place));
        // The caret of egui would touch the digit before it, so another one is drawn below.
        inside.visuals_mut().text_cursor.stroke = Stroke::NONE;
        let shown = field.show(&mut inside);
        ui.ctx()
            .accesskit_node_builder(id, |node| node.set_label("Pairing code"));
        if asking && ui.memory(|memory| memory.focused().is_none()) {
            shown.response.request_focus();
        }

        // In the colors of the question, whatever the theme of the window that it is in
        ui.visuals_mut().text_cursor.stroke = Stroke::new(1.5, palette.accent);
        // Without the keyboard, a caret would only say that digits arrive here.
        let has_keyboard = ui.input(|input| input.focused);
        let caret = shown.cursor_range.filter(|_| has_keyboard);
        let caret = caret.map(|range| range.primary.index.0);
        // A dot stands for each digit that is still to come.
        let glyphs = whole.rows.iter().flat_map(|row| &row.glyphs);
        for (index, glyph) in glyphs.enumerate() {
            let slot = glyph.logical_rect().translate(place.min.to_vec2());
            if index >= self.typed.len() {
                let middle = pos2(slot.center().x, rect.center().y);
                ui.painter()
                    .circle_filled(middle, 2.0, palette.quiet.gamma_multiply(0.6));
            }
            if caret == Some(index) {
                let middle = pos2(slot.left() - 0.5 * SPACE, rect.center().y);
                let caret = Rect::from_center_size(middle, vec2(0.0, CARET));
                let time = ui.input(|input| input.time);
                paint_text_cursor(ui, ui.painter(), caret, time);
            }
        }
        // Whatever a pasted code has between its digits
        self.typed.retain(|character| character.is_ascii_digit());
        self.typed.truncate(DIGITS);
        let code = self.typed.parse().ok().filter(|_| asking)?;
        self.state = State::Checking;
        // The caret of the next code starts at the front again.
        ui.data_mut(|data| data.remove::<egui::text_edit::TextEditState>(id));
        Some(code)
    }

    /// Writes why a code is asked for once more, or how to get one.
    ///
    /// It names no command, as that differs with the way in which OS Services was installed.
    /// What answers could name one, but nobody should run what a stranger in the network says.
    fn note(&self, ui: &mut Ui, name: &str, palette: &Palette) {
        let State::Asking(again) = &self.state else {
            return paragraph(
                ui,
                [("Connecting…", Face::Regular.format(12.0, palette.quiet))],
            );
        };
        let (text, ink) = match again {
            None => (format!("No code? Show one on {name}."), palette.quiet),
            Some(Again::Reason(Reason::Forgotten)) => {
                let text = format!("{name} does not know this viewer any more.");
                (text, palette.quiet)
            }
            Some(Again::Reason(Reason::Wrong)) => ("Wrong code".to_owned(), palette.trouble_ink),
            Some(Again::Reason(Reason::NoneShown)) => {
                let text = format!("No code is valid now. Show one on {name}.");
                (text, palette.trouble_ink)
            }
            Some(Again::Reason(Reason::NoAnswer)) => {
                (format!("{name} does not answer."), palette.trouble_ink)
            }
            Some(Again::Failure(text)) => (text.clone(), palette.trouble_ink),
        };
        paragraph(ui, [(&text, Face::Regular.format(12.0, ink))]);
    }
}

/// A custom layouter gets the clear text, and egui gives its glyphs to screen readers.
fn masked(ui: &Ui, count: usize, ink: Color32) -> Arc<Galley> {
    let mut job = LayoutJob::default();
    for index in 0..count {
        let space = match index {
            0 => 0.0,
            GROUP => GAP,
            _ => SPACE,
        };
        let format = Face::Number.format(DIGIT, ink);
        job.append("•", space, format);
    }
    ui.painter().layout_job(job)
}

/// Writes the `parts` as one text in the middle, on as many lines as it needs.
fn paragraph<const PARTS: usize>(ui: &mut Ui, parts: [(&str, TextFormat); PARTS]) {
    let mut job = LayoutJob {
        halign: Align::Center,
        ..LayoutJob::default()
    };
    job.wrap.max_width = ui.available_width();
    for (text, format) in parts {
        job.append(text, 0.0, format);
    }
    ui.vertical_centered(|ui| ui.add(egui::Label::new(job).selectable(false)));
}

/// Takes the room for a row of two buttons, and returns the place of each.
fn buttons(ui: &mut Ui) -> [Rect; 2] {
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), BUTTON.y), Sense::hover());
    let aside = vec2(f32::midpoint(BUTTON.x, BETWEEN), 0.0);
    [-aside, aside].map(|aside| Rect::from_center_size(row.center() + aside, BUTTON))
}

/// Draws the button that only goes back to the list; returns that answer once the user gave it.
fn back(ui: &mut Ui, id: Id, label: &str, palette: &Palette) -> Option<Answer> {
    let button = middle(ui);
    let goes_back = push(ui, button, id.with("cancel"), label, palette) || escaped(ui);
    goes_back.then_some(Answer::Cancel)
}

/// Takes the room for a row with one button, and returns its place.
fn middle(ui: &mut Ui) -> Rect {
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), BUTTON.y), Sense::hover());
    Rect::from_center_size(row.center(), BUTTON)
}

/// Draws a button in `rect`; returns whether it was clicked.
fn push(ui: &Ui, rect: Rect, id: Id, label: &str, palette: &Palette) -> bool {
    press(ui, rect, id, label, true, palette)
}

/// Draws a button in `rect`, faded and dead unless `enabled`; returns whether it was clicked.
fn press(ui: &Ui, rect: Rect, id: Id, label: &str, enabled: bool, palette: &Palette) -> bool {
    let clicked = button(ui, rect, id, label, 8, enabled, palette).clicked();
    let (at, anchor) = (rect.center(), Align2::CENTER_CENTER);
    let ink = fade(palette.ink, enabled);
    write(ui, at, anchor, label, Face::Regular, TEXT, ink);
    clicked
}

/// The colors of the button that stands out.
fn accented(palette: &Palette) -> Palette {
    Palette {
        raised: palette.accent,
        hovered: mix(palette.accent, palette.on_accent, 0.12),
        ink: palette.on_accent,
        ..*palette
    }
}

fn escaped(ui: &Ui) -> bool {
    ui.input(|input| input.key_pressed(Key::Escape))
}

#[cfg(test)]
mod tests {
    use egui::{Event, Modifiers};
    use googletest::prelude::*;

    use super::*;
    use crate::picker::preview::{Pages, partner};
    use jetkvm_desktop_client::pairing::KeyPair;

    /// The window with one question in it.
    struct Window {
        pages: Pages,
        question: Question,
    }

    impl Window {
        fn new(question: Question) -> Self {
            let pages = Pages::new();
            let mut window = Self { pages, question };
            // The question finds its place, and its field gets the keyboard.
            for _ in 0..3 {
                window.show(vec![]);
            }
            window
        }

        fn show(&mut self, events: Vec<Event>) -> Option<Answer> {
            let Self { pages, question } = self;
            let palette = Palette::of(egui::Theme::Light);
            pages.show(events, |ui| {
                question.show(ui.ctx(), Id::unique("question"), "office", &palette)
            })
        }

        fn type_in(&mut self, text: &str) -> Option<Answer> {
            self.show(vec![Event::Text(text.to_owned())])
        }

        fn press(&mut self, key: Key) -> Option<Answer> {
            let event = |pressed| Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: Modifiers::NONE,
            };
            self.show(vec![event(true), event(false)])
        }
    }

    /// Returns the code that the answer pairs with, if it does.
    fn code(answer: Option<Answer>) -> Option<String> {
        match answer {
            Some(Answer::Pair(options)) => Some(options.code.as_str().to_owned()),
            _ => None,
        }
    }

    /// A code is sent once, with its last digit, and the one after a refusal starts anew.
    #[gtest]
    fn a_code_is_done_at_its_eighth_digit() -> googletest::Result<()> {
        let mut window = Window::new(Question::pair(partner(), None));
        expect_that!(window.type_in("4821").is_none(), eq(true));
        expect_that!(window.type_in("x509").is_none(), eq(true));
        expect_that!(code(window.type_in("3")), some(eq("48215093")));

        // While the computer checks it
        expect_that!(window.type_in("7").is_none(), eq(true));

        window.question.fail(PairFailure::WrongCode {
            at: "office".parse()?,
        });
        window.show(vec![]);
        expect_that!(window.type_in("1111").is_none(), eq(true));
        expect_that!(code(window.type_in("2222")), some(eq("11112222")));
        Ok(())
    }

    /// A code can be pasted as the other computer shows it, in two groups.
    #[gtest]
    fn a_code_can_be_pasted() {
        for pasted in ["48215093", "4821 5093", " 4821-5093\n"] {
            let mut window = Window::new(Question::pair(partner(), None));
            let answer = window.show(vec![Event::Paste(pasted.to_owned())]);
            expect_that!(code(answer), some(eq("48215093")), "{pasted:?}");
        }
    }

    /// A password is sent with the Enter key, and one that no computer can have is refused here.
    #[gtest]
    fn a_password_is_sent_with_enter() {
        let mut window = Window::new(Question::of(&Request::Password { was_wrong: false }));
        expect_that!(window.press(Key::Enter).is_none(), eq(true));
        window.type_in(&"o".repeat(1025));
        expect_that!(window.press(Key::Enter).is_none(), eq(true));
        window.show(vec![]);
        window.type_in("open sesame");
        expect_that!(
            window.press(Key::Enter),
            some(matches_pattern!(Answer::Password(_)))
        );
    }

    /// Enter goes on with no question of yes or no, Escape goes back from each, and a click on the left button goes
    /// on.
    #[gtest]
    fn nobody_goes_on_by_habit() {
        let by = "laptop".to_owned();
        for (question, answer) in [
            (Question::TakeOver { by }, "TakeOver"),
            (
                Question::AnotherKey {
                    by: KnownBy::Code,
                    partner: partner(),
                },
                "PairAgain",
            ),
            (
                Question::Forget {
                    key: KeyPair::generate().public(),
                    state: Forgetting::Asked,
                },
                "Forget",
            ),
        ] {
            let mut window = Window::new(question);
            let name = |answer: Option<Answer>| {
                let answer = format!("{:?}", answer?);
                answer.split('(').next().map(str::to_owned)
            };
            expect_that!(name(window.press(Key::Enter)), none());
            expect_that!(name(window.press(Key::Escape)), some(eq("Cancel")));
            let Window { pages, question } = &mut window;
            let answers = (0..48).filter_map(|step: u8| {
                let position = pos2(110.0, f32::from(step) * 10.0);
                let palette = Palette::of(egui::Theme::Light);
                name(pages.click(position, |ui| {
                    question.show(ui.ctx(), Id::unique("question"), "office", &palette)
                }))
            });
            let answers: Vec<_> = answers.collect();
            expect_that!(answers, all![not(is_empty()), each(eq(answer))]);
        }
    }
}
