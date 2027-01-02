//! The button in Metrics that streams to a TV, and the panel with the TVs that it opens.

use egui::{Align2, Id, Popup, PopupCloseBehavior, Rect, RectAlign, Ui, vec2};
use jetkvm_desktop_cast::{Failure, PinRequest, Playing, Stage, Status, Tv};

use super::TVS;
use super::settings::switch;
use super::snapshot::{Action, Setting, Snapshot};
use super::sound_calibration;
use super::theme::{self, Face, Palette};
use super::view::{
    TEXT, button, floating, heading, input, link, note, read, rows, write, write_short,
};
use crate::{NAME, tv};

/// Leaves the same space at the left edge of the window as the tabs do.
const WIDTH: f32 = 274.0;
const GAP: f32 = 6.0;

/// The name of the field for a TV's PIN, and how many digits that has.
const PIN: &str = "PIN on the TV";
const PIN_DIGITS: usize = 4;

/// The panel with the TVs, which the side window opens and closes.
#[derive(Default)]
pub struct Tvs {
    is_open: bool,
    /// Whether the viewer was told last that it is open.
    told: bool,
    /// The TV's question for a PIN that opened the panel last.
    asked: Option<PinRequest>,
}

impl Tvs {
    pub fn open(&mut self) {
        self.is_open = true;
    }

    pub fn close(&mut self) {
        self.is_open = false;
    }

    /// Whether a TV asks for a PIN that it did not ask for in the last frame.
    pub fn asks(&mut self, snapshot: &Snapshot) -> bool {
        let request = match &snapshot.tv {
            tv::State::On(status) => status.pairing,
            _ => None,
        };
        std::mem::replace(&mut self.asked, request) != request && request.is_some()
    }

    /// What the viewer has to do as the panel was opened or closed.
    pub fn news(&mut self) -> Option<Action> {
        let was_told = std::mem::replace(&mut self.told, self.is_open);
        (was_told != self.is_open).then_some(Action::LookForTvs(self.is_open))
    }

    /// Draws the button in `rect`, and the panel while it is open.
    pub fn show(
        &mut self,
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
            node.set_expanded(self.is_open);
            if let Some(playing) = playing {
                node.set_description(format!("Playing on {}", playing.tv.name));
            }
        });
        let ink = if playing.is_some() {
            palette.accent
        } else {
            palette.ink
        };
        let middle = Align2::CENTER_CENTER;
        write(ui, rect.center(), middle, theme::TV, Face::Icon, 19.0, ink);

        let was_open = self.is_open;
        Popup::from_response(&response)
            .open_bool(&mut self.is_open)
            .align(RectAlign::BOTTOM_END)
            .gap(GAP)
            .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
            .frame(floating(palette).corner_radius(14))
            .show(|ui| {
                ui.set_width(WIDTH);
                panel(ui, snapshot, &palette.on_floating(), actions);
            });
        if response.clicked() {
            self.is_open = !was_open;
        }
    }
}

/// One line of the panel.
enum Line<'a> {
    /// A TV, and how far it is if it is the one that plays.
    Tv(&'a Tv, Option<Stage>),
    Looking,
    Forget,
}

/// Shows the TVs, and above them what the user has to see: the TVs can be many, and scroll.
fn panel(ui: &mut Ui, snapshot: &Snapshot, palette: &Palette, actions: &mut Vec<Action>) {
    heading(ui, TVS, palette);
    let unforgotten = snapshot.tvs_unforgotten.as_ref();
    let unforgotten = unforgotten.map(|reason| format!("The TVs are still paired: {reason}."));
    let (lines, hint) = match &snapshot.tv {
        tv::State::Off => (vec![Line::Looking], None),
        tv::State::Failed(reason) => (vec![], Some(reason.clone())),
        tv::State::Waiting(reason) => (vec![], Some(format!("No TV can play yet: {reason}."))),
        tv::State::On(status) => (lines(status), hint(status, snapshot.tv_failure.as_ref())),
    };
    for text in unforgotten.into_iter().chain(hint) {
        note(ui, &text, palette);
        ui.add_space(8.0);
    }
    if let tv::State::On(status) = &snapshot.tv
        && let Some(request) = status.pairing
    {
        for row in rows(ui, 1, palette) {
            name(ui, row, PIN, palette);
            if let Some(pin) = pin(ui, row, request, palette) {
                actions.push(Action::EnterPin { request, pin });
            }
        }
        ui.add_space(8.0);
    }
    let room = ui.ctx().content_rect().bottom() - ui.cursor().top();
    egui::ScrollArea::vertical()
        .max_height(room - 40.0)
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
        .show(ui, |ui| {
            list(ui, lines, palette, actions);
            ui.add_space(8.0);
            for row in rows(ui, 1, palette) {
                const MUTE: &str = "Mute this computer";
                name(ui, row, MUTE, palette);
                let change = Action::Change(Setting::MuteOnTv(!snapshot.mute_on_tv));
                let id = Id::unique(MUTE);
                actions.extend(switch(
                    ui,
                    row,
                    id,
                    MUTE,
                    snapshot.mute_on_tv,
                    Some(change),
                    palette,
                ));
            }
            // One that came with the Moonlight app is not among those that were found, and has no test.
            if let Some(playing) = snapshot.tv.playing()
                && (playing.is_test || snapshot.tv.finds(&playing.tv))
            {
                sound_calibration::show(ui, playing, snapshot, palette, actions);
            }
        });
    ui.add_space(16.0);
}

