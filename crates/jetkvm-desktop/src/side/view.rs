//! The side window's three tabs, and what they share: text, buttons and the confirmation.

use std::time::Instant;

use egui::text::{LayoutJob, TextWrapping};
use egui::{Align2, Color32, CornerRadius, Id, Rect, Response, Sense, Ui, pos2, vec2};

use super::history::SPAN;
use super::metrics::Metrics;
use super::snapshot::{Action, Snapshot};
use super::theme::{Face, Palette, ink_on, mix};
use super::{power, settings};
use crate::audio::microphone::Light;
use crate::machine::Question;

/// The space between the window's edge and its text, in points.
pub const MARGIN: f32 = 22.0;

/// The space between the window's edge and what has a background of its own.
pub const INSET: f32 = 16.0;

pub const TEXT: f32 = 13.0;
pub const SMALL: f32 = 11.0;

const TABS_HEIGHT: f32 = 29.0;

/// The bar that says the microphone is on.
const BAR_HEIGHT: f32 = 28.0;

const ROW_HEIGHT: f32 = 38.0;

/// The space between the edge of a list and its rows.
pub const PADDING: f32 = 12.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Metrics,
    Power,
    Settings,
}

const TABS: [(Tab, &str); 3] = [
    (Tab::Metrics, "Metrics"),
    (Tab::Power, "Power"),
    (Tab::Settings, "Settings"),
];

const TABS_WITHOUT_JETKVM: [(Tab, &str); 2] =
    [(Tab::Metrics, "Metrics"), (Tab::Settings, "Settings")];

/// What the side window remembers between frames.
pub struct View {
    tab: Tab,
    metrics: Metrics,
}

impl View {
    pub fn new() -> Self {
        Self {
            tab: Tab::Metrics,
            metrics: Metrics::default(),
        }
    }

    /// Draws the window as of `now`, and returns what the user did in it.
    pub fn show(&mut self, ui: &mut Ui, snapshot: &Snapshot, now: Instant) -> Vec<Action> {
        let palette = Palette::of(ui.ctx().theme());
        let mut actions = Vec::new();
        let window = ui.max_rect();
        ui.painter()
            .rect_filled(window, CornerRadius::ZERO, palette.surface);

        let tabs = Rect::from_min_size(
            window.min + vec2(INSET, 8.0),
            vec2(window.width() - 2.0 * INSET, TABS_HEIGHT),
        );
        self.tabs(ui, tabs, snapshot.has_jetkvm, &palette);

        let mut top = tabs.bottom() + 8.0;
        if let Some(text) = snapshot.microphone.light.text() {
            let size = vec2(tabs.width(), BAR_HEIGHT);
            let bar = Rect::from_min_size(pos2(tabs.left(), top), size);
            let can_end = snapshot.microphone.light == Light::On;
            if microphone_bar(ui, bar, text, can_end, &palette) {
                actions.push(Action::TurnMicrophoneOff);
            }
            top = bar.bottom() + 8.0;
        }
        let page = Rect::from_min_max(pos2(window.left(), top), window.max);
        ui.scope_builder(egui::UiBuilder::new().max_rect(page), |ui| {
            ui.set_clip_rect(page);
            if self.tab == Tab::Settings {
                // Whichever setting was changed, this stays in sight, as it does not scroll.
                settings::unsaved(ui, snapshot, &palette);
            }
            egui::ScrollArea::vertical()
                .id_salt(self.tab as u8)
                .auto_shrink(false)
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                .show(ui, |ui| match self.tab {
                    Tab::Metrics => self
                        .metrics
                        .show(ui, page.height(), snapshot, &palette, now),
                    Tab::Power => power::show(ui, snapshot, &palette, &mut actions),
                    Tab::Settings => settings::show(ui, snapshot, &palette, &mut actions),
                });
        });
        if self.tab == Tab::Metrics && snapshot.history.moves(now) {
            // The graphs glide by one pixel at a time, which takes much longer than a frame.
            let pixels = window.width() * ui.pixels_per_point();
            ui.ctx()
                .request_repaint_after(SPAN.div_f32(pixels.max(1.0)));
        }

        if let Some(question) = &snapshot.machine.question
            && let Some(send) = confirmation(ui.ctx(), question, &palette)
        {
            actions.push(Action::Answer {
                question: question.id,
                send,
            });
        }
        actions
    }

    fn tabs(&mut self, ui: &Ui, rect: Rect, has_jetkvm: bool, palette: &Palette) {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(9), palette.raised);
        let (tabs, count) = if has_jetkvm {
            (TABS.as_slice(), 3.0)
        } else {
            if self.tab == Tab::Power {
                self.tab = Tab::Metrics;
            }
            (TABS_WITHOUT_JETKVM.as_slice(), 2.0)
        };
        let width = (rect.width() - 4.0) / count;
        let mut left = rect.left() + 2.0;
        for &(tab, name) in tabs {
            let button = Rect::from_min_size(
                pos2(left, rect.top() + 2.0),
                vec2(width, rect.height() - 4.0),
            );
            left += width;
            let response = ui.interact(button, Id::unique(("tab", name)), Sense::click());
            if response.clicked() {
                self.tab = tab;
            }
            let color = if self.tab == tab {
                ui.painter()
                    .rect_filled(button, CornerRadius::same(7), palette.selected);
                palette.ink
            } else {
                palette.quiet
            };
            write(
                ui,
                button.center(),
                Align2::CENTER_CENTER,
                name,
                Face::Regular,
                TEXT,
                color,
            );
        }
    }
}

