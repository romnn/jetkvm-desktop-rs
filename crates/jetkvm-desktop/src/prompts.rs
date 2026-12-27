//! What the viewer asks and offers: why there is no picture and what helps, the password prompt, and
//! the button that opens the side window.

use egui::{Align2, Color32, Id, Order, Ui, vec2};

use crate::side::snapshot::Absence;
use crate::side::theme::{Face, Palette};

/// How close to the viewer's top edge the pointer calls for the button that opens the side
/// window, and how far away it lets go of it, in points.
const CALL: f32 = 2.0;
const LET_GO: f32 = 48.0;

/// Says why there is no picture, with the button that helps, if `remedy` names one; returns whether
/// it was clicked.
pub fn absence(context: &egui::Context, absence: &Absence, remedy: Option<&str>) -> bool {
    let palette = Palette::of(egui::Theme::Dark);
    let screen = context.content_rect();
    let mut clicked = false;
    egui::Area::new(Id::unique("absence"))
        .order(Order::Middle)
        .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
        .show(context, |ui| {
            ui.set_max_width((screen.width() - 48.0).clamp(120.0, 420.0));
            ui.vertical_centered(|ui| {
                line(ui, absence.headline, Face::Medium, 20.0, palette.ink);
                line(ui, &absence.text, Face::Regular, 13.0, palette.quiet);
                if let Some(remedy) = remedy {
                    ui.add_space(10.0);
                    let text = egui::text::LayoutJob::single_section(
                        remedy.to_owned(),
                        Face::Regular.format(13.0, palette.accent),
                    );
                    clicked = ui.add(egui::Button::new(text).frame(false)).clicked();
                }
            });
        });
    clicked
}

fn line(ui: &mut Ui, text: &str, face: Face, size: f32, color: Color32) {
    let mut job = egui::text::LayoutJob::single_section(text.to_owned(), face.format(size, color));
    job.halign = egui::Align::Center;
    job.wrap.max_width = ui.available_width();
    ui.add(egui::Label::new(job).selectable(false));
}

/// Offers to open the side window again while the pointer is at the viewer's top edge, where
/// the platform has no menu bar for it; `offered` keeps whether the button shows.
///
/// Returns whether it was clicked.
pub fn side_window_button(context: &egui::Context, offered: &mut bool) -> bool {
    let height = context.input(|input| input.pointer.latest_pos().map(|position| position.y));
    *offered = height.is_some_and(|y| y <= if *offered { LET_GO } else { CALL });
    if !*offered {
        return false;
    }
    let palette = Palette::of(egui::Theme::Dark);
    egui::Area::new(Id::unique("side window button"))
        .order(Order::Foreground)
        .anchor(Align2::CENTER_TOP, vec2(0.0, 8.0))
        .show(context, |ui| {
            let text = egui::text::LayoutJob::single_section(
                "Statistics".to_owned(),
                Face::Regular.format(13.0, palette.ink),
            );
            ui.add_sized(
                vec2(96.0, 28.0),
                egui::Button::new(text)
                    .fill(palette.raised)
                    .corner_radius(8),
            )
            .clicked()
        })
        .inner
}

/// Asks for the device's password in a window of its own, and returns it once the user
/// submits it.
///
/// While the device refuses logins, `enabled` is false and only `reason` explains why.
pub fn password(
    context: &egui::Context,
    reason: Option<&str>,
    enabled: bool,
    password: &mut String,
) -> Option<String> {
    let mut submitted = None;
    egui::Window::new("Password")
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .show(context, |ui| {
            ui.label("The device requires a password.");
            if let Some(reason) = reason {
                ui.colored_label(ui.visuals().warn_fg_color, reason);
            }
            ui.add_enabled_ui(enabled, |ui| {
                let field = ui.add(
                    egui::TextEdit::singleline(password)
                        .password(true)
                        .hint_text("password"),
                );
                let entered =
                    field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                let clicked = ui.button("Log in").clicked();
                if (entered || clicked) && !password.is_empty() {
                    submitted = Some(std::mem::take(password));
                    // The field's undo history holds what was typed, in plain text.
                    ui.data_mut(|data| data.remove::<egui::text_edit::TextEditState>(field.id));
                } else if ui.memory(|memory| memory.focused().is_none()) {
                    field.request_focus();
                }
            });
        });
    submitted
}
