//! The question for the password of the JetKVM.

use egui::{Align2, CornerRadius, Id, Key, Rect, Sense, Stroke, Ui, vec2};

use super::{FIELD, NOTE, accented, frame, middle, paragraph, press};
use crate::side::snapshot::capitalized;
use crate::side::theme::{Face, Palette};

/// The size of what the user types, and the space beside it.
const LETTER: f32 = 17.0;
const PADDING: f32 = 16.0;

/// What stands in the question for the password, which goes on until the JetKVM has let this viewer in.
#[derive(Debug, Default)]
pub struct Password {
    typed: String,
    /// Whether the JetKVM checks a password, for which as many letters stand in `typed`.
    checking: bool,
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
        !self.typed.is_empty() && !self.checking
    }

    /// Whether the JetKVM checks a password from here.
    pub fn is_checking(&self) -> bool {
        self.checking
    }

    /// Takes it that the check is over.
    pub fn checked(&mut self) {
        if std::mem::take(&mut self.checking) {
            self.typed.clear();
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
            let entered = self.field(ui, id.with("field"), gate, palette);
            let quiet = palette.quiet;
            let (text, ink) = match gate {
                Gate::Open { reason: None } => ("The same as on its web page.".to_owned(), quiet),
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

            let ready = matches!(gate, Gate::Open { .. }) && !self.typed.is_empty();
            let look = if ready { accented(palette) } else { *palette };
            let button = middle(ui);
            let pressed = press(ui, button, id.with("log in"), "Log In", ready, &look);
            if !ready || !(entered || pressed) {
                return None;
            }
            // The field's undo history holds what was typed, in plain text.
            ui.data_mut(|data| data.remove::<egui::text_edit::TextEditState>(id.with("field")));
            self.checking = true;
            let letters = "•".repeat(self.typed.chars().count());
            Some(std::mem::replace(&mut self.typed, letters))
        })
    }

    /// Draws the field, which has the keyboard while the JetKVM takes a password; returns whether the
    /// user ended it with the Enter key.
    fn field(&mut self, ui: &mut Ui, id: Id, gate: &Gate, palette: &Palette) -> bool {
        let open = matches!(gate, Gate::Open { .. });
        ui.add_space(16.0);
        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), FIELD.y), Sense::hover());
        let rect = Rect::from_center_size(row.center(), FIELD);
        ui.painter()
            .rect_filled(rect, CornerRadius::same(10), palette.raised);
        let inside = rect.shrink2(vec2(PADDING, 0.0));
        let ink = if open { palette.ink } else { palette.quiet };
        let field = egui::TextEdit::singleline(&mut self.typed)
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

    /// The Enter key sends a password once, of which nothing stays in the window but its length, and the
    /// field is empty for the next one.
    #[gtest]
    fn a_password_is_sent_once() {
        let mut window = Window::new();
        expect_that!(window.enter(&OPEN, ""), none());
        expect_that!(
            window.enter(&OPEN, "open says me"),
            some(eq("open says me"))
        );
        expect_that!(window.password.typed, eq(&"•".repeat(12)));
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
