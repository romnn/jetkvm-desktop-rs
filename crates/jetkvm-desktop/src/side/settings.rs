//! The Settings tab: what is streamed and how it is shown.

use egui::{Align2, Color32, CornerRadius, Id, Rect, Sense, Ui, pos2, vec2};
use jetkvm_desktop_cast::{Failure, PinRequest, Playing, Stage, Status};
use jetkvm_desktop_client::display::GuestDisplay;
use jetkvm_desktop_client::guest::{Progress, VideoRate};
use jetkvm_desktop_video::Scaling;

use super::snapshot::{Action, Snapshot, Stream};
use super::theme::{self, Face, Palette, mix};
use super::view::{INSET, TEXT, list, menu, read, write, write_short};
use crate::NAME;
use crate::audio::controls::{Change, Control};
use crate::guest::{Delivery, LOW_VIDEO_RATE, Services, video_rate_name};
use crate::pairing::ChosenDisplay;
use crate::tv;
use crate::ways::{Preference, Way};

const CHOICE_MIN_WIDTH: f32 = 84.0;
/// The field for a TV's PIN, and how many digits that has.
const PIN: &str = "pin";
const PIN_DIGITS: usize = 4;

/// One line of a group: its name, and what stands at its right edge.
struct Row<'a> {
    name: &'a str,
    value: Value<'a>,
}

enum Value<'a> {
    Text(&'a str),
    Switch {
        id: Id,
        on: bool,
        /// A disabled switch has no action.
        action: Option<Action>,
    },
    Choice(Vec<Choice>),
    Button {
        /// No other button has it, wherever the list has moved this one meanwhile.
        id: Id,
        label: &'static str,
        action: Action,
    },
    /// Where the user enters the PIN the TV of this request shows.
    Pin(PinRequest),
}

/// One of several values on offer, and what picking it does.
struct Choice {
    name: String,
    current: bool,
    action: Action,
}

/// Says that the settings are not saved, if that is so.
pub fn unsaved(ui: &mut Ui, snapshot: &Snapshot, palette: &Palette) {
    if let Some(unsaved) = &snapshot.settings_unsaved {
        note(
            ui,
            &format!("Your changes are not saved in {unsaved}."),
            palette,
        );
        // The list scrolls up to here, and keeps the distance that it has from the tabs without this.
        ui.add_space(8.0);
    }
}

pub fn show(ui: &mut Ui, snapshot: &Snapshot, palette: &Palette, actions: &mut Vec<Action>) {
    let mut stream = vec![Row {
        name: "Video",
        value: Value::Text(match &snapshot.stream {
            Stream::Picture(picture) => &picture.format,
            Stream::Absent(_) => "–",
        }),
    }];
    stream.extend(displays(snapshot));
    stream.push(Row {
        name: "OS Services",
        value: Value::Text(match &snapshot.services {
            None => "–",
            Some(Services::Off) => "Off",
            Some(Services::AwaitingApproval { .. }) => "Waiting for approval",
            Some(Services::NotConnected) => "Not connected",
            Some(Services::Connected) => "Connected",
        }),
    });
    // The target's user compares it with the one OS Services shows there.
    if let Some(Services::AwaitingApproval { fingerprint }) = &snapshot.services {
        stream.push(Row {
            name: "Fingerprint",
            value: Value::Text(fingerprint),
        });
    }
    if snapshot.services != Some(Services::Off)
        && let Some(current) = &snapshot.video_rate
    {
        stream.push(Row {
            name: "Target video",
            value: video_rate(current),
        });
    }
    stream.extend(audio_switch("Audio", snapshot.audio.sound));
    stream.extend(audio_switch("Microphone", snapshot.audio.microphone));
    stream.push(Row {
        name: "Scaling",
        value: Value::Choice(
            Scaling::all()
                .iter()
                .map(|&scaling| Choice {
                    name: capitalized(scaling.name()),
                    current: scaling == snapshot.scaling,
                    action: Action::Scale(scaling),
                })
                .collect(),
        ),
    });
    let decoder = snapshot.decoder.map_or_else(|| "–".to_owned(), capitalized);
    stream.push(Row {
        name: "Decoder",
        value: Value::Text(&decoder),
    });
    group(ui, "Stream", stream, palette, actions);
    problems(ui, snapshot, palette);
    files(ui, snapshot, palette, actions);
    television(ui, snapshot, palette, actions);

    window(ui, snapshot, palette, actions);
    connection(ui, snapshot, palette, actions);
    ui.add_space(INSET);
}

