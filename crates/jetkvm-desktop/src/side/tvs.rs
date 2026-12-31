//! The button in Metrics that streams to a TV, and the panel with the TVs that it opens.

use egui::{Align2, Id, Popup, PopupCloseBehavior, Rect, RectAlign, Ui};
use jetkvm_desktop_cast::{Failure, Playing, Stage, Status};

use super::TVS;
use super::settings::{Row, Value, group, note};
use super::snapshot::{Action, Snapshot};
use super::theme::{self, Face, Palette};
use super::view::{button, floating, write};
use crate::{NAME, tv};

/// Leaves the same space at the left edge of the window as the tabs do.
const WIDTH: f32 = 274.0;
const GAP: f32 = 6.0;

/// Draws the button in `rect`, and the panel while it is open.
pub fn show(
    ui: &Ui,
    rect: Rect,
    snapshot: &Snapshot,
    palette: &Palette,
    actions: &mut Vec<Action>,
) {
    let playing = snapshot.tv.playing();
    let response = button(ui, rect, Id::unique("tvs"), TVS, 10, true, palette);
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_has_popup(egui::accesskit::HasPopup::Dialog);
        node.set_expanded(snapshot.tvs_shown);
        if let Some(playing) = playing {
            node.set_description(format!("Playing on {}", playing.tv.name));
        }
    });
    let ink = if playing.is_some() {
        palette.accent
    } else {
        palette.ink
    };
    write(
        ui,
        rect.center(),
        Align2::CENTER_CENTER,
        theme::TV,
        Face::Icon,
        19.0,
        ink,
    );

    let mut open = snapshot.tvs_shown;
    let room = ui.ctx().content_rect().bottom() - rect.bottom();
    Popup::from_response(&response)
        .open_bool(&mut open)
        .align(RectAlign::BOTTOM_END)
        .gap(GAP)
        .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
        .frame(floating(palette).corner_radius(14))
        .show(|ui| {
            ui.set_width(WIDTH);
            egui::ScrollArea::vertical()
                .max_height(room - 40.0)
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                .show(ui, |ui| {
                    panel(ui, snapshot, &palette.on_floating(), actions);
                });
        });
    if response.clicked() {
        open = !snapshot.tvs_shown;
    }
    if open != snapshot.tvs_shown {
        actions.push(Action::ShowTvs(open));
    }
}

/// Shows the TVs there are, and what one needs from the user.
fn panel(ui: &mut Ui, snapshot: &Snapshot, palette: &Palette, actions: &mut Vec<Action>) {
    let (rows, hint) = match &snapshot.tv {
        tv::State::Off => (vec![looking()], None),
        tv::State::Failed(reason) => (vec![], Some(reason.clone())),
        tv::State::Waiting(reason) => (vec![], Some(format!("No TV can play yet: {reason}."))),
        tv::State::On(status) => (rows(status), hint(status)),
    };
    group(ui, TVS, rows, palette, actions);
    // Whatever the TVs do meanwhile, until forgetting them works.
    let unforgotten = snapshot.tvs_unforgotten.as_ref();
    let unforgotten = unforgotten.map(|reason| format!("The TVs are still paired: {reason}."));
    for text in unforgotten.into_iter().chain(hint) {
        note(ui, &text, palette);
    }
    ui.add_space(16.0);
}

fn looking() -> Row<'static> {
    Row {
        name: "Looking for TVs…",
        value: Value::Text(""),
    }
}