/// Draws in `rect`, whichever tab is open, what the microphone does; returns whether the user clicked
/// it to turn the microphone off, where it `can_end`.
fn microphone_bar(ui: &Ui, rect: Rect, text: &str, can_end: bool, palette: &Palette) -> bool {
    let fill = palette.trouble;
    let ink = ink_on(fill);
    ui.painter().rect_filled(rect, CornerRadius::same(9), fill);
    let left = rect.left_center() + vec2(14.0, 0.0);
    ui.painter().circle_filled(left, 4.0, ink);
    let start = left + vec2(12.0, 0.0);
    write(
        ui,
        start,
        Align2::LEFT_CENTER,
        text,
        Face::Semibold,
        TEXT,
        ink,
    );
    if !can_end {
        return false;
    }
    let end = rect.right_center() - vec2(14.0, 0.0);
    write(
        ui,
        end,
        Align2::RIGHT_CENTER,
        "Turn off",
        Face::Regular,
        TEXT,
        ink,
    );
    let id = Id::unique("microphone bar");
    ui.interact(rect, id, Sense::click()).clicked()
}

/// Writes `text` in one style, with its `anchor` at `position`; returns where it is.
pub fn write(
    ui: &Ui,
    position: egui::Pos2,
    anchor: Align2,
    text: &str,
    face: Face,
    size: f32,
    color: Color32,
) -> Rect {
    let job = LayoutJob::single_section(text.to_owned(), face.format(size, color));
    write_job(ui, position, anchor, job)
}

/// Writes `text` from `position` on, its middle at that height, and cuts it off at `width`.
pub fn write_short(ui: &Ui, position: egui::Pos2, text: &str, width: f32, color: Color32) {
    let mut job = LayoutJob::single_section(text.to_owned(), Face::Regular.format(TEXT, color));
    job.wrap = TextWrapping::truncate_at_width(width);
    write_job(ui, position, Align2::LEFT_CENTER, job);
}

/// Writes a number in digits that stand still, then its unit.
pub fn write_number(
    ui: &Ui,
    position: egui::Pos2,
    anchor: Align2,
    (number, unit): (String, &str),
    size: f32,
    color: Color32,
) -> Rect {
    let mut job = LayoutJob::default();
    job.append(&number, 0.0, Face::Number.format(size, color));
    job.append(unit, 0.0, Face::Regular.format(size, color));
    write_job(ui, position, anchor, job)
}

fn write_job(ui: &Ui, position: egui::Pos2, anchor: Align2, job: LayoutJob) -> Rect {
    let galley = ui.painter().layout_job(job);
    let rect = anchor.anchor_size(position, galley.size());
    ui.painter().galley(rect.min, galley, Color32::PLACEHOLDER);
    rect
}

/// Draws `title` and below it one background for `count` rows; returns where each row's content
/// goes, from the first to the last.
pub fn list(ui: &mut Ui, title: &str, count: usize, palette: &Palette) -> Vec<Rect> {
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
    let height = f32::from(u16::try_from(count).unwrap_or(u16::MAX)) * ROW_HEIGHT;
    let (whole, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    let whole = whole.shrink2(vec2(INSET, 0.0));
    ui.painter()
        .rect_filled(whole, CornerRadius::same(10), palette.raised);
    let mut rows = Vec::with_capacity(count);
    for index in 0..count {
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
        rows.push(row);
    }
    rows
}

/// A filled button in `rect`, faded and dead unless `enabled`.
pub fn button(
    ui: &Ui,
    rect: Rect,
    id: Id,
    radius: u8,
    enabled: bool,
    palette: &Palette,
) -> Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let response = ui.interact(rect, id, sense);
    let hovered = ui
        .ctx()
        .animate_bool_with_time(id, enabled && response.hovered(), 0.12);
    let fill = mix(palette.raised, palette.hovered, hovered);
    ui.painter()
        .rect_filled(rect, CornerRadius::same(radius), fade(fill, enabled));
    if response.has_focus() {
        focus_ring(ui, rect, radius, palette);
    }
    response
}

/// `color`, weaker unless `enabled`.
pub fn fade(color: Color32, enabled: bool) -> Color32 {
    if enabled {
        color
    } else {
        color.gamma_multiply(0.4)
    }
}

fn focus_ring(ui: &Ui, rect: Rect, radius: u8, palette: &Palette) {
    ui.painter().rect_stroke(
        rect.expand(2.0),
        CornerRadius::same(radius + 2),
        egui::Stroke::new(1.5, palette.accent),
        egui::StrokeKind::Middle,
    );
}