fn window(ui: &mut Ui, snapshot: &Snapshot, palette: &Palette, actions: &mut Vec<Action>) {
    let on = snapshot.send_all_keys;
    let mut rows = vec![Row {
        name: "Send all keys",
        value: Value::Switch {
            id: Id::unique("send all keys"),
            on,
            action: Some(Action::SendAllKeys(!on)),
        },
    }];
    rows.extend(snapshot.on_top.map(|on| Row {
        name: "Always on top",
        value: Value::Switch {
            id: Id::unique("on top"),
            on,
            action: Some(Action::KeepOnTop(!on)),
        },
    }));
    #[cfg(target_os = "linux")]
    if snapshot.needs_lock {
        rows.push(Row {
            name: "Wayland",
            value: Value::Button {
                id: Id::unique("lock this computer"),
                label: "Lock This Computer",
                action: Action::LockScreen,
            },
        });
    }
    group(ui, "Window", rows, palette, actions);
    #[cfg(target_os = "linux")]
    if snapshot.needs_lock {
        note(
            ui,
            "To send desktop shortcuts, use Lock This Computer once, then unlock your screen.",
            palette,
        );
    }
}

/// Says what does not work.
fn problems(ui: &mut Ui, snapshot: &Snapshot, palette: &Palette) {
    let failed = snapshot.displays.iter().find(|display| display.failed);
    let failed = failed.map(|display| {
        let name = &display.name;
        format!("Cannot show {name}. See the OS Services log.")
    });
    let missing = snapshot
        .missing_display
        .as_ref()
        .map(|name| format!("{name} is disconnected."));
    let restriction = snapshot.audio.restriction();
    let notes = [
        failed.as_deref(),
        missing.as_deref(),
        snapshot.input_problem,
        snapshot.clipboard_problem,
        restriction.as_deref(),
        snapshot.audio.sound_note.as_deref(),
        snapshot.audio.microphone_note.as_deref(),
    ];
    for text in notes.into_iter().flatten() {
        note(ui, text, palette);
    }
}