fn rows(status: &Status) -> Vec<Row<'_>> {
    let playing = status.playing.as_ref();
    // One that came with Moonlight, or has not answered the search for a while
    let other = playing.map(|playing| &playing.tv);
    let other = other.filter(|tv| status.found.iter().all(|found| found.id != tv.id));
    let tvs = status.found.iter().chain(other);
    let mut rows: Vec<_> = tvs
        .map(|tv| {
            let (label, action) = match playing.filter(|playing| playing.tv.id == tv.id) {
                Some(Playing { stage, .. }) => match stage {
                    Stage::Connecting => ("Cancel", Action::StopTv),
                    Stage::Streaming => ("Stop", Action::StopTv),
                },
                None => ("Play", Action::PlayOnTv(tv.clone())),
            };
            Row {
                name: &tv.name,
                value: Value::Button {
                    id: Id::unique(("tv", &tv.id, label)),
                    label,
                    action,
                },
            }
        })
        .collect();
    if rows.is_empty() {
        rows.push(looking());
    }
    if let Some(request) = status.pairing {
        rows.push(Row {
            name: "PIN on the TV",
            value: Value::Pin(request),
        });
    }
    rows.push(Row {
        name: "Paired TVs",
        value: Value::Button {
            id: Id::unique("forget"),
            label: "Forget",
            action: Action::ForgetTvs,
        },
    });
    rows
}

/// Says what the TV is doing, what went wrong, or what the user can do.
fn hint(status: &Status) -> Option<String> {
    if status.pairing.is_some() {
        return None;
    }
    if let Some(playing) = &status.playing {
        let name = &playing.tv.name;
        return match playing.stage {
            Stage::Connecting if playing.needs_h264 => Some(format!(
                "{name} takes only H.264, so the stream begins anew."
            )),
            Stage::Connecting => Some(format!("Connecting to {name}…")),
            Stage::Streaming => None,
        };
    }
    if let Some(Failure { tv, reason }) = &status.failure {
        return Some(format!("{tv} does not play: {reason}."));
    }
    Some(match &status.moonlight {
        Some(err) => format!("Play on a TV here. The Moonlight app cannot: {err}."),
        None => format!("Play on a TV here, or open the Moonlight app on one and choose {NAME}."),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::side::preview;
    use egui::vec2;
    use googletest::prelude::*;
    use jetkvm_desktop_cast::PinRequest;
    use std::time::Instant;

    /// Draws the panel while a TV waits for the PIN of its request of this `number` and the user
    /// types `text`; returns the PINs which that completes.
    fn typed(context: &egui::Context, number: u64, text: &str) -> Vec<String> {
        let mut snapshot = preview::snapshot(preview::State::Normal, Instant::now());
        if let tv::State::On(status) = &mut snapshot.tv
            && let Some(request) = &mut status.pairing
        {
            *request = PinRequest(number);
        }
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(312.0, 834.0))),
            events: vec![egui::Event::Text(text.to_owned())],
            ..egui::RawInput::default()
        };
        let mut actions = Vec::new();
        let mut output = context.run_ui(input, |ui| {
            panel(
                ui,
                &snapshot,
                &Palette::of(egui::Theme::Light),
                &mut actions,
            );
        });
        output.textures_delta.clear();
        let pins = actions.into_iter().filter_map(|action| match action {
            Action::EnterPin { pin, .. } => Some(pin),
            _ => None,
        });
        pins.collect()
    }

    fn context() -> egui::Context {
        let context = egui::Context::default();
        theme::dress(&context);
        context
    }

    /// The field for a TV's PIN takes the keyboard by itself, and hands over four digits.
    #[gtest]
    fn a_pin_is_done_at_its_fourth_digit() {
        let context = context();
        expect_that!(typed(&context, 1, "7"), is_empty());
        expect_that!(typed(&context, 1, "12x"), is_empty());
        expect_that!(typed(&context, 1, "3"), is_empty());
        expect_that!(typed(&context, 1, "45"), elements_are![eq("1234")]);
        expect_that!(typed(&context, 1, "5"), is_empty());
    }

    /// What the user typed for one request is not there for the next one, also when the window
    /// never drew the time in which no TV waited.
    #[gtest]
    fn a_pin_is_typed_for_one_request() {
        let context = context();
        expect_that!(typed(&context, 1, ""), is_empty());
        expect_that!(typed(&context, 1, "12"), is_empty());
        expect_that!(typed(&context, 2, "34"), is_empty());
        expect_that!(typed(&context, 2, "56"), elements_are![eq("3456")]);
    }
}
