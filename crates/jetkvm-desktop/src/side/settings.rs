//! The Settings tab: what is streamed and how it is shown.

use egui::{Align2, Color32, CornerRadius, Id, Rect, Response, Sense, Ui, pos2, vec2};
use jetkvm_desktop_cast::{Failure, PinRequest, Playing, Stage, Status};
use jetkvm_desktop_client::guest::VideoRate;
use jetkvm_desktop_video::Scaling;

use super::snapshot::{Action, Remedy, Snapshot, Stream};
use super::theme::{self, Face, Palette, mix};
use super::view::{INSET, TEXT, floating, list, write, write_short};
use crate::NAME;
use crate::audio::AudioStatus;
use crate::audio::microphone::{Light, Switch};
use crate::guest::{LOW_VIDEO_RATE, Services, video_rate_name};
use crate::tv;
use crate::ways::{Preference, Way};

const CHOICE_MIN_WIDTH: f32 = 84.0;
const FIELD_HEIGHT: f32 = 26.0;
/// The field for a TV's PIN, and how many digits that has.
const PIN: &str = "pin";
const PIN_DIGITS: usize = 4;
/// The field for the JetKVM's password.
const PASSWORD: &str = "password";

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
        /// Flips it.
        action: Action,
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
    /// Where the user enters the JetKVM's password.
    Password,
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
    let mut stream = vec![
        Row {
            name: "Video",
            value: Value::Text(match &snapshot.stream {
                Stream::Picture(picture) => &picture.format,
                Stream::Absent(_) => "–",
            }),
        },
        Row {
            name: "OS Services",
            value: Value::Text(match &snapshot.services {
                None => "–",
                Some(Services::Off) => "Off",
                Some(Services::AwaitingApproval { .. }) => "Waiting for approval",
                Some(Services::NotConnected) => "Not connected",
                Some(Services::Connected) => "Connected",
            }),
        },
    ];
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
    let audio_problem = snapshot.audio.as_ref().and_then(AudioStatus::problem);
    if snapshot.audio.is_some() {
        stream.push(Row {
            name: "Audio",
            value: Value::Switch {
                id: Id::unique("audio"),
                on: !snapshot.muted,
                action: Action::SetMuted(!snapshot.muted),
            },
        });
    }
    stream.extend(microphone(snapshot));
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
    let microphone = snapshot.microphone.note.as_deref();
    let notes = [
        snapshot.clipboard_problem,
        audio_problem.as_deref(),
        microphone,
    ];
    for text in notes.into_iter().flatten() {
        note(ui, text, palette);
    }
    television(ui, snapshot, palette, actions);

    if let Some(on) = snapshot.on_top {
        let row = Row {
            name: "Always on top",
            value: Value::Switch {
                id: Id::unique("on top"),
                on,
                action: Action::KeepOnTop(!on),
            },
        };
        group(ui, "Window", vec![row], palette, actions);
    }
    connection(ui, snapshot, palette, actions);
    ui.add_space(INSET);
}

/// The switch of the microphone, or why there is nothing to switch.
/// None where the target cannot hear one.
fn microphone(snapshot: &Snapshot) -> Option<Row<'static>> {
    let value = match (snapshot.microphone.switch, snapshot.microphone.light) {
        (Switch::Missing, _) => return None,
        (Switch::Blocked, _) => Value::Text("Off in the JetKVM"),
        (Switch::Offered(_), Light::Stopping) => Value::Text("Turning off"),
        (Switch::Offered(microphone), light) => Value::Switch {
            // A press that began on the switch of another session, or while this one would have done the
            // opposite, is no click on it.
            id: Id::unique(("microphone", microphone, light == Light::On)),
            on: light == Light::On,
            action: if light == Light::On {
                Action::TurnMicrophoneOff
            } else {
                Action::TurnMicrophoneOn(microphone)
            },
        },
    };
    Some(Row {
        name: "Microphone",
        value,
    })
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
            let value = match state.remedy {
                Some(Remedy::Reconnect) => Value::Button {
                    id: Id::unique(("reconnect", name)),
                    label: "Reconnect",
                    action: Action::Reconnect(way),
                },
                Some(Remedy::LogIn) => Value::Password,
                None => Value::Text(state.name),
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
            action: Action::StreamToTvs(!snapshot.tv_on),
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
    for (Row { name, value }, row) in rows.into_iter().zip(frames) {
        write_short(ui, row.left_center(), name, row.width() * 0.7, palette.ink);
        match value {
            Value::Text(text) => {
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
                if switch(ui, row, id, on, palette) {
                    actions.push(action);
                }
            }
            Value::Choice(choices) => choose(ui, row, name, choices, palette, actions),
            Value::Button { id, label, action } => {
                if button(ui, row, id, label, palette) {
                    actions.push(action);
                }
            }
            Value::Pin(request) => {
                if let Some(pin) = pin(ui, row, request, palette) {
                    actions.push(Action::EnterPin { request, pin });
                }
            }
            Value::Password => actions.extend(password(ui, row, palette).map(Action::LogIn)),
        }
    }
}

