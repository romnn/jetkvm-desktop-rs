//! What the viewer asks and offers: why there is no picture and what helps, and
//! the button that opens the side window.

use egui::{Align2, Color32, Id, Order, Ui, vec2};

use crate::side::snapshot::Absence;
use crate::side::theme::{Face, Palette};

/// How close to the viewer's top edge the pointer calls for the button that opens the side
/// window, and how far away it lets go of it, in points.
const CALL: f32 = 2.0;
const LET_GO: f32 = 48.0;

/// Whether the pointer calls for the button that opens the side window at `y` points below the viewer's
/// top edge, or keeps it where it is `offered`.
pub fn calls_for_side_window(y: f32, offered: bool) -> bool {
    y <= if offered { LET_GO } else { CALL }
}

/// Says why there is no picture, with a button for each of the `offers`, which `label` names; returns
/// the one that was clicked.
pub fn absence<T>(
    context: &egui::Context,
    absence: &Absence,
    offers: impl IntoIterator<Item = T>,
    label: impl Fn(&T) -> &'static str,
) -> Option<T> {
    let palette = Palette::of(egui::Theme::Dark);
    let screen = context.content_rect();
    let mut clicked = None;
    egui::Area::new(Id::unique("absence"))
        .order(Order::Middle)
        .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
        .show(context, |ui| {
            ui.set_max_width((screen.width() - 48.0).clamp(120.0, 420.0));
            ui.vertical_centered(|ui| {
                line(ui, absence.headline, Face::Medium, 20.0, palette.ink);
                line(ui, &absence.text, Face::Regular, 13.0, palette.quiet);
                for offer in offers {
                    ui.add_space(10.0);
                    let text = egui::text::LayoutJob::single_section(
                        label(&offer).to_owned(),
                        Face::Regular.format(13.0, palette.accent),
                    );
                    if ui.add(egui::Button::new(text).frame(false)).clicked() {
                        clicked = Some(offer);
                    }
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
    *offered = height.is_some_and(|y| calls_for_side_window(y, *offered));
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
