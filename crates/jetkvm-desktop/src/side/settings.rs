//! The Settings tab: what is streamed and how it is shown.

use egui::{Align2, Color32, CornerRadius, Id, Rect, Sense, Ui, Vec2, pos2, vec2};
use jetkvm_desktop_cast::{Failure, PinRequest, Playing, Stage, Status};
use jetkvm_desktop_client::address::DeviceAddress;
use jetkvm_desktop_client::display::{self, GuestDisplay};
use jetkvm_desktop_client::guest::Progress;
use jetkvm_desktop_client::system_state::Broker;
use jetkvm_desktop_client::video::{Bitrate, Rates, Resolution};
use jetkvm_desktop_video::Scaling;
use strum::VariantArray as _;

use super::snapshot::{Action, Setting, Snapshot, Stream};
use super::theme::{self, Face, Palette, mix};
use super::view::{INSET, TEXT, list, menu, read, write, write_short};
use crate::audio::controls::{Change, Control};
use crate::guest::{Delivery, Services, video_rate_name};
use crate::pairing::ChosenDisplay;
use crate::tv;
use crate::ways::{Preference, Way};
use crate::{NAME, VERSION};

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
    Field(Field, &'a str),
    Switch {
        id: Id,
        on: bool,
        /// A disabled switch has no action.
        action: Option<Action>,
    },
    Choice(Vec<Choice>),
    /// A choice whose current value does not show yet.
    PendingChoice(Vec<Choice>),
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
    /// A disabled choice has no action.
    action: Option<Action>,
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
                    action: Some(Action::Change(Setting::Scaling(scaling))),
                })
                .collect(),
        ),
    });
    let decoder = snapshot.decoder.map_or_else(|| "–".to_owned(), capitalized);
    stream.push(Row {
        name: "Decoder",
        value: Value::Text(&decoder),
    });
    if let Some(on) = snapshot.software_decoding {
        stream.push(toggle("Software decoding", on, Setting::SoftwareDecoding));
    }
    group(ui, "Stream", stream, palette, actions);
    if snapshot.software_decoding.is_some() {
        note(
            ui,
            "Software decoding applies the next time you open the viewer.",
            palette,
        );
    }
    problems(ui, snapshot, palette);
    let shortcuts: Vec<_> = snapshot
        .shortcuts
        .presses()
        .map(|press| Row {
            name: press.name,
            value: Value::Button {
                id: Id::unique(press),
                label: "Send",
                action: Action::Press(press),
            },
        })
        .collect();
    if !shortcuts.is_empty() {
        group(ui, "Keyboard", shortcuts, palette, actions);
    }
    video(ui, snapshot, palette, actions);
    files(ui, snapshot, palette, actions);
    television(ui, snapshot, palette, actions);

    window(ui, snapshot, palette, actions);
    connection(ui, snapshot, palette, actions);
    let versions = [
        ("Viewer", VERSION),
        (
            "OS Services",
            snapshot.services_version.as_deref().unwrap_or("–"),
        ),
    ];
    let versions = versions.map(|(name, version)| Row {
        name,
        value: Value::Text(version),
    });
    group(ui, "Versions", versions.into(), palette, actions);
    ui.add_space(INSET);
}