/// The background of what floats above the window.
pub fn floating(palette: &Palette) -> egui::Frame {
    egui::Frame::new()
        .fill(palette.floating)
        .shadow(egui::Shadow {
            offset: [0, 12],
            blur: 40,
            spread: 0,
            color: Color32::from_black_alpha(90),
        })
}

/// Asks `question` over the window; returns the answer once the user gave one.
///
/// Cancel has the focus, so Enter cancels as Escape and a click beside the dialog do, and
/// cancelling wins over an approval in the same frame.
fn confirmation(context: &egui::Context, question: &Question, palette: &Palette) -> Option<bool> {
    let mut cancelled = false;
    let mut approved = false;
    let modal = egui::Modal::new(Id::unique("confirmation"))
        .frame(floating(palette).corner_radius(14).inner_margin(16))
        .backdrop_color(Color32::from_black_alpha(70))
        .show(context, |ui| {
            ui.set_width(228.0);
            ui.vertical_centered(|ui| {
                for (text, face, size, color) in [
                    (&question.title, Face::Semibold, TEXT, palette.ink),
                    (&question.text, Face::Regular, 12.0, palette.quiet),
                ] {
                    let mut job = LayoutJob::single_section(text.clone(), face.format(size, color));
                    job.halign = egui::Align::Center;
                    job.wrap.max_width = ui.available_width();
                    ui.add(egui::Label::new(job).selectable(false));
                }
            });
            ui.add_space(6.0);
            let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::hover());
            let width = (row.width() - 8.0) / 2.0;
            let send = Rect::from_min_size(row.min, vec2(width, row.height()));
            let cancel = send.translate(vec2(width + 8.0, 0.0));

            let on_floating = palette.on_floating();
            // The IDs are the question's own, so no click on another one's button counts here.
            let send_id = Id::unique(("send", question.id));
            let cancel_id = Id::unique(("cancel", question.id));
            approved = button(ui, send, send_id, 7, true, &on_floating).clicked();
            write(
                ui,
                send.center(),
                Align2::CENTER_CENTER,
                &question.verb,
                Face::Regular,
                TEXT,
                palette.ink,
            );

            let response = ui.interact(cancel, cancel_id, Sense::click());
            let focused = ui.memory(egui::Memory::focused);
            if focused != Some(send_id) && focused != Some(cancel_id) {
                response.request_focus();
            }
            cancelled = response.clicked();
            ui.painter()
                .rect_filled(cancel, CornerRadius::same(7), palette.accent);
            write(
                ui,
                cancel.center(),
                Align2::CENTER_CENTER,
                "Cancel",
                Face::Medium,
                TEXT,
                palette.on_accent,
            );
        });
    // Escape cancels from the first frame on; egui's own handling starts in the second.
    let escaped = context.input(|input| input.key_pressed(egui::Key::Escape));
    if cancelled || escaped || modal.should_close() {
        return Some(false);
    }
    approved.then_some(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::side::preview::{self, State};
    use egui::epaint::ClippedShape;
    use egui::{Event, Modifiers, MouseWheelSource, MouseWheelUnit, RawInput, Shape, TouchPhase};
    use googletest::prelude::*;

    /// Whoever changes a setting at the end of the list sees that it is not saved.
    #[gtest]
    fn unsaved_settings_are_named_wherever_they_scroll() {
        let start = Instant::now();
        let mut snapshot = preview::snapshot(State::Normal, start);
        snapshot.settings_unsaved = Some("config.toml: the file has a mistake".into());
        let context = egui::Context::default();
        context.set_fonts(crate::side::theme::fonts());
        let mut view = View {
            tab: Tab::Settings,
            ..View::new()
        };
        let mut seen = Vec::new();
        // The wheel turns once, and the list glides on from there.
        for frame in 0..60 {
            let mut input = RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(312.0, 420.0))),
                time: Some(f64::from(frame) / 60.0),
                ..RawInput::default()
            };
            if frame == 1 {
                input.events = vec![
                    Event::PointerMoved(pos2(156.0, 300.0)),
                    Event::MouseWheel {
                        unit: MouseWheelUnit::Point,
                        delta: vec2(0.0, -2000.0),
                        phase: TouchPhase::Move,
                        source: MouseWheelSource::Unknown,
                        modifiers: Modifiers::NONE,
                    },
                ];
            }
            let mut output = context.run_ui(input, |ui| {
                view.show(ui, &snapshot, start);
            });
            output.textures_delta.clear();
            seen = output.shapes.iter().filter_map(text_in_sight).collect();
        }
        expect_that!(seen, not(contains(eq("Scaling"))));
        expect_that!(seen, contains(eq("Address")));
        expect_that!(
            seen,
            contains(contains_substring(
                "not saved in config.toml: the file has a mistake"
            ))
        );
    }

    fn text_in_sight(shape: &ClippedShape) -> Option<String> {
        match &shape.shape {
            Shape::Text(text) if shape.clip_rect.intersects(text.visual_bounding_rect()) => {
                Some(text.galley.text().to_owned())
            }
            _ => None,
        }
    }
}