fn audio_switch(name: &'static str, control: Control) -> Option<Row<'static>> {
    if control == Control::Missing {
        return None;
    }
    if control == Control::Stopping {
        return Some(Row {
            name,
            value: Value::Text("Turning off"),
        });
    }
    let on = matches!(control, Control::On(_));
    let change = control.change();
    // A press on an old microphone switch cannot carry over to another session or turn it back on.
    let id = match change {
        Some(Change::Record(id) | Change::Stop(id)) => Id::unique(("microphone", id, on)),
        _ => Id::unique(name),
    };
    let value = Value::Switch {
        id,
        on,
        action: change.map(Action::Audio),
    };
    Some(Row { name, value })
}

fn files(ui: &mut Ui, snapshot: &Snapshot, palette: &Palette, actions: &mut Vec<Action>) {
    let transfers = &snapshot.transfers;
    if transfers.is_empty() && snapshot.paste_offer.is_none() && snapshot.paste.is_none() {
        return;
    }
    let percent = |Progress { sent, size }| u128::from(sent) * 100 / u128::from(size.max(1));
    let states: Vec<_> = transfers
        .iter()
        .map(|transfer| match &transfer.outcome {
            None => format!("{}%", percent(transfer.progress)),
            Some(Delivery::Saved(_)) => "Sent".to_owned(),
            Some(Delivery::Failed(_)) => "Not sent".to_owned(),
            Some(Delivery::Unknown(_)) => "Unconfirmed".to_owned(),
        })
        .collect();
    let mut rows = Vec::new();
    let progress;
    if let Some(id) = snapshot.paste_offer {
        rows.push(Row {
            name: "Computer",
            value: Value::Button {
                id: Id::unique(("paste", id)),
                label: "Paste here",
                action: Action::Paste(id),
            },
        });
    }
    if let Some(paste) = &snapshot.paste
        && paste.outcome.is_none()
    {
        progress = format!("Receiving · {}%", percent(paste.progress));
        rows.push(Row {
            name: &progress,
            value: Value::Button {
                id: Id::unique(("stop paste", paste.id)),
                label: "Stop",
                action: Action::StopPaste(paste.id),
            },
        });
    }
    rows.extend(transfers.iter().zip(&states).map(|(transfer, state)| Row {
        name: &transfer.name,
        value: Value::Text(state),
    }));
    group(ui, "Files", rows, palette, actions);
    for transfer in snapshot.paste.iter().chain(transfers) {
        let name = &transfer.name;
        match &transfer.outcome {
            None => {}
            Some(Delivery::Saved(path)) => note(ui, &format!("{name}: saved to {path}"), palette),
            Some(Delivery::Failed(reason) | Delivery::Unknown(reason)) => {
                note(ui, &format!("{name}: {reason}"), palette);
            }
        }
    }
}

/// Shows the address, and where there are two ways to the target, which one the user wants and
/// how both are doing.
fn connection(ui: &mut Ui, snapshot: &Snapshot, palette: &Palette, actions: &mut Vec<Action>) {
    let mut rows = Vec::new();
    let mut problems = Vec::new();
    if let Some(ways) = &snapshot.ways {
        let choice = |name: &str, preference| Choice {
            name: name.into(),
            current: ways.preference == preference,
            action: Action::Prefer(preference),
        };
        rows.push(Row {
            name: "Preferred",
            value: Value::Choice(vec![
                choice("Direct", Preference::Automatic),
                choice("JetKVM", Preference::JetKvm),
            ]),
        });
        for (name, way, state) in [
            ("Direct", Way::Direct, &ways.direct),
            ("JetKVM", Way::JetKvm, &ways.jetkvm),
        ] {
            let value = if let Some(label) = state.remedy {
                Value::Button {
                    id: Id::unique(("reconnect", name)),
                    label,
                    action: Action::Reconnect(way),
                }
            } else {
                Value::Text(state.name)
            };
            rows.push(Row { name, value });
            problems.extend(state.problem.as_ref().map(|problem| (name, problem)));
        }
    }
    rows.push(Row {
        name: "Address",
        value: Value::Text(&snapshot.address),
    });
    group(ui, "Connection", rows, palette, actions);
    for (name, problem) in problems {
        note(ui, &format!("{name}: {problem}"), palette);
    }
}

/// Shows the switch for streaming to TVs, the TVs there are, and what one needs from the user.
fn television(ui: &mut Ui, snapshot: &Snapshot, palette: &Palette, actions: &mut Vec<Action>) {
    let mut rows = vec![Row {
        name: "Stream to a TV",
        value: Value::Switch {
            id: Id::unique("stream to tv"),
            on: snapshot.tv_on,
            action: Some(Action::StreamToTvs(!snapshot.tv_on)),
        },
    }];
    let hint = match &snapshot.tv {
        tv::State::Off => None,
        tv::State::Failed(reason) => Some(reason.clone()),
        tv::State::Waiting(reason) => Some(format!("No TV can play yet: {reason}.")),
        tv::State::On(status) => {
            rows.extend(tvs(status));
            hint(status)
        }
    };
    group(ui, "TV", rows, palette, actions);
    // Whatever the TVs do meanwhile, until forgetting them works.
    let unforgotten = snapshot.tvs_unforgotten.as_ref();
    let unforgotten = unforgotten.map(|reason| format!("The TVs are still paired: {reason}."));
    for text in unforgotten.into_iter().chain(hint) {
        note(ui, &text, palette);
    }
}

fn tvs(status: &Status) -> Vec<Row<'_>> {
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

/// The rates on offer for the target's video: the automatic one, the low one for slow paths,
/// and the current one where it is neither.
fn video_rate(current: &VideoRate) -> Value<'static> {
    let mut rates = vec![VideoRate::Automatic, LOW_VIDEO_RATE];
    if !rates.contains(current) {
        rates.push(current.clone());
    }
    Value::Choice(
        rates
            .into_iter()
            .map(|rate| Choice {
                name: capitalized(&video_rate_name(&rate)),
                current: rate == *current,
                action: Action::SetVideoRate(rate),
            })
            .collect(),
    )
}

/// The user can keep the only remaining display when the chosen one is missing.
fn displays(snapshot: &Snapshot) -> Option<Row<'static>> {
    let displays = &snapshot.displays;
    if displays.is_empty() || (displays.len() == 1 && snapshot.missing_display.is_none()) {
        return None;
    }
    let choices = displays.iter().map(|display| {
        let GuestDisplay {
            id,
            name,
            width,
            height,
            shown,
            ..
        } = display;
        Choice {
            name: format!("{name}, {width} × {height}"),
            current: *shown,
            action: Action::ShowDisplay(ChosenDisplay {
                id: id.clone(),
                name: name.clone(),
            }),
        }
    });
    Some(Row {
        name: "Display",
        value: Value::Choice(choices.collect()),
    })
}

