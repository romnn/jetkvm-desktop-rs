//! The viewer explains why there is no picture and offers controls at the top edge.

use egui::{Align2, Color32, Id, Order, Ui, vec2};

use crate::side;
use crate::side::snapshot::Absence;
use crate::side::theme::{Face, Palette};

/// Distance from the top edge in points at which the buttons appear.
const CALL: f32 = 2.0;
/// Distance in points beyond which the buttons disappear.
const LET_GO: f32 = 48.0;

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

/// What the user can choose at the viewer's top edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AtTop {
    Controls,
    /// Fills the screen with the picture, or gives it back its window.
    FillScreen(bool),
}

/// Offers full screen at the viewer's top edge on systems without a menu bar.
/// Controls appears beside it when the side window is closed or behind the picture.
///
/// Returns what the user clicked and records whether the buttons are visible in `offered`.
pub fn top_buttons(
    context: &egui::Context,
    offered: &mut bool,
    has_side: bool,
    is_full: bool,
) -> Option<AtTop> {
    let height = context.input(|input| input.pointer.latest_pos().map(|position| position.y));
    *offered = height.is_some_and(|y| y <= if *offered { LET_GO } else { CALL });
    if !*offered {
        return None;
    }
    let palette = Palette::of(egui::Theme::Dark);
    let mut clicked = None;
    egui::Area::new(Id::unique("top buttons"))
        .order(Order::Foreground)
        .anchor(Align2::CENTER_TOP, vec2(0.0, 8.0))
        .show(context, |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.spacing_mut().button_padding.x = 16.0;
            ui.horizontal(|ui| {
                if (!has_side || is_full) && top_button(ui, side::TITLE, &palette) {
                    clicked = Some(AtTop::Controls);
                }
                if top_button(ui, side::full_screen_label(is_full), &palette) {
                    clicked = Some(AtTop::FillScreen(!is_full));
                }
            });
        });
    clicked
}

/// Returns whether the user clicked this button at the top edge.
///
/// The `label` is its identity, so a press on one that has become another by the release is no click.
fn top_button(ui: &mut Ui, label: &str, palette: &Palette) -> bool {
    let text = egui::text::LayoutJob::single_section(
        label.to_owned(),
        Face::Regular.format(13.0, palette.ink),
    );
    let button = egui::Button::new(text)
        .fill(palette.raised)
        .corner_radius(8)
        .min_size(vec2(96.0, 28.0));
    ui.push_id(label, |ui| ui.add(button)).inner.clicked()
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::picker::preview::Pages;
    use crate::side::{hero, preview};
    use color_eyre::eyre;
    use egui::{Event, Rect, pos2};
    use googletest::prelude::*;
    use jetkvm_desktop_offscreen::Gpu;

    /// The buttons are over the picture only while the pointer calls them.
    #[gtest]
    fn the_buttons_come_and_go_with_the_pointer() {
        let pages = Pages::new();
        let mut offered = false;
        let mut pointer_at = |events: Vec<Event>| {
            pages.show(events, |ui| {
                let clicked = top_buttons(ui.ctx(), &mut offered, true, false);
                Some((offered, clicked))
            })
        };
        let moved = |y| vec![Event::PointerMoved(pos2(100.0, y))];
        for (y, shows) in [
            (300.0, false),
            (20.0, false),
            (1.0, true),
            (30.0, true),
            (60.0, false),
        ] {
            let expected = some(eq((shows, None)));
            expect_that!(pointer_at(moved(y)), expected, "at {y}");
        }
    }

    /// Each button does what it says, and the one for the side window is there only when it is of use.
    #[gtest]
    fn each_button_does_what_it_says() {
        use AtTop::{Controls, FillScreen};

        for (has_side, is_full, expected) in [
            (true, false, &[FillScreen(true)][..]),
            (false, false, &[Controls, FillScreen(true)]),
            (true, true, &[Controls, FillScreen(false)]),
            (false, true, &[Controls, FillScreen(false)]),
        ] {
            let pages = Pages::new();
            let mut offered = true;
            let mut show = |ui: &mut Ui| top_buttons(ui.ctx(), &mut offered, has_side, is_full);
            // The first pass only measures them.
            pages.show(vec![Event::PointerMoved(pos2(1.0, 1.0))], &mut show);
            let width = pages.show(Vec::new(), |ui| Some(ui.ctx().content_rect().width()));
            let places = (0..40_u8).map(|step| width.unwrap_or_default() * f32::from(step) / 40.0);
            let mut clicked: Vec<AtTop> = places
                .filter_map(|x| pages.click(pos2(x, 22.0), &mut show))
                .collect();
            clicked.dedup();
            expect_that!(
                clicked,
                eq(expected),
                "from left to right with {has_side} and {is_full}"
            );
        }
    }

    /// Writes the buttons at the top edge, over a light and a dark screen, to `target/notices`.
    #[test]
    #[ignore = "draws on a GPU, for a person to look at"]
    fn draw_the_top_buttons() -> eyre::Result<()> {
        let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/notices");
        std::fs::create_dir_all(&directory)?;
        let gpu = Gpu::new(wgpu::Features::empty())?;
        for (theme, desktop) in [("light", hero::LIGHT), ("dark", hero::DARK)] {
            for (name, has_side, is_full) in [
                ("window", true, false),
                ("window-without-controls", false, false),
                ("full-screen", true, true),
            ] {
                let file = directory.join(format!("{theme}-top-{name}.png"));
                let size = [1280, 720];
                let (mut offered, at_the_edge) = (false, [pos2(500.0, 1.0)]);
                let dark = egui::Theme::Dark;
                preview::draw(&gpu, &file, size, dark, &at_the_edge, |ui, _| {
                    let screen = Rect::from_min_size(egui::Pos2::ZERO, size.map(f32::from).into());
                    desktop.show(ui, screen);
                    top_buttons(ui.ctx(), &mut offered, has_side, is_full);
                })?;
            }
        }
        Ok(())
    }
}