fn list(ui: &mut Ui, lines: Vec<Line<'_>>, palette: &Palette, actions: &mut Vec<Action>) {
    let places = rows(ui, lines.len(), palette);
    for (line, row) in lines.into_iter().zip(places) {
        match line {
            Line::Tv(tv, stage) => {
                let (label, action) = match stage {
                    Some(Stage::Connecting) => ("Cancel", Action::StopTv),
                    Some(Stage::Streaming) => ("Stop", Action::StopTv),
                    None => ("Play", Action::PlayOnTv(tv.clone())),
                };
                name(ui, row, &tv.name, palette);
                let id = Id::unique(("tv", &tv.id, label));
                if offer(
                    ui,
                    row,
                    id,
                    label,
                    &format!("{label}, {}", tv.name),
                    palette,
                ) {
                    actions.push(action);
                }
            }
            Line::Looking => {
                name(ui, row, "Looking for TVs…", palette);
                read(ui, row, "looking for TVs", || "Looking for TVs");
            }
            Line::Forget => {
                name(ui, row, "Paired TVs", palette);
                let id = Id::unique("forget");
                if offer(ui, row, id, "Forget", "Forget paired TVs", palette) {
                    actions.push(Action::ForgetTvs);
                }
            }
        }
    }
}

fn name(ui: &Ui, row: Rect, name: &str, palette: &Palette) {
    let (at, align) = (row.left_center(), Align2::LEFT_CENTER);
    write_short(ui, at, align, name, row.width() * 0.7, palette.ink);
}

/// Draws a button at the right edge of `row`, which a screen reader calls `spoken`, and returns whether it
/// was clicked.
fn offer(ui: &Ui, row: Rect, id: Id, label: &str, spoken: &str, palette: &Palette) -> bool {
    let response = link(ui, row, id, label, palette);
    ui.ctx().accesskit_node_builder(id, |node| {
        node.set_role(egui::Role::Button);
        node.set_label(spoken);
    });
    response.clicked()
}

fn lines(status: &Status) -> Vec<Line<'_>> {
    let playing = status.playing.as_ref();
    // One that came with Moonlight, or has not answered the search for a while
    let other = playing.map(|playing| &playing.tv);
    let other = other.filter(|tv| status.found.iter().all(|found| found.id != tv.id));
    let tvs = status.found.iter().chain(other).map(|tv| {
        let playing = playing.filter(|playing| playing.tv.id == tv.id);
        Line::Tv(tv, playing.map(|playing| playing.stage))
    });
    let mut lines: Vec<_> = tvs.collect();
    if status.found.is_empty() && playing.is_none() {
        lines.push(Line::Looking);
    }
    lines.push(Line::Forget);
    lines
}

/// Says what the TV is doing, what went wrong, or what the user can do.
fn hint(status: &Status, failure: Option<&Failure>) -> Option<String> {
    if status.pairing.is_some() {
        return None;
    }
    if let Some(Playing {
        tv,
        stage,
        needs_h264,
        ..
    }) = &status.playing
    {
        let name = &tv.name;
        return match stage {
            Stage::Connecting if *needs_h264 => Some(format!(
                "{name} takes only H.264, so the stream begins anew."
            )),
            Stage::Connecting => Some(format!("Connecting to {name}…")),
            Stage::Streaming => None,
        };
    }
    if let Some(Failure { tv, reason }) = failure {
        return Some(format!("{tv} does not play: {reason}."));
    }
    Some(match &status.moonlight {
        Some(err) => format!("Play on a TV here. The Moonlight app cannot: {err}."),
        None => format!("Play on a TV here, or open the Moonlight app on one and choose {NAME}."),
    })
}

/// The digits the user has typed of a PIN, and the request they are for.
#[derive(Clone)]
struct Typed {
    request: PinRequest,
    digits: String,
}

/// Draws a field for the PIN of `request` at the right edge of `row`, which takes the keyboard as it
/// appears; returns the PIN once it is complete.
fn pin(ui: &mut Ui, row: Rect, request: PinRequest, palette: &Palette) -> Option<String> {
    let id = Id::unique("pin");
    // What was typed for another request is not this one's.
    let typed = ui.data(|data| data.get_temp::<Typed>(id));
    let typed = typed.filter(|typed| typed.request == request);
    let appeared = typed.is_none();
    let mut digits = typed.map(|typed| typed.digits).unwrap_or_default();
    let field = egui::TextEdit::singleline(&mut digits)
        .password(true)
        .id(id)
        .frame(egui::Frame::NONE)
        .font(egui::FontId::monospace(TEXT))
        .text_color(palette.ink)
        .align(egui::Align2::CENTER_CENTER);
    let rect = Align2::RIGHT_CENTER.anchor_size(row.right_center(), vec2(64.0, 26.0));
    let response = input(ui, rect, PIN, field, palette);
    if appeared {
        response.request_focus();
    }
    digits.retain(|character| character.is_ascii_digit());
    digits.truncate(PIN_DIGITS);
    if digits.len() == PIN_DIGITS {
        ui.data_mut(|data| data.remove::<Typed>(id));
        return Some(digits);
    }
    ui.data_mut(|data| data.insert_temp(id, Typed { request, digits }));
    None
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
        let mut snapshot =
            preview::with_tvs(&preview::snapshot(preview::State::Normal, Instant::now()));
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
