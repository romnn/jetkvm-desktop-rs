//! The side window's three tabs, and what they share: text, buttons and the confirmation.

use std::time::Instant;

use egui::text::LayoutJob;
use egui::{Align2, Color32, CornerRadius, Id, Rect, Response, Sense, Ui, pos2, vec2};

use super::metrics::Metrics;
use super::snapshot::{Action, Snapshot, Stream};
use super::theme::{Face, Palette, mix};
use super::{power, settings};
use crate::machine::{Question, QuestionId};

/// The space between the window's edge and its text, in points.
pub const MARGIN: f32 = 22.0;

/// The space between the window's edge and what has a background of its own.
pub const INSET: f32 = 16.0;

pub const TEXT: f32 = 13.0;
pub const SMALL: f32 = 11.0;

const TABS_HEIGHT: f32 = 29.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Metrics,
    Power,
    Settings,
}

/// What the side window remembers between frames.
pub struct View {
    tab: Tab,
    metrics: Metrics,
    /// The question drawn in the frame before, which alone takes an approval: input that
    /// arrived before it was drawn cannot approve it.
    asked: Option<QuestionId>,
}

impl View {
    pub fn new() -> Self {
        Self {
            tab: Tab::Metrics,
            metrics: Metrics::default(),
            asked: None,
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
        self.tabs(ui, tabs, &palette);

        let page = Rect::from_min_max(pos2(window.left(), tabs.bottom() + 8.0), window.max);
        ui.scope_builder(egui::UiBuilder::new().max_rect(page), |ui| {
            ui.set_clip_rect(page);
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
        if self.tab == Tab::Metrics && matches!(snapshot.stream, Stream::Picture(_)) {
            // The graphs move all the time.
            ui.ctx().request_repaint();
        }

        let asked = snapshot
            .machine
            .question
            .as_ref()
            .map(|question| question.id);
        if let Some(question) = &snapshot.machine.question {
            let approvable = self.asked == asked;
            if let Some(send) = confirmation(ui.ctx(), question, approvable, &palette) {
                actions.push(Action::Answer {
                    question: question.id,
                    send,
                });
            }
        }
        self.asked = asked;
        actions
    }

    fn tabs(&mut self, ui: &Ui, rect: Rect, palette: &Palette) {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(9), palette.raised);
        let width = (rect.width() - 4.0) / 3.0;
        let tabs = [
            (Tab::Metrics, "Metrics"),
            (Tab::Power, "Power"),
            (Tab::Settings, "Settings"),
        ];
        let mut left = rect.left() + 2.0;
        for (tab, name) in tabs {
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
    ui.painter().text_job(
        position,
        anchor,
        LayoutJob::single_section(text.to_owned(), face.format(size, color)),
    )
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
    ui.painter().text_job(position, anchor, job)
}

trait PaintJob {
    fn text_job(&self, position: egui::Pos2, anchor: Align2, job: LayoutJob) -> Rect;
}

impl PaintJob for egui::Painter {
    fn text_job(&self, position: egui::Pos2, anchor: Align2, job: LayoutJob) -> Rect {
        let galley = self.layout_job(job);
        let rect = anchor.anchor_size(position, galley.size());
        self.galley(rect.min, galley, Color32::PLACEHOLDER);
        rect
    }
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
fn confirmation(
    context: &egui::Context,
    question: &Question,
    approvable: bool,
    palette: &Palette,
) -> Option<bool> {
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
            let response = button(ui, send, Id::unique("send"), 7, approvable, &on_floating);
            approved = approvable && response.clicked();
            write(
                ui,
                send.center(),
                Align2::CENTER_CENTER,
                &question.verb,
                Face::Regular,
                TEXT,
                palette.ink,
            );

            let response = ui.interact(cancel, Id::unique("cancel"), Sense::click());
            if !approvable || ui.memory(|memory| memory.focused().is_none()) {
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
