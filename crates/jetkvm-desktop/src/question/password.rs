//! The question for the password of the JetKVM, and the field in which any password is entered.

use egui::{Align2, CornerRadius, Id, Key, Rect, Sense, Stroke, Ui, vec2};

use super::{FIELD, NOTE, accented, frame, middle, paragraph, press};
use crate::side::snapshot::capitalized;
use crate::side::theme::{Face, Palette};

/// The size of what the user types, and the space beside it.
const LETTER: f32 = 17.0;
const PADDING: f32 = 16.0;

/// What stands in the question for a password, which goes on until the JetKVM has let this viewer in.
#[derive(Debug, Clone)]
pub enum Password {
    /// The user has typed this much of one.
    Typing(String),
    /// One of this many letters was sent, and is checked.
    Checking { letters: usize },
}

impl Default for Password {
    fn default() -> Self {
        Self::Typing(String::new())
    }
}

/// What the user did in the field.
#[derive(Debug, Clone, Copy)]
pub(super) struct Entered {
    /// Whether there is a password that can be sent.
    is_ready: bool,
    /// Whether they ended it with the Enter key.
    is_ended: bool,
}

/// What the JetKVM says to a password.
#[derive(Debug, Clone)]
pub enum Gate {
    /// It takes one, and `reason` says why the last one did not do.
    Open { reason: Option<String> },
    /// It takes none for now, for this reason.
    Shut { reason: String },
    /// It checks one.
    Checking,
}

impl Password {
    /// Whether the user has begun to type.
    pub fn is_typed(&self) -> bool {
        matches!(self, Self::Typing(typed) if !typed.is_empty())
    }

    /// Whether the JetKVM checks a password from here.
    pub fn is_checking(&self) -> bool {
        matches!(self, Self::Checking { .. })
    }

    /// Takes it that the check is over.
    pub fn checked(&mut self) {
        if self.is_checking() {
            *self = Self::default();
        }
    }

    /// Asks in the middle of the window, in the colors of `palette`; returns the password once the user
    /// has entered it.
    pub fn show(
        &mut self,
        context: &egui::Context,
        gate: &Gate,
        palette: &Palette,
    ) -> Option<String> {
        let id = Id::unique("password");
        frame(context, id, "Enter the JetKVM's password", palette, |ui| {
            let entered = self.fill(ui, id, gate, "The same as on its web page.", palette);
            let button = middle(ui);
            self.send(ui, id, button, "Log In", entered, palette)
        })
    }

    /// Draws the field and below it what the `gate` says, or else this `hint`.
    pub(super) fn fill(
        &mut self,
        ui: &mut Ui,
        id: Id,
        gate: &Gate,
        hint: &str,
        palette: &Palette,
    ) -> Entered {
        let is_ended = self.field(ui, id.with("field"), gate, palette);
        let quiet = palette.quiet;
        let (text, ink) = match gate {
            Gate::Open { reason: None } => (hint.to_owned(), quiet),
            Gate::Open {
                reason: Some(reason),
            }
            | Gate::Shut { reason } => (capitalized(reason), palette.trouble_ink),
            Gate::Checking => ("Connecting…".to_owned(), quiet),
        };
        let top = ui.cursor().top();
        ui.add_space(10.0);
        paragraph(ui, [(&text, Face::Regular.format(12.0, ink))]);
        // A reason with a path in it takes more than two lines.
        ui.add_space((top + NOTE - ui.cursor().top()).max(16.0));
        Entered {
            is_ready: matches!(gate, Gate::Open { .. }) && self.is_typed(),
            is_ended,
        }
    }

    /// Draws the button that sends what the user `entered`; returns the password once they do.
    pub(super) fn send(
        &mut self,
        ui: &Ui,
        id: Id,
        button: Rect,
        label: &str,
        entered: Entered,
        palette: &Palette,
    ) -> Option<String> {
        let Entered { is_ready, is_ended } = entered;
        let look = if is_ready {
            accented(palette)
        } else {
            *palette
        };
        let is_pressed = press(ui, button, id.with("go on"), label, is_ready, &look);
        if !is_ready || !(is_ended || is_pressed) {
            return None;
        }
        // The field's undo history holds what was typed, in plain text.
        ui.data_mut(|data| data.remove::<egui::text_edit::TextEditState>(id.with("field")));
        let Self::Typing(typed) = self else {
            return None;
        };
        let typed = std::mem::take(typed);
        let letters = typed.chars().count();
        *self = Self::Checking { letters };
        Some(typed)
    }