fn window(ui: &mut Ui, snapshot: &Snapshot, palette: &Palette, actions: &mut Vec<Action>) {
    let mut rows = vec![
        Row {
            name: "Full screen bars",
            value: Value::Choice(
                crate::bars::Theme::VARIANTS
                    .iter()
                    .map(|&theme| Choice {
                        name: <&str>::from(theme).to_owned(),
                        current: theme == snapshot.full_screen_bars,
                        action: Some(Action::Change(Setting::FullScreenBars(theme))),
                    })
                    .collect(),
            ),
        },
        toggle(
            "Open at launch",
            snapshot.open_at_launch,
            Setting::OpenAtLaunch,
        ),
        toggle(
            "Send all keys",
            snapshot.send_all_keys,
            Setting::SendAllKeys,
        ),
    ];
    if let Some(on) = snapshot.hold_mouse {
        rows.push(Row {
            name: "Hold the mouse",
            value: Value::Switch {
                id: Id::unique("Hold the mouse"),
                on,
                action: Some(Action::HoldMouse(!on)),
            },
        });
    }
    #[cfg(target_os = "macos")]
    rows.push(toggle(
        "Menu bar icon",
        snapshot.menu_bar_icon,
        Setting::MenuBarIcon,
    ));
    if let Some(on) = snapshot.on_top {
        rows.push(toggle("Always on top", on, Setting::AlwaysOnTop));
    }
    group(ui, "Window", rows, palette, actions);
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

fn toggle(name: &'static str, on: bool, setting: fn(bool) -> Setting) -> Row<'static> {
    Row {
        name,
        value: Value::Switch {
            id: Id::unique(name),
            on,
            action: Some(Action::Change(setting(!on))),
        },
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
    let change = control.change();
    // A press on an old microphone switch cannot carry over to another session or turn it back on.
    let id = match change {
        Some(Change::Record(_) | Change::Stop(_)) => Id::unique((name, change)),
        _ => Id::unique(name),
    };
    let value = Value::Switch {
        id,
        on: control.is_on(),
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
            action: Some(Action::Prefer(preference)),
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
        value: match &snapshot.saved_address {
            Some(address) => Value::Field(Field::Address, address),
            None => Value::Text(&snapshot.address),
        },
    });
    if let Some(broker) = &snapshot.mqtt_broker {
        rows.push(Row {
            name: "MQTT broker",
            value: Value::Field(Field::Broker, broker),
        });
    }
    group(ui, "Connection", rows, palette, actions);
    if snapshot.saved_address.is_some() || snapshot.mqtt_broker.is_some() {
        note(ui, "Press Enter to save for the next launch.", palette);
    }
    if snapshot.uses_password_file {
        note(
            ui,
            "The viewer will send the saved password to the new address.",
            palette,
        );
    }
    for (name, problem) in problems {
        note(ui, &format!("{name}: {problem}"), palette);
    }
}

/// Shows the switch for streaming to TVs, the TVs there are, and what one needs from the user.
fn television(ui: &mut Ui, snapshot: &Snapshot, palette: &Palette, actions: &mut Vec<Action>) {
    let mut rows = vec![toggle("Stream to a TV", snapshot.tv_on, Setting::Tv)];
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

fn video(ui: &mut Ui, snapshot: &Snapshot, palette: &Palette, actions: &mut Vec<Action>) {
    let video = snapshot.video;
    let unset = |way| {
        if video.inherited.is_some() {
            "Use global setting"
        } else {
            match way {
                Way::Direct => "Automatic",
                Way::JetKvm => "Use device setting",
            }
        }
    };
    if snapshot.has_direct_video {
        let (resolution, reason) = resolution_row(snapshot, unset(Way::Direct));
        let mut rows = vec![resolution];
        rows.extend(rate_rows(snapshot, Way::Direct, unset(Way::Direct)));
        group(ui, "Direct connection", rows, palette, actions);
        if let Some(reason) = reason {
            note(ui, &reason, palette);
        }
    }
    if snapshot.has_jetkvm {
        let mut rows = Vec::from(rate_rows(snapshot, Way::JetKvm, unset(Way::JetKvm)));
        let reported = snapshot.video_rate.as_ref().map(video_rate_name);
        if let Some(rate) = &reported {
            rows.push(Row {
                name: "Device setting",
                value: Value::Text(rate),
            });
        }
        group(ui, "JetKVM", rows, palette, actions);
        note(
            ui,
            "A JetKVM shows the picture at the size the computer sends.",
            palette,
        );
    }
}

/// Returns the row, and why some of its choices are disabled, if they are.
fn resolution_row(snapshot: &Snapshot, unset: &str) -> (Row<'static>, Option<String>) {
    let sizes = [(3840, 2160), (2560, 1440), (1920, 1080)]
        .map(|(width, height)| Resolution { width, height });
    let name = |size: Resolution| match (size.width, size.height) {
        (3840, 2160) => "4K".into(),
        (2560, 1440) => "1440p".into(),
        (1920, 1080) => "1080p".into(),
        _ => size.to_string(),
    };
    let display = display::shown_size(&snapshot.displays);
    // A smaller one of them already gives the same picture.
    let is_useless = |wanted: Resolution| {
        let is_same = |smaller: &Resolution| {
            display.is_some_and(|display| display.within(*smaller) == display.within(wanted))
        };
        let place = sizes.iter().position(|&size| size == wanted);
        place.is_some_and(|place| sizes.iter().skip(place + 1).any(is_same))
    };
    let video = snapshot.video;
    let mut row = video_choice(
        "Resolution",
        unset,
        (
            video.chosen.resolution,
            video.inherited.and_then(|base| base.resolution),
        ),
        &sizes,
        name,
        |value| (!value.is_some_and(is_useless)).then_some(Setting::DirectResolution(value)),
    );
    row.value = match row.value {
        Value::Choice(choices) if snapshot.resolution_pending => Value::PendingChoice(choices),
        value => value,
    };
    let reason = display
        .filter(|_| sizes.into_iter().any(is_useless))
        .map(|display| {
            format!(
                "The other computer's display is {}, so a higher resolution looks the same.",
                name(display)
            )
        });
    (row, reason)
}

fn rate_rows(snapshot: &Snapshot, way: Way, unset: &str) -> [Row<'static>; 2] {
    let Rates {
        frame_rate,
        bitrate,
    } = *snapshot.video.chosen.rates.of(way);
    let inherited = snapshot.video.inherited.unwrap_or_default();
    let base = inherited.rates.of(way);
    let (rates, bits): (&[u32], &[u32]) = match way {
        Way::Direct => (&[120, 60, 30], &[100_000, 50_000, 20_000, 5_000]),
        Way::JetKvm => (&[0, 60, 30, 15], &[0, 10_000, 5_000, 2_500, 1_000]),
    };
    let bits: Vec<_> = bits.iter().copied().map(Bitrate::from_kbps).collect();
    [
        video_choice(
            "Frame rate",
            unset,
            (frame_rate, base.frame_rate),
            rates,
            |rate| match rate {
                0 => "Automatic".into(),
                _ => format!("{rate} fps"),
            },
            |value| Some(Setting::VideoFrameRate(way, value)),
        ),
        video_choice(
            "Bitrate",
            unset,
            (bitrate, base.bitrate),
            &bits,
            |rate| match rate.kbps() {
                0 => "Automatic".into(),
                _ => format!("{} Mbit/s", rate.mbps()),
            },
            |value| Some(Setting::VideoBitrate(way, value)),
        ),
    ]
}

fn video_choice<T: Copy + PartialEq>(
    name: &'static str,
    unset: &str,
    (current, inherited): (Option<T>, Option<T>),
    presets: &[T],
    label: impl Fn(T) -> String,
    setting: impl Fn(Option<T>) -> Option<Setting>,
) -> Row<'static> {
    let mut values = vec![None];
    values.extend(presets.iter().copied().map(Some));
    for extra in [inherited, current].into_iter().flatten() {
        if !values.contains(&Some(extra)) {
            values.push(Some(extra));
        }
    }
    let choices = values.into_iter().map(|value| Choice {
        name: value.map_or_else(|| unset.into(), &label),
        current: value == current,
        action: setting(value).map(Action::Change),
    });
    Row {
        name,
        value: Value::Choice(choices.collect()),
    }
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
            action: Some(Action::ShowDisplay(ChosenDisplay {
                id: id.clone(),
                name: name.clone(),
            })),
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
        let pending = matches!(value, Value::PendingChoice(_));
        match value {
            Value::Text(text) => {
                read(ui, row, (title, index), || format!("{name}, {text}"));
                write_short(
                    ui,
                    row.right_center(),
                    Align2::RIGHT_CENTER,
                    text,
                    row.right() - label.right() - 8.0,
                    palette.quiet,
                );
            }
            Value::Field(field, current) => {
                let mut rect = row;
                rect.min.x = label.right() + 12.0;
                match field.edit(ui, rect, name, current, palette) {
                    Ok(Some(setting)) => actions.push(Action::Change(setting)),
                    Ok(None) => {}
                    Err(reason) => note(ui, reason, palette),
                }
            }
            Value::Switch { id, on, action } => {
                actions.extend(switch(ui, row, id, name, on, action, palette));
            }
            Value::Choice(choices) | Value::PendingChoice(choices) => {
                choose(
                    ui,
                    row,
                    (title, name),
                    label.right(),
                    (choices, pending),
                    palette,
                    actions,
                );
            }
            Value::Button { id, label, action } => {
                let response = button(ui, row, id, label, palette);
                ui.ctx().accesskit_node_builder(id, |node| {
                    node.set_role(egui::Role::Button);
                    node.set_label(match action {
                        Action::Press(_) => format!("Send {name}"),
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
                if let Some(pin) = pin(ui, row, name, request, palette) {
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

#[derive(Debug, Clone, Copy, Hash)]
enum Field {
    Address,
    Broker,
}

#[derive(Clone, Default)]
struct Draft {
    text: String,
    problem: Option<&'static str>,
}

impl Field {
    fn parse(self, text: &str) -> Result<Setting, &'static str> {
        let text = text.trim();
        match self {
            Self::Address => text
                .parse::<DeviceAddress>()
                .map(|address| Setting::Address(address.of_jetkvm()))
                .map_err(|_| "Enter a JetKVM host or IP address, with an optional port."),
            Self::Broker => {
                if !text.is_empty() && Broker::named(text, None).is_err() {
                    return Err(
                        "Enter a broker host and optional port, or clear the field to use the default.",
                    );
                }
                Ok(Setting::MqttBroker(text.to_owned()))
            }
        }
    }

    fn edit(
        self,
        ui: &mut Ui,
        row: Rect,
        name: &str,
        current: &str,
        palette: &Palette,
    ) -> Result<Option<Setting>, &'static str> {
        let id = Id::unique(("setting", self, current));
        let focused = ui.memory(|memory| memory.has_focus(id));
        let mut draft = ui
            .data_mut(|data| data.remove_temp::<Draft>(id))
            .filter(|_| focused)
            .unwrap_or_else(|| Draft {
                text: current.to_owned(),
                problem: None,
            });
        let hint = match self {
            Self::Address => "Host or IP address",
            Self::Broker => "Default",
        };
        let field = egui::TextEdit::singleline(&mut draft.text)
            .id(id)
            .frame(egui::Frame::NONE)
            .font(egui::FontId::proportional(TEXT))
            .text_color(palette.ink)
            .hint_text(hint)
            .align(Align2::RIGHT_CENTER);
        let response = input(ui, row, name, field, palette);
        if response.changed() {
            draft.problem = None;
        }
        let entered = focused
            && response.lost_focus()
            && ui.input(|input| input.key_pressed(egui::Key::Enter));
        if entered && draft.text != current {
            match self.parse(&draft.text) {
                Ok(setting) => return Ok(Some(setting)),
                Err(reason) => {
                    response.request_focus();
                    draft.problem = Some(reason);
                }
            }
        }
        let problem = draft.problem;
        if ui.memory(|memory| memory.has_focus(id)) {
            ui.data_mut(|data| data.insert_temp(id, draft));
        }
        problem.map_or(Ok(None), Err)
    }
}

/// The rows lie where the layout has already been.
fn input(
    ui: &mut Ui,
    row: Rect,
    name: &str,
    field: egui::TextEdit<'_>,
    palette: &Palette,
) -> egui::Response {
    let rect = Rect::from_center_size(row.center(), vec2(row.width(), 26.0));
    ui.painter().rect_filled(
        rect,
        CornerRadius::same(6),
        mix(palette.raised, palette.ink, 0.08),
    );
    let response = ui.place(rect.shrink2(vec2(6.0, 4.0)), field);
    ui.ctx()
        .accesskit_node_builder(response.id, |node| node.set_label(name));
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
fn pin(
    ui: &mut Ui,
    row: Rect,
    name: &str,
    request: PinRequest,
    palette: &Palette,
) -> Option<String> {
    let id = Id::unique(PIN);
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
    let response = input(ui, rect, name, field, palette);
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
    (title, name): (&str, &str),
    label_end: f32,
    (choices, pending): (Vec<Choice>, bool),
    palette: &Palette,
    actions: &mut Vec<Action>,
) {
    let response = ui.interact(row, Id::unique(("choice", title, name)), Sense::click());
    let current = choices.iter().find(|choice| choice.current);
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_role(egui::Role::ComboBox);
        node.set_label(name);
        if let Some(current) = current {
            node.set_value(current.name.as_str());
        }
        if pending {
            node.set_busy();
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
            Some(Action::ShowDisplay(display)) => &display.name,
            _ => &current.name,
        };
        let right = icon.left() - 4.0;
        let written = write_short(
            ui,
            pos2(right, row.center().y),
            Align2::RIGHT_CENTER,
            text,
            right - label_end - 8.0,
            ink,
        );
        if pending {
            let place = Align2::RIGHT_CENTER
                .anchor_size(written.left_center() - vec2(8.0, 0.0), Vec2::splat(TEXT));
            egui::Spinner::new()
                .color(palette.quiet)
                .paint_at(ui, place);
        }
    }
    menu(&response, egui::RectAlign::BOTTOM_END, palette, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        for choice in choices {
            let enabled = choice.action.is_some();
            let (face, ink) = match (enabled, choice.current) {
                (false, _) => (Face::Regular, palette.idle),
                (true, true) => (Face::Medium, palette.accent),
                (true, false) => (Face::Regular, palette.ink),
            };
            let job = egui::text::LayoutJob::single_section(choice.name, face.format(TEXT, ink));
            let galley = ui.painter().layout_job(job);
            let size = vec2(galley.size().x.max(CHOICE_MIN_WIDTH) + 20.0, 28.0);
            let sense = if enabled {
                Sense::click()
            } else {
                Sense::hover()
            };
            let (row, response) = ui.allocate_at_least(size, sense);
            ui.ctx().accesskit_node_builder(response.id, |node| {
                node.set_role(egui::Role::MenuItemRadio);
                if !enabled {
                    node.set_disabled();
                }
                node.set_label(galley.text());
                node.set_toggled(choice.current.into());
            });
            if response.hovered() && enabled {
                ui.painter()
                    .rect_filled(row, CornerRadius::same(6), palette.on_floating().raised);
            }
            let left = row.left_center() + vec2(10.0, -galley.size().y / 2.0);
            ui.painter().galley(left, galley, ink);
            // The display that is shown can stand in for the one that the user chose before.
            let counts = !choice.current || matches!(choice.action, Some(Action::ShowDisplay(_)));
            if response.clicked() {
                ui.close();
                if counts {
                    actions.extend(choice.action);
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
    use color_eyre::eyre;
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

    #[gtest]
    fn a_rate_matching_the_global_value_is_an_explicit_choice() -> googletest::Result<()> {
        let row = video_choice(
            "Frame rate",
            "Use global setting",
            (None, Some(60)),
            &[120, 60, 30],
            |fps| format!("{fps} fps"),
            |fps| Some(Setting::VideoFrameRate(Way::Direct, fps)),
        );
        let Value::Choice(choices) = row.value else {
            return googletest::fail!("expected a menu for frame rate");
        };
        let inherited = choices.iter().find(|choice| choice.current).or_fail()?;
        assert_eq!(inherited.name, "Use global setting");
        let fixed = choices
            .iter()
            .find(|choice| choice.name == "60 fps")
            .or_fail()?;
        assert!(matches!(
            fixed.action,
            Some(Action::Change(Setting::VideoFrameRate(
                Way::Direct,
                Some(60)
            )))
        ));
        Ok(())
    }

    #[gtest]
    fn a_resolution_is_disabled_when_a_smaller_one_looks_the_same() -> googletest::Result<()> {
        use crate::side::preview::{self, State};

        let mut snapshot = preview::snapshot(State::WithoutJetkvm, std::time::Instant::now());
        // One from the settings file stays available, whatever the display.
        snapshot.video.chosen.resolution = Some(Resolution {
            width: 5120,
            height: 2880,
        });
        for (width, height, disabled) in [
            (1920, 1080, &["4K", "1440p"][..]),
            (1921, 1079, &["4K", "1440p"]),
            (1920, 1200, &["4K"]),
            // Only 4K shows all of these.
            (2560, 1600, &[]),
            (1080, 1920, &[]),
            (3840, 2160, &[]),
        ] {
            snapshot.displays = vec![preview::display_of(width, height)];
            let (row, reason) = resolution_row(&snapshot, "Automatic");
            let Value::Choice(choices) = row.value else {
                return googletest::fail!("expected a menu");
            };
            let names = choices.iter().filter(|choice| choice.action.is_none());
            let names: Vec<_> = names.map(|choice| choice.name.as_str()).collect();
            expect_that!(names, eq(disabled));
            expect_that!(reason.is_some(), eq(!disabled.is_empty()));
        }
        snapshot.displays.clear();
        expect_that!(resolution_row(&snapshot, "Automatic").1, none());
        Ok(())
    }

    #[gtest]
    fn only_a_valid_address_can_replace_the_jetkvm() -> eyre::Result<()> {
        let expected = "device.example:8080".parse::<DeviceAddress>()?.of_jetkvm();
        expect_that!(
            Field::Address.parse(" http://device.example:8080/ "),
            ok(matches_pattern!(Setting::Address(eq(&expected))))
        );
        for text in ["", "not a host", "device.example:0", "user@device.example"] {
            expect_that!(Field::Address.parse(text), err(anything()));
        }
        Ok(())
    }

    #[gtest]
    fn enter_saves_the_text_pasted_into_a_connection_field() -> googletest::Result<()> {
        use crate::clipboard::Pastes;
        use crate::picker::preview::press;
        use egui::{Event, Key, Modifiers, RawInput};

        for field in [Field::Address, Field::Broker] {
            let context = context();
            let row = Rect::from_min_size(pos2(10.0, 10.0), vec2(160.0, 38.0));
            let palette = Palette::of(egui::Theme::Light);
            let draw = |input| {
                let mut saved = None;
                let mut output = context.run_ui(input, |ui| {
                    saved = field
                        .edit(ui, row, "Host", "", &palette)
                        .transpose()
                        .or(saved.take());
                });
                output.textures_delta.clear();
                saved
            };
            draw(RawInput::default());
            context.memory_mut(|memory| memory.request_focus(Id::unique(("setting", field, ""))));

            let mut pastes = Pastes::default();
            let mut input = RawInput {
                events: vec![
                    Event::Key {
                        key: Key::V,
                        physical_key: Some(Key::V),
                        pressed: true,
                        repeat: false,
                        modifiers: Modifiers::COMMAND | Modifiers::CTRL,
                    },
                    press(Key::Enter),
                ],
                ..RawInput::default()
            };
            let mut reply = None;
            pastes.translate(&context, &mut input.events, 0, |send| reply = Some(send));
            pastes.deliver(&context, &mut input);
            assert_that!(draw(input.take()), none());

            let host = "device.example:8080";
            reply.or_fail()?.send(host.into()).unwrap();
            pastes.deliver(&context, &mut input);
            let saved = draw(input).or_fail()?;
            match field {
                Field::Address => {
                    let address = host.parse::<DeviceAddress>()?.of_jetkvm();
                    expect_that!(saved, ok(matches_pattern!(Setting::Address(eq(&address)))));
                }
                Field::Broker => {
                    expect_that!(saved, ok(matches_pattern!(Setting::MqttBroker(eq(host)))));
                }
            }
        }
        Ok(())
    }

    #[gtest]
    fn enter_saves_a_broker_and_escape_discards_the_draft() {
        use crate::picker::preview::{Pages, press};
        use egui::{Event, Key};

        let pages = Pages::new();
        let row = Rect::from_min_size(pos2(10.0, 10.0), vec2(160.0, 38.0));
        let palette = Palette::of(egui::Theme::Light);
        let edit = |ui: &mut Ui| {
            Field::Broker
                .edit(ui, row, "MQTT broker", "", &palette)
                .transpose()
        };
        let type_text = |text: &str| Event::Text(text.to_owned());
        expect_that!(pages.click(row.center(), edit), none());
        expect_that!(
            pages.show(vec![type_text("broker.example:0")], edit),
            none()
        );
        expect_that!(
            pages.show(vec![press(Key::Enter)], edit),
            some(err(anything()))
        );
        expect_that!(pages.show(vec![], edit), some(err(anything())));
        expect_that!(pages.show(vec![press(Key::Escape)], edit), none());
        expect_that!(pages.click(row.center(), edit), none());
        expect_that!(
            pages.show(vec![type_text("broker.example:1883")], edit),
            none()
        );
        expect_that!(
            pages.show(vec![press(Key::Enter)], edit),
            some(ok(matches_pattern!(Setting::MqttBroker(eq(
                "broker.example:1883"
            )))))
        );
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
