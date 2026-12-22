//! The Settings tab: what is streamed and how it is shown.

use egui::{Align2, Color32, CornerRadius, Id, Rect, Sense, Ui, pos2, vec2};
use jetkvm_desktop_client::guest::VideoRate;
use jetkvm_desktop_video::Scaling;

use super::snapshot::{Action, Snapshot, Stream};
use super::theme::{self, Face, Palette, mix};
use super::view::{INSET, TEXT, floating, write};
use crate::audio::AudioStatus;
use crate::guest::{LOW_VIDEO_RATE, Services, video_rate_name};

const ROW_HEIGHT: f32 = 38.0;
const PADDING: f32 = 12.0;
const CHOICE_MIN_WIDTH: f32 = 84.0;

/// One line of a group: its name, and what stands at its right edge.
struct Row<'a> {
    name: &'static str,
    value: Value<'a>,
}

enum Value<'a> {
    Text(&'a str),
    Switch {
        on: bool,
        change: fn(bool) -> Action,
    },
    Choice(Vec<Choice>),
}

/// One of several values on offer, and what picking it does.
struct Choice {
    name: String,
    current: bool,
    action: Action,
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
    if let Some(audio) = &snapshot.audio {
        stream.push(Row {
            name: "Audio",
            value: Value::Switch {
                on: !audio.muted,
                change: |on| Action::SetMuted(!on),
            },
        });
    }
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
    if let Some(problem) = audio_problem {
        note(ui, &problem, palette);
    }

    if let Some(on) = snapshot.on_top {
        let row = Row {
            name: "Always on top",
            value: Value::Switch {
                on,
                change: Action::KeepOnTop,
            },
        };
        group(ui, "Window", vec![row], palette, actions);
    }
    let row = Row {
        name: "Address",
        value: Value::Text(&snapshot.address),
    };
    group(ui, "Connection", vec![row], palette, actions);
    ui.add_space(INSET);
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
    let (heading, _) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::hover());
    write(
        ui,
        pos2(heading.left() + INSET + 14.0, heading.bottom() - 7.0),
        Align2::LEFT_BOTTOM,
        title,
        Face::Regular,
        12.0,
        palette.quiet,
    );
    let mut top = ui.cursor().top();
    let count = f32::from(u16::try_from(rows.len()).unwrap_or(u16::MAX));
    let (whole, _) = ui.allocate_exact_size(
        vec2(ui.available_width(), count * ROW_HEIGHT),
        Sense::hover(),
    );
    let whole = whole.shrink2(vec2(INSET, 0.0));
    ui.painter()
        .rect_filled(whole, CornerRadius::same(10), palette.raised);
    for (index, Row { name, value }) in rows.into_iter().enumerate() {
        let row = Rect::from_min_size(
            pos2(whole.left() + PADDING, top),
            vec2(whole.width() - 2.0 * PADDING, ROW_HEIGHT),
        );
        top += ROW_HEIGHT;
        if index > 0 {
            ui.painter().hline(
                row.x_range(),
                row.top(),
                egui::Stroke::new(1.0, palette.line),
            );
        }
        write(
            ui,
            row.left_center(),
            Align2::LEFT_CENTER,
            name,
            Face::Regular,
            TEXT,
            palette.ink,
        );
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
            Value::Switch { on, change } => {
                if switch(ui, row, Id::unique(("switch", name)), on, palette) {
                    actions.push(change(!on));
                }
            }
            Value::Choice(choices) => choose(ui, row, name, choices, palette, actions),
        }
    }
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