    /// Draws the field, which has the keyboard while the `gate` takes a password; returns whether the
    /// user ended it with the Enter key.
    fn field(&mut self, ui: &mut Ui, id: Id, gate: &Gate, palette: &Palette) -> bool {
        let mut letters;
        let (typed, open) = match self {
            Self::Typing(typed) => (typed, matches!(gate, Gate::Open { .. })),
            Self::Checking { letters: count } => {
                letters = "•".repeat(*count);
                (&mut letters, false)
            }
        };
        ui.add_space(16.0);
        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), FIELD.y), Sense::hover());
        let rect = Rect::from_center_size(row.center(), FIELD);
        ui.painter()
            .rect_filled(rect, CornerRadius::same(10), palette.raised);
        let inside = rect.shrink2(vec2(PADDING, 0.0));
        let ink = if open { palette.ink } else { palette.quiet };
        let field = egui::TextEdit::singleline(typed)
            .id(id)
            .password(true)
            .frame(egui::Frame::NONE)
            .margin(egui::Margin::ZERO)
            .font(egui::FontId::proportional(LETTER))
            .text_color(ink)
            .align(Align2::LEFT_CENTER)
            .interactive(open);
        let mut place = ui.new_child(egui::UiBuilder::new().max_rect(inside));
        place.visuals_mut().text_cursor.stroke = Stroke::new(1.5, palette.accent);
        let response = place.add_sized(inside.size(), field);
        let entered = response.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter));
        if open && (entered || ui.memory(|memory| memory.focused().is_none())) {
            response.request_focus();
        }
        entered
    }
}

#[cfg(test)]
mod tests {
    use egui::{Event, Theme};
    use googletest::prelude::*;

    use super::*;
    use crate::picker::preview::{Pages, press};

    const OPEN: Gate = Gate::Open { reason: None };

    struct Window {
        pages: Pages,
        password: Password,
    }

    impl Window {
        fn new() -> Self {
            let mut window = Self {
                pages: Pages::new(),
                password: Password::default(),
            };
            // The field gets the keyboard.
            for _ in 0..3 {
                window.show(&OPEN, vec![]);
            }
            window
        }

        fn show(&mut self, gate: &Gate, events: Vec<Event>) -> Option<String> {
            let palette = Palette::of(Theme::Dark);
            let Self { pages, password } = self;
            pages.show(events, |ui| password.show(ui.ctx(), gate, &palette))
        }

        fn enter(&mut self, gate: &Gate, text: &str) -> Option<String> {
            self.show(gate, vec![Event::Text(text.into())]);
            self.show(gate, vec![press(Key::Enter)])
        }
    }

    /// The Enter key sends a password once, of which only the length stays in the window, and the
    /// field is empty for the next one.
    #[gtest]
    fn a_password_is_sent_once() {
        let mut window = Window::new();
        expect_that!(window.enter(&OPEN, ""), none());
        expect_that!(
            window.enter(&OPEN, "open says me"),
            some(eq("open says me"))
        );
        expect_that!(
            window.password,
            matches_pattern!(Password::Checking { letters: eq(&12) })
        );
        expect_that!(window.enter(&Gate::Checking, "more"), none());

        window.password.checked();
        let wrong = Gate::Open {
            reason: Some("wrong password".into()),
        };
        window.show(&wrong, vec![]);
        expect_that!(window.enter(&wrong, "open sesame"), some(eq("open sesame")));
    }

    /// While the JetKVM takes no password, none can be typed.
    #[gtest]
    fn a_shut_gate_takes_no_password() {
        let mut window = Window::new();
        let shut = Gate::Shut {
            reason: "too many failed attempts".into(),
        };
        window.show(&shut, vec![]);
        expect_that!(window.enter(&shut, "open sesame"), none());
        expect_that!(window.password.is_typed(), eq(false));
    }
}