fn capitalized(text: &str) -> String {
    let mut characters = text.chars();
    characters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(characters).collect()
    })
}

fn group(
    ui: &mut Ui,
    title: &str,
    rows: Vec<Row<'_>>,
    palette: &Palette,
    actions: &mut Vec<Action>,
) {
    let frames = list(ui, title, rows.len(), palette);
    for (index, (Row { name, value }, row)) in rows.into_iter().zip(frames).enumerate() {
        let label = write_short(
            ui,
            row.left_center(),
            Align2::LEFT_CENTER,
            name,
            row.width() * 0.7,
            if matches!(value, Value::Switch { action: None, .. }) {
                palette.quiet
            } else {
                palette.ink
            },
        );
        match value {
            Value::Text(text) => {
                read(ui, row, (title, index), || format!("{name}, {text}"));
                write(
                    ui,
                    row.right_center(),
                    Align2::RIGHT_CENTER,
                    text,
                    Face::Regular,
                    TEXT,
                    palette.quiet,
                );
            }
            Value::Switch { id, on, action } => {
                actions.extend(switch(ui, row, id, name, on, action, palette));
            }
            Value::Choice(choices) => {
                choose(ui, row, name, label.right(), choices, palette, actions);
            }
            Value::Button { id, label, action } => {
                let response = button(ui, row, id, label, palette);
                ui.ctx().accesskit_node_builder(id, |node| {
                    node.set_role(egui::Role::Button);
                    node.set_label(match action {
                        Action::Paste(_) => label.to_owned(),
                        Action::StopPaste(_) => "Stop receiving files".to_owned(),
                        Action::PlayOnTv(_) => format!("Play on {name}"),
                        Action::StopTv => format!("{label} streaming to {name}"),
                        Action::ForgetTvs => "Forget paired TVs".to_owned(),
                        _ => format!("{name}, {label}"),
                    });
                });
                if response.clicked() {
                    actions.push(action);
                }
            }
            Value::Pin(request) => {
                if let Some(pin) = pin(ui, row, request, palette) {
                    actions.push(Action::EnterPin { request, pin });
                }
            }
        }
    }
}

/// Draws `label` at the right edge of `row`.
fn button(ui: &Ui, row: Rect, id: Id, label: &str, palette: &Palette) -> egui::Response {
    let response = ui.interact(row, id, Sense::click());
    // Its color tells it from the plain text of other rows.
    let ink = if response.hovered() {
        palette.ink
    } else {
        palette.accent
    };
    let (at, align) = (row.right_center(), Align2::RIGHT_CENTER);
    write(ui, at, align, label, Face::Regular, TEXT, ink);
    response
}

/// The digits the user has typed of a PIN, and the request they are for.
#[derive(Clone)]
struct Typed {
    request: PinRequest,
    digits: String,
}

/// Draws a field for the PIN of `request` at the right edge of `row`, which takes the keyboard
/// as it appears; returns the PIN once it is complete.
fn pin(ui: &mut Ui, row: Rect, request: PinRequest, palette: &Palette) -> Option<String> {
    let id = Id::unique(PIN);
    // What was typed for another request is not this one's.
    let typed = ui.data(|data| data.get_temp::<Typed>(id));
    let typed = typed.filter(|typed| typed.request == request);
    let appeared = typed.is_none();
    let mut digits = typed.map(|typed| typed.digits).unwrap_or_default();
    let rect = Align2::RIGHT_CENTER.anchor_size(row.right_center(), vec2(64.0, 26.0));
    ui.painter().rect_filled(
        rect,
        CornerRadius::same(6),
        mix(palette.raised, palette.ink, 0.08),
    );
    let field = egui::TextEdit::singleline(&mut digits)
        .password(true)
        .id(id)
        .frame(egui::Frame::NONE)
        .font(egui::FontId::monospace(TEXT))
        .text_color(palette.ink)
        .align(egui::Align2::CENTER_CENTER);
    // A part of its own, as the rows lie where the layout has already been.
    let inside = egui::UiBuilder::new().max_rect(rect.shrink2(vec2(6.0, 4.0)));
    let response = ui.new_child(inside).add(field);
    ui.ctx()
        .accesskit_node_builder(id, |node| node.set_label("PIN on the TV"));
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

fn switch(
    ui: &Ui,
    row: Rect,
    id: Id,
    name: &str,
    on: bool,
    action: Option<Action>,
    palette: &Palette,
) -> Option<Action> {
    let size = vec2(34.0, 20.0);
    let rect = Align2::RIGHT_CENTER.anchor_size(row.right_center(), size);
    let enabled = action.is_some();
    let (sense, slide, knob_color) = if enabled {
        (
            Sense::click(),
            ui.ctx().animate_bool_with_time(id, on, 0.15),
            Color32::WHITE,
        )
    } else {
        (Sense::hover(), 0.0, palette.idle)
    };
    let response = ui.interact(rect.expand(4.0), id, sense);
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Switch, enabled, on, name));
    let off = mix(palette.raised, palette.ink, 0.18);
    ui.painter().rect_filled(
        rect,
        CornerRadius::same(10),
        mix(off, palette.accent, slide),
    );
    let knob = egui::lerp(rect.left() + 10.0..=rect.right() - 10.0, slide);
    ui.painter()
        .circle_filled(pos2(knob, rect.center().y), 8.0, knob_color);
    action.filter(|_| response.clicked())
}