/// Draws `label` at the right edge of `row`; returns whether the user clicked it.
fn button(ui: &Ui, row: Rect, id: Id, label: &str, palette: &Palette) -> bool {
    let response = ui.interact(row, id, Sense::click());
    // Its color tells it from the plain text of other rows.
    let ink = if response.hovered() {
        palette.ink
    } else {
        palette.accent
    };
    let (at, align) = (row.right_center(), Align2::RIGHT_CENTER);
    write(ui, at, align, label, Face::Regular, TEXT, ink);
    response.clicked()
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
    let rect = Align2::RIGHT_CENTER.anchor_size(row.right_center(), vec2(64.0, FIELD_HEIGHT));
    let edit = egui::TextEdit::singleline(&mut digits)
        .id(id)
        .font(egui::FontId::monospace(TEXT))
        .align(egui::Align2::CENTER_CENTER);
    let response = field(ui, rect, edit, palette);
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

/// Draws at the right edge of `row` a button that opens a field for the JetKVM's password there;
/// returns the password once the user entered it.
fn password(ui: &mut Ui, row: Rect, palette: &Palette) -> Option<String> {
    let id = Id::unique(PASSWORD);
    let typed = ui.data(|data| data.get_temp::<String>(id));
    let opened = typed.is_none() && button(ui, row, id.with("open"), "Enter password", palette);
    let mut typed = typed.or_else(|| opened.then(String::new))?;

    let (left, log_in) = row.split_left_right_at_x(row.right() - 48.0);
    let (left, cancel) = left.split_left_right_at_x(left.right() - 54.0);
    let rect = Align2::RIGHT_CENTER.anchor_size(left.right_center(), vec2(96.0, FIELD_HEIGHT));
    let edit = egui::TextEdit::singleline(&mut typed)
        .id(id)
        .password(true)
        .hint_text("Password");
    let response = field(ui, rect, edit, palette);
    let left_with = |key| response.lost_focus() && ui.input(|input| input.key_pressed(key));
    let cancelled =
        button(ui, cancel, id.with("cancel"), "Cancel", palette) || left_with(egui::Key::Escape);
    let entered =
        button(ui, log_in, id.with("log in"), "Log in", palette) || left_with(egui::Key::Enter);
    if cancelled || (entered && !typed.is_empty()) {
        ui.data_mut(|data| {
            data.remove::<String>(id);
            // The field's undo history holds what was typed, in plain text.
            data.remove::<egui::text_edit::TextEditState>(id);
        });
        return entered.then_some(typed);
    }
    // The second click of a double click on the button lands on the one that logs in.
    if opened || entered {
        response.request_focus();
    }
    ui.data_mut(|data| data.insert_temp(id, typed));
    None
}

/// Draws `edit` as a field in `rect`.
fn field(ui: &mut Ui, rect: Rect, edit: egui::TextEdit<'_>, palette: &Palette) -> Response {
    ui.painter().rect_filled(
        rect,
        CornerRadius::same(6),
        mix(palette.raised, palette.ink, 0.08),
    );
    let edit = edit.frame(egui::Frame::NONE).text_color(palette.ink);
    // A part of its own, as the rows lie where the layout has already been.
    let inside = egui::UiBuilder::new().max_rect(rect.shrink2(vec2(6.0, 4.0)));
    ui.new_child(inside).add(edit)
}

/// Draws a switch at the right edge of `row`; returns whether the user flipped it.
fn switch(ui: &Ui, row: Rect, id: Id, on: bool, palette: &Palette) -> bool {
    let size = vec2(34.0, 20.0);
    let rect = Align2::RIGHT_CENTER.anchor_size(row.right_center(), size);
    let response = ui.interact(rect.expand(4.0), id, Sense::click());
    let slide = ui.ctx().animate_bool_with_time(id, on, 0.15);
    let off = mix(palette.raised, palette.ink, 0.18);
    ui.painter().rect_filled(
        rect,
        CornerRadius::same(10),
        mix(off, palette.accent, slide),
    );
    let knob = egui::lerp(rect.left() + 10.0..=rect.right() - 10.0, slide);
    ui.painter()
        .circle_filled(pos2(knob, rect.center().y), 8.0, Color32::WHITE);
    response.clicked()
}

/// Draws the current choice at the right edge of `row`, which opens the others.
fn choose(
    ui: &Ui,
    row: Rect,
    name: &str,
    choices: Vec<Choice>,
    palette: &Palette,
    actions: &mut Vec<Action>,
) {
    let response = ui.interact(row, Id::unique(("choice", name)), Sense::click());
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
    if let Some(current) = choices.iter().find(|choice| choice.current) {
        write(
            ui,
            pos2(icon.left() - 4.0, row.center().y),
            Align2::RIGHT_CENTER,
            &current.name,
            Face::Regular,
            TEXT,
            ink,
        );
    }
    egui::Popup::menu(&response)
        .align(egui::RectAlign::BOTTOM_END)
        .frame(floating(palette).corner_radius(10).inner_margin(5))
        .show(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for choice in choices {
                let (face, ink) = if choice.current {
                    (Face::Medium, palette.accent)
                } else {
                    (Face::Regular, palette.ink)
                };
                let job =
                    egui::text::LayoutJob::single_section(choice.name, face.format(TEXT, ink));
                let galley = ui.painter().layout_job(job);
                let size = vec2(galley.size().x.max(CHOICE_MIN_WIDTH) + 20.0, 28.0);
                let (row, response) = ui.allocate_at_least(size, Sense::click());
                if response.hovered() {
                    ui.painter().rect_filled(
                        row,
                        CornerRadius::same(6),
                        palette.on_floating().raised,
                    );
                }
                let left = row.left_center() + vec2(10.0, -galley.size().y / 2.0);
                ui.painter().galley(left, galley, ink);
                if response.clicked() && !choice.current {
                    actions.push(choice.action);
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
        let events = vec![egui::Event::Text(text.to_owned())];
        let actions = drawn(context, &snapshot, events);
        let pins = actions.into_iter().filter_map(|action| match action {
            Action::EnterPin { pin, .. } => Some(pin),
            _ => None,
        });
        pins.collect()
    }

    /// Draws the tab as `events` happen; returns what they did.
    fn drawn(
        context: &egui::Context,
        snapshot: &Snapshot,
        events: Vec<egui::Event>,
    ) -> Vec<Action> {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(312.0, 790.0))),
            events,
            ..egui::RawInput::default()
        };
        let mut actions = Vec::new();
        let mut output = context.run_ui(input, |ui| {
            show(ui, snapshot, &Palette::of(egui::Theme::Light), &mut actions);
        });
        output.textures_delta.clear();
        actions
    }

    fn context() -> egui::Context {
        let context = egui::Context::default();
        context.set_fonts(theme::fonts());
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

    /// The password of a JetKVM that stands by is typed where its button was.
    /// It goes out with Enter or Log in, and Escape and Cancel leave none of it behind.
    #[gtest]
    fn a_password_is_entered_or_cancelled() {
        use egui::{Event, Key, Modifiers, PointerButton};
        let snapshot = preview::locked(None);
        let id = Id::unique(PASSWORD);
        let press = |key| Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        for (key, button, password) in [
            (Key::Enter, "log in", Some("s3cret")),
            (Key::Escape, "cancel", None),
        ] {
            for by_key in [true, false] {
                let context = context();
                let passwords = |events: Vec<Vec<Event>>| -> Vec<String> {
                    let events = events.into_iter();
                    let actions = events.flat_map(|events| drawn(&context, &snapshot, events));
                    let passwords = actions.filter_map(|action| match action {
                        Action::LogIn(password) => Some(password),
                        _ => None,
                    });
                    passwords.collect()
                };
                let click = |name: &str| {
                    let Some(response) = context.read_response(id.with(name)) else {
                        panic!("nothing to click for {name}");
                    };
                    let pos = response.rect.right_center() - vec2(4.0, 0.0);
                    let button = |pressed| Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    };
                    vec![
                        vec![Event::PointerMoved(pos), button(true)],
                        vec![button(false)],
                    ]
                };
                assert_that!(passwords(vec![Vec::new()]), is_empty());

                // The second click of a double click lands beside the field, which stays ready.
                let twice = [click("open"), click("open")].concat();
                expect_that!(passwords(twice), is_empty());
                expect_that!(
                    passwords(vec![vec![Event::Text("s3cret".into())]]),
                    is_empty()
                );

                let end = if by_key {
                    vec![vec![press(key)]]
                } else {
                    click(button)
                };
                let expected: Vec<_> = password.map(str::to_owned).into_iter().collect();
                expect_that!(passwords(end), eq(&expected), "{key:?} {by_key}");

                // The button is back, and the next field is empty.
                assert_that!(passwords(vec![Vec::new()]), is_empty());
                let again = [click("open"), vec![vec![press(Key::Enter)]]].concat();
                expect_that!(passwords(again), is_empty());
            }
        }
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