/// Draws the current choice at the right edge of `row`, which opens the others.
fn choose(
    ui: &Ui,
    row: Rect,
    name: &str,
    label_end: f32,
    choices: Vec<Choice>,
    palette: &Palette,
    actions: &mut Vec<Action>,
) {
    let response = ui.interact(row, Id::unique(("choice", name)), Sense::click());
    let current = choices.iter().find(|choice| choice.current);
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_role(egui::Role::ComboBox);
        node.set_label(name);
        if let Some(current) = current {
            node.set_value(current.name.as_str());
        }
    });
    let ink = if response.hovered() {
        palette.ink
    } else {
        palette.quiet
    };
    let icon = write(
        ui,
        row.right_center(),
        Align2::RIGHT_CENTER,
        theme::CHOICES,
        Face::Icon,
        TEXT,
        ink,
    );
    if let Some(current) = current {
        let text = match &current.action {
            Action::ShowDisplay(display) => &display.name,
            _ => &current.name,
        };
        let right = icon.left() - 4.0;
        write_short(
            ui,
            pos2(right, row.center().y),
            Align2::RIGHT_CENTER,
            text,
            right - label_end - 8.0,
            ink,
        );
    }
    menu(&response, egui::RectAlign::BOTTOM_END, palette, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        for choice in choices {
            let (face, ink) = if choice.current {
                (Face::Medium, palette.accent)
            } else {
                (Face::Regular, palette.ink)
            };
            let job = egui::text::LayoutJob::single_section(choice.name, face.format(TEXT, ink));
            let galley = ui.painter().layout_job(job);
            let size = vec2(galley.size().x.max(CHOICE_MIN_WIDTH) + 20.0, 28.0);
            let (row, response) = ui.allocate_at_least(size, Sense::click());
            ui.ctx().accesskit_node_builder(response.id, |node| {
                node.set_role(egui::Role::MenuItemRadio);
                node.set_label(galley.text());
                node.set_toggled(choice.current.into());
            });
            if response.hovered() {
                ui.painter()
                    .rect_filled(row, CornerRadius::same(6), palette.on_floating().raised);
            }
            let left = row.left_center() + vec2(10.0, -galley.size().y / 2.0);
            ui.painter().galley(left, galley, ink);
            // The display that is shown can stand in for the one that the user chose before.
            let counts = !choice.current || matches!(choice.action, Action::ShowDisplay(_));
            if response.clicked() {
                ui.close();
                if counts {
                    actions.push(choice.action);
                }
            }
        }
    });
}

fn note(ui: &mut Ui, text: &str, palette: &Palette) {
    egui::Frame::new()
        .inner_margin(egui::Margin {
            left: 30,
            right: 30,
            top: 8,
            bottom: 0,
        })
        .show(ui, |ui| {
            let job = egui::text::LayoutJob::single_section(
                text.to_owned(),
                Face::Regular.format(12.0, palette.quiet),
            );
            ui.add(egui::Label::new(job).selectable(false).wrap());
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::side::preview;
    use googletest::prelude::*;
    use std::time::Instant;

    /// Draws the tab while a TV waits for the PIN of its request of this `number` and the user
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
            show(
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
