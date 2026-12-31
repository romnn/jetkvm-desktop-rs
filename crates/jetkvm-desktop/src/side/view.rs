//! The side window's three tabs, and what they share: text, buttons and the confirmation.

use std::time::Instant;

use egui::emath::GuiRounding as _;
use egui::text::{LayoutJob, TextWrapping};
use egui::{Align2, Color32, CornerRadius, Id, Key, Rect, Response, Sense, Ui, pos2, vec2};

use super::computers::HEADER;
use super::history::SPAN;
use super::metrics::Metrics;
use super::snapshot::{Action, Snapshot};
use super::theme::{Face, Palette, mix};
use super::{computers, power, settings};
use crate::machine::Question;

/// The space between the window's edge and its text, in points.
pub const MARGIN: f32 = 22.0;

/// The space between the window's edge and what has a background of its own.
pub const INSET: f32 = 16.0;

pub const TEXT: f32 = 13.0;
pub const SMALL: f32 = 11.0;

const TABS_HEIGHT: f32 = 29.0;

const ROW_HEIGHT: f32 = 38.0;
pub(super) const MENU_PADDING: i8 = 5;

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

const TABS_WITHOUT_POWER: [(Tab, &str); 2] =
    [(Tab::Metrics, "Metrics"), (Tab::Settings, "Settings")];

/// What the side window remembers between frames.
pub struct View {
    tab: Tab,
    metrics: Metrics,
    /// Whether the menu bar asked for the panel with the TVs since the last frame.
    shows_tvs: bool,
}

impl View {
    pub fn new() -> Self {
        Self {
            tab: Tab::Metrics,
            metrics: Metrics::default(),
            shows_tvs: false,
        }
    }

    /// Draws the window as of `now`, and returns what the user did in it.
    pub fn show(&mut self, ui: &mut Ui, snapshot: &Snapshot, now: Instant) -> Vec<Action> {
        let palette = Palette::of(ui.ctx().theme());
        let mut actions = Vec::new();
        let window = ui.max_rect();
        ui.painter()
            .rect_filled(window, CornerRadius::ZERO, palette.surface);

        let (header, below) = window.split_top_bottom_at_y(window.top() + f32::from(HEADER));
        if HEADER != 0 {
            let picked = computers::show(ui, header, &snapshot.computers, &palette);
            actions.extend(picked.map(Action::Go));
            if computers::full_screen(ui, header, snapshot.is_full, &palette) {
                actions.push(Action::FillScreen(!snapshot.is_full));
            }
        }
        let tabs = Rect::from_min_size(
            below.min + vec2(INSET, 8.0),
            vec2(window.width() - 2.0 * INSET, TABS_HEIGHT),
        );
        let was_metrics = self.tab == Tab::Metrics;
        if self.metrics.tvs.asks(snapshot) | std::mem::take(&mut self.shows_tvs) {
            self.select(Tab::Metrics);
            self.metrics.tvs.open();
        }
        let has_power = snapshot.has_jetkvm || snapshot.machine.direct.is_some();
        self.tabs(ui, tabs, has_power, &palette);
        let is_metrics = self.tab == Tab::Metrics;
        if is_metrics != was_metrics {
            actions.push(Action::LookAtMetrics(is_metrics));
        }

        let top = tabs.bottom() + 8.0;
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
                    Tab::Metrics => {
                        self.metrics
                            .show(ui, page.height(), snapshot, &palette, now, &mut actions);
                    }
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

        actions.extend(self.metrics.tvs.news());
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

    /// Opens the panel with the TVs in the next frame, whichever tab is open.
    pub fn show_tvs(&mut self) {
        self.shows_tvs = true;
    }

    fn select(&mut self, tab: Tab) {
        if self.tab == Tab::Metrics && tab != Tab::Metrics {
            self.metrics.leave();
        }
        self.tab = tab;
    }

    fn tabs(&mut self, ui: &Ui, rect: Rect, has_power: bool, palette: &Palette) {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(9), palette.raised);
        let (tabs, count) = if has_power {
            (TABS.as_slice(), 3.0)
        } else {
            if self.tab == Tab::Power {
                self.select(Tab::Metrics);
            }
            (TABS_WITHOUT_POWER.as_slice(), 2.0)
        };
        let width = (rect.width() - 4.0) / count;
        let mut left = rect.left() + 2.0;
        let mut buttons = Vec::with_capacity(tabs.len());
        for &(tab, name) in tabs {
            let button = Rect::from_min_size(
                pos2(left, rect.top() + 2.0),
                vec2(width, rect.height() - 4.0),
            );
            left += width;
            let response = ui.interact(button, Id::unique(("tab", name)), Sense::click());
            if response.clicked() {
                self.select(tab);
            }
            buttons.push(response);
        }
        for (&(tab, name), response) in tabs.iter().zip(buttons) {
            let button = response.rect;
            ui.ctx().accesskit_node_builder(response.id, |node| {
                node.set_role(egui::Role::Tab);
                node.set_label(name);
                node.set_selected(self.tab == tab);
            });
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
    let job = LayoutJob::single_section(text.to_owned(), face.format(size, color));
    write_job(ui, position, anchor, job)
}

/// Writes `text` with a dot before it, in the two colors, and returns where the text is.
///
/// The dot stands on the baseline and is as high as a small letter beside it.
pub fn write_dotted(
    ui: &Ui,
    position: egui::Pos2,
    anchor: Align2,
    text: &str,
    size: f32,
    [dot, ink]: [Color32; 2],
) -> Rect {
    // `sxHeight` of Geist, for a text size of 1
    const SMALL_LETTER: f32 = 0.53;
    let job = LayoutJob::single_section(text.to_owned(), Face::Regular.format(size, ink));
    let galley = ui.painter().layout_job(job);
    let words = anchor.anchor_size(position, galley.size());
    // Where egui paints the text, on whole pixels
    let corner = words.min.round_to_pixels(ui.pixels_per_point());
    let row = galley.rows.first();
    if let Some((row, first)) = row.and_then(|row| Some((row, row.glyphs.first()?))) {
        let baseline = corner.y + row.pos.y + first.pos.y;
        let radius = 0.5 * SMALL_LETTER * size;
        let middle = pos2(words.left() - 12.0 + radius, baseline - radius);
        ui.painter().circle_filled(middle, radius, dot);
    }
    ui.painter().galley(words.min, galley, ink);
    words
}

/// Truncates the text to `width` and returns the space it occupies.
pub fn write_short(
    ui: &Ui,
    position: egui::Pos2,
    anchor: Align2,
    text: &str,
    width: f32,
    color: Color32,
) -> Rect {
    let mut job = LayoutJob::single_section(text.to_owned(), Face::Regular.format(TEXT, color));
    job.wrap = TextWrapping::truncate_at_width(width);
    write_job(ui, position, anchor, job)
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

/// Returns the row that a pressed arrow key leads to from the `last` one, if one is pressed.
///
/// Without a last one, it is the first row or the one at the bottom, and both ends stop it.
pub fn after_arrow<'a, T: PartialEq>(ui: &Ui, rows: &'a [T], last: Option<&T>) -> Option<&'a T> {
    let [up, down] =
        ui.input(|input| [Key::ArrowUp, Key::ArrowDown].map(|key| input.key_pressed(key)));
    if up == down {
        return None;
    }
    let next = match rows.iter().position(|row| Some(row) == last) {
        Some(at) if down => at + 1,
        Some(at) => at.saturating_sub(1),
        None if down => 0,
        None => usize::MAX,
    };
    rows.get(next).or(rows.last())
}

pub fn write_job(ui: &Ui, position: egui::Pos2, anchor: Align2, job: LayoutJob) -> Rect {
    let galley = ui.painter().layout_job(job);
    let rect = anchor.anchor_size(position, galley.size());
    ui.painter().galley(rect.min, galley, Color32::PLACEHOLDER);
    rect
}

/// Draws the `title` of a list.
pub(super) fn heading(ui: &mut Ui, title: &str, palette: &Palette) {
    let (heading, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::hover());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Heading, true, title));
    write(
        ui,
        pos2(heading.left() + INSET + PADDING, heading.bottom() - 7.0),
        Align2::LEFT_BOTTOM,
        title,
        Face::Regular,
        12.0,
        palette.quiet,
    );
}

/// Draws `title` and below it one background for `count` rows; returns where each row's content
/// goes, from the first to the last.
pub fn list(ui: &mut Ui, title: &str, count: usize, palette: &Palette) -> Vec<Rect> {
    heading(ui, title, palette);
    rows(ui, count, palette)
}

/// Draws one background for `count` rows; returns where each row's content goes, from the first to the
/// last.
pub(super) fn rows(ui: &mut Ui, count: usize, palette: &Palette) -> Vec<Rect> {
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

/// Only fixed messages may be announced automatically, as details can contain addresses.
pub fn announce(ui: &Ui, rect: Rect, id: Id, message: &'static str) {
    if ui.ctx().has_accesskit_node(egui::accesskit_root_id()) {
        let response = ui.interact(rect, id, Sense::hover());
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Status, true, message));
        ui.ctx().accesskit_node_builder(id, |node| {
            node.set_live(egui::accesskit::Live::Polite);
        });
    }
}

/// Gives text drawn by the painter a place in the reading order.
pub fn read<T: ToString>(
    ui: &Ui,
    rect: Rect,
    id: impl std::hash::Hash + std::fmt::Debug,
    text: impl Fn() -> T,
) {
    if ui.ctx().has_accesskit_node(egui::accesskit_root_id()) {
        ui.interact(rect, Id::unique(id), Sense::hover())
            .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, text()));
    }
}

/// A filled button in `rect`, faded and dead unless `enabled`.
pub fn button(
    ui: &Ui,
    rect: Rect,
    id: Id,
    label: impl std::fmt::Display,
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
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, &label));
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

/// A button without a background: its `label` at the right edge of `row`.
pub(super) fn link(ui: &Ui, row: Rect, id: Id, label: &str, palette: &Palette) -> Response {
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

/// A text field in `row`, which lies where the layout has already been.
pub(super) fn input(
    ui: &mut Ui,
    row: Rect,
    name: &str,
    field: egui::TextEdit<'_>,
    palette: &Palette,
) -> Response {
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

/// Writes a quiet text of several lines below a list.
pub(super) fn note(ui: &mut Ui, text: &str, palette: &Palette) {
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

/// `color`, weaker unless `enabled`.
pub fn fade(color: Color32, enabled: bool) -> Color32 {
    if enabled {
        color
    } else {
        color.gamma_multiply(0.4)
    }
}

pub(super) fn focus_ring(ui: &Ui, rect: Rect, radius: u8, palette: &Palette) {
    ui.painter().rect_stroke(
        rect.expand(2.0),
        CornerRadius::same(radius + 2),
        egui::Stroke::new(1.5, palette.accent),
        egui::StrokeKind::Middle,
    );
}

/// Shows the menu and returns whether it is open after clicks and screen reader requests.
pub(super) fn menu(
    button: &Response,
    align: egui::RectAlign,
    palette: &Palette,
    contents: impl FnOnce(&mut Ui),
) -> bool {
    use egui::accesskit::{Action, HasPopup};

    let mut popup = egui::Popup::menu(button).align(align).frame(
        floating(palette)
            .corner_radius(10)
            .inner_margin(MENU_PADDING),
    );
    let id = popup.get_id();
    let mut open = None;
    button.ctx.input_mut(|input| {
        input.consume_accesskit_action_requests(button.id, |request| {
            open = Some(match request.action {
                Action::Expand => true,
                Action::Collapse => false,
                _ => return false,
            });
            true
        });
    });
    if let Some(open) = open {
        popup = popup.open_memory(egui::SetOpenCommand::Bool(open));
    }
    popup.show(contents);
    let expanded = egui::Popup::is_id_open(&button.ctx, id);
    button.ctx.accesskit_node_builder(button.id, |node| {
        node.set_has_popup(HasPopup::Menu);
        node.set_expanded(expanded);
        node.add_action(Action::Expand);
        node.add_action(Action::Collapse);
    });
    expanded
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
            approved = button(ui, send, send_id, &question.verb, 7, true, &on_floating).clicked();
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
            response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Cancel"));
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
    use crate::audio::microphone::Light;
    use crate::measure::{Latency, Part};
    use crate::side::history::{History, Values};
    use crate::side::preview::{self, State};
    use crate::side::snapshot::Stream;
    use egui::accesskit::{Action as Request, ActionRequest, Role, Toggled, TreeId, TreeUpdate};
    use egui::epaint::ClippedShape;
    use egui::{Event, Modifiers, MouseWheelSource, MouseWheelUnit, RawInput, Shape, TouchPhase};
    use googletest::prelude::*;
    use std::time::Duration;

    fn tree(
        context: &egui::Context,
        events: Vec<Event>,
        show: impl FnMut(&mut Ui),
    ) -> Option<TreeUpdate> {
        context.enable_accesskit();
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(312.0, 900.0))),
            events,
            ..RawInput::default()
        };
        let mut output = context.run_ui(input, show);
        output.textures_delta.clear();
        output.platform_output.accesskit_update
    }

    /// egui builds the text runs before either field strips out the pasted separator.
    #[gtest]
    fn both_codes_are_masked_down_to_the_text_runs() -> googletest::Result<()> {
        use crate::picker::preview::partner;
        use crate::question::Question;

        fn check(name: &str, mut show: impl FnMut(&mut Ui)) -> googletest::Result<()> {
            let context = egui::Context::default();
            crate::side::theme::dress(&context);
            // Give the field focus before pasting.
            for _ in 0..3 {
                tree(&context, vec![], &mut show);
            }
            let paste = Event::Paste("12-34".into());
            let update = tree(&context, vec![paste], show).or_fail()?;
            let (_, field) = update
                .nodes
                .iter()
                .find(|(_, node)| node.label() == Some(name))
                .or_fail()?;
            expect_that!(field.role(), eq(Role::PasswordInput));
            expect_that!(field.value(), some(eq("•••••")));
            let runs = update
                .nodes
                .iter()
                .filter(|(id, _)| field.children().contains(id))
                .filter_map(|(_, node)| node.value())
                .collect::<String>();
            expect_that!(runs, eq("•••••"));
            Ok(())
        }
        let palette = Palette::of(egui::Theme::Light);
        let mut question = Question::pair(partner(), None);
        check("Pairing code", |ui| {
            question.show(ui.ctx(), Id::unique("question"), "Computer", &palette);
        })?;
        let now = Instant::now();
        // The question opens the panel by itself.
        let snapshot = preview::with_tvs(&preview::snapshot(State::Normal, now));
        let mut view = View::new();
        check("PIN on the TV", |ui| {
            view.show(ui, &snapshot, now);
        })
    }

    /// The viewer looks for TVs from when the panel opens until it closes, whatever closes it.
    #[gtest]
    fn the_viewer_looks_for_tvs_while_their_panel_is_open() -> googletest::Result<()> {
        let context = egui::Context::default();
        crate::side::theme::dress(&context);
        let now = Instant::now();
        let snapshot = preview::snapshot(State::Normal, now);
        let mut view = View {
            tab: Tab::Settings,
            ..View::new()
        };
        // What the viewer was told last: whether it looks for TVs and at the metrics.
        let mut told = (false, false);
        // Draws until nothing changes any more.
        let mut draw = |view: &mut View, mut events: Vec<Event>| {
            let mut last = None;
            for _ in 0..3 {
                last = tree(&context, std::mem::take(&mut events), |ui| {
                    for action in view.show(ui, &snapshot, now) {
                        match action {
                            Action::LookForTvs(looks) => told.0 = looks,
                            Action::LookAtMetrics(looks) => told.1 = looks,
                            _ => {}
                        }
                    }
                });
            }
            let nodes = last.map(|tree| tree.nodes).unwrap_or_default();
            let is_shown = nodes
                .iter()
                .any(|(_, node)| node.value() == Some("Looking for TVs"));
            (nodes, is_shown, told)
        };
        let click = |nodes: &[(egui::accesskit::NodeId, egui::accesskit::Node)], name| {
            let named = nodes.iter().find(|(_, node)| node.label() == Some(name));
            named.map(|(id, _)| {
                Event::AccessKitActionRequest(ActionRequest {
                    action: Request::Click,
                    target_tree: TreeId::ROOT,
                    target_node: *id,
                    data: None,
                })
            })
        };

        // The menu bar opens it whichever tab is open, and again after another tab closed it.
        for _ in 0..2 {
            view.show_tvs();
            let (nodes, is_shown, looks) = draw(&mut view, vec![]);
            expect_that!((is_shown, looks), eq((true, (true, true))));
            let settings = click(&nodes, "Settings").or_fail()?;
            let (_, is_shown, looks) = draw(&mut view, vec![settings]);
            expect_that!((is_shown, looks), eq((false, (false, false))));
        }
        let (nodes, ..) = draw(&mut view, vec![]);
        let metrics = click(&nodes, "Metrics").or_fail()?;
        let (nodes, _, looks) = draw(&mut view, vec![metrics]);
        expect_that!(looks, eq((false, true)));
        let button = click(&nodes, crate::side::TVS).or_fail()?;
        let (_, is_shown, looks) = draw(&mut view, vec![button]);
        expect_that!((is_shown, looks), eq((true, (true, true))));
        let escape = crate::picker::preview::press(Key::Escape);
        let (_, is_shown, looks) = draw(&mut view, vec![escape]);
        expect_that!((is_shown, looks), eq((false, (false, true))));
        Ok(())
    }

    #[gtest]
    fn a_reader_can_expand_and_collapse_menus() -> googletest::Result<()> {
        let context = egui::Context::default();
        crate::side::theme::dress(&context);
        let now = Instant::now();
        let snapshot = preview::snapshot(State::Normal, now);
        let mut view = View {
            tab: Tab::Settings,
            ..View::new()
        };
        let mut draw = |events| {
            tree(&context, events, |ui| {
                view.show(ui, &snapshot, now);
            })
            .or_fail()
        };
        let mut menus = vec![("Scaling", "Bilinear"), ("Full screen bars", "Quiet")];
        if HEADER != 0 {
            menus.push(("Computers, office", "office"));
        }
        for (name, current) in menus {
            let closed = draw(vec![])?;
            let (id, button) = closed
                .nodes
                .iter()
                .find(|(_, node)| node.label() == Some(name))
                .or_fail()?;
            expect_that!(button.is_expanded(), some(eq(false)));
            let request = |action| {
                expect_that!(button.supports_action(action), eq(true));
                Event::AccessKitActionRequest(ActionRequest {
                    action,
                    target_tree: TreeId::ROOT,
                    target_node: *id,
                    data: None,
                })
            };
            let expanded = |tree: &TreeUpdate| {
                tree.nodes
                    .iter()
                    .find(|(node, _)| node == id)
                    .and_then(|(_, node)| node.is_expanded())
            };
            expect_that!(
                expanded(&draw(vec![request(Request::Expand)])?),
                some(eq(true))
            );
            // egui measures the menu before showing its rows.
            let open = draw(vec![])?;
            let (_, choice) = open
                .nodes
                .iter()
                .find(|(_, node)| node.label() == Some(current))
                .or_fail()?;
            expect_that!(choice.role(), eq(Role::MenuItemRadio));
            expect_that!(choice.toggled(), some(eq(Toggled::True)));
            expect_that!(choice.is_selected(), none());
            expect_that!(choice.supports_action(Request::Click), eq(true));
            expect_that!(
                expanded(&draw(vec![request(Request::Collapse)])?),
                some(eq(false))
            );
        }
        Ok(())
    }

    #[gtest]
    fn a_reader_gets_the_measurements_without_the_animation() -> googletest::Result<()> {
        let context = egui::Context::default();
        crate::side::theme::dress(&context);
        let start = Instant::now();
        let taken = start + preview::HISTORY;
        let now = taken + Duration::from_secs(3);
        let mut view = View::new();
        let mut draw = |snapshot: &Snapshot| {
            tree(&context, vec![], |ui| {
                view.show(ui, snapshot, now);
            })
            .or_fail()
        };

        // Start the counters at a higher frame rate and a shorter network delay.
        draw(&preview::snapshot(State::Normal, start))?;
        let mut snapshot = preview::snapshot(State::OlderService, start);
        snapshot.history = History::default();
        snapshot.history.push(
            taken,
            Values {
                latency: Some(Latency {
                    encode: None,
                    network: 30.0,
                    decode: 10.0,
                }),
                shown: Some(20.0),
                ..Values::default()
            },
        );
        let update = draw(&snapshot)?;
        let labels: Vec<_> = update
            .nodes
            .iter()
            .filter_map(|(_, node)| node.value())
            .collect();
        expect_that!(labels, contains(eq(&"4K via OS Services, 20 of 60 fps")));
        expect_that!(labels, contains(eq(&"Average Network, 30 ms")));
        expect_that!(
            labels,
            contains(eq(
                &"Latency, 40 milliseconds, excluding encoding and JetKVM forwarding time"
            ))
        );

        let failure = draw(&preview::snapshot(State::Disconnected, start))?;
        let live: Vec<_> = failure
            .nodes
            .iter()
            .filter(|(_, node)| node.live().is_some())
            .filter_map(|(_, node)| node.label())
            .collect();
        expect_that!(live, elements_are![eq(&"Disconnected")]);
        let details = failure
            .nodes
            .iter()
            .find(|(_, node)| node.value() == Some("Another viewer took over."));
        expect_that!(details, some(anything()));
        Ok(())
    }

    #[test]
    fn power_names_the_jetkvm_even_beside_direct_controls() -> googletest::Result<()> {
        let start = Instant::now();
        let mut snapshot = preview::snapshot(State::Normal, start);
        snapshot.address = "power-controller.example.invalid:8080".into();
        for direct in [None, Some(crate::machine::Direct::Connected(None))] {
            snapshot.machine.direct = direct;
            let mut view = View {
                tab: Tab::Power,
                ..View::new()
            };
            let shapes = shapes_in(&mut view, &snapshot, start);
            let bounds = |word| {
                shapes.iter().find_map(|shape| match &shape.shape {
                    Shape::Text(text) if text.galley.text() == word => {
                        Some(text.visual_bounding_rect())
                    }
                    _ => None,
                })
            };
            let address = bounds(snapshot.address.as_str()).or_fail()?;
            let state = bounds(snapshot.machine.state).or_fail()?;
            assert!(address.right() < state.left());
        }
        Ok(())
    }

    #[test]
    fn direct_power_needs_no_jetkvm() {
        use crate::machine::Direct;
        let start = Instant::now();
        let words = |direct| {
            let mut snapshot = preview::snapshot(State::WithoutJetkvm, start);
            snapshot.machine.direct = direct;
            texts_of(&snapshot, Tab::Power, start)
        };
        assert!(!words(None).iter().any(|text| text == "Power"));
        let shown = words(Some(Direct::Connected(None)));
        for action in ["Power", "Restart", "Sleep", "Shut Down"] {
            assert!(shown.iter().any(|text| text == action), "{shown:?}");
        }
        assert!(shown.iter().any(|text| text.contains("Tailscale")));
        assert!(!shown.iter().any(|text| text.contains("JetKVM")));
        let gone = words(Some(Direct::Disconnected(None)));
        assert!(!gone.iter().any(|text| text == "Restart" || text == "Wake"));
        assert!(gone.iter().any(|text| text.contains("Tailscale")));
    }

    /// Whoever changes a setting at the end of the list sees that it is not saved.
    #[gtest]
    fn unsaved_settings_are_named_wherever_they_scroll() {
        let start = Instant::now();
        let mut snapshot = preview::snapshot(State::Normal, start);
        snapshot.settings_unsaved = Some("config.toml: the file has a mistake".into());
        let context = egui::Context::default();
        crate::side::theme::dress(&context);
        let mut view = View {
            tab: Tab::Settings,
            ..View::new()
        };
        let mut seen = Vec::new();
        // The wheel turns once, and the list glides on from there.
        for frame in 0..60 {
            let mut input = RawInput {
                screen_rect: Some(Rect::from_min_size(
                    egui::Pos2::ZERO,
                    vec2(312.0, 418.0 + f32::from(HEADER)),
                )),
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

    #[gtest]
    fn denied_switches_stay_in_settings_with_one_explanation() {
        use crate::audio::controls::{By, Control};
        let now = Instant::now();
        let mut snapshot = preview::snapshot(State::WithoutJetkvm, now);
        snapshot.audio.sound = Control::Denied(By::Computer);
        snapshot.audio.microphone = Control::Denied(By::Computer);
        let texts = texts_of(&snapshot, Tab::Settings, now);
        for label in [
            "Audio",
            "Microphone",
            "Sound and microphone off in OS Services.",
        ] {
            expect_that!(texts, contains(eq(label)).times(eq(1)));
        }
    }

    #[gtest]
    fn settings_show_when_the_microphone_is_still_closing() {
        use crate::audio::controls::Control;
        use crate::audio::microphone::{MicrophoneId, Switch};
        let now = Instant::now();
        let mut snapshot = preview::snapshot(State::Normal, now);
        let switch = Switch::Offered(MicrophoneId::default());
        snapshot.audio.light = Light::Stopping;
        snapshot.audio.microphone = Control::microphone(switch, Light::Stopping);
        expect_that!(snapshot.audio.microphone.change(), none());
        expect_that!(
            texts_of(&snapshot, Tab::Settings, now),
            contains(eq("Turning off"))
        );
    }

    #[test]
    fn metrics_keep_the_recording_light_until_the_device_closes() {
        use crate::audio::controls::Control;
        use crate::audio::microphone::{MicrophoneId, Switch};
        use crate::side::theme::MICROPHONE;
        use strum::IntoEnumIterator as _;

        let start = Instant::now();
        let red = Palette::of(egui::Context::default().theme()).trouble;
        for state in [State::Normal, State::Disconnected] {
            let mut snapshot = preview::snapshot(state, start);
            for light in Light::iter() {
                snapshot.audio.light = light;
                let switch = if state == State::Disconnected {
                    Switch::Missing
                } else {
                    Switch::Offered(MicrophoneId::default())
                };
                snapshot.audio.microphone = Control::microphone(switch, light);
                let shapes = shapes_in(&mut View::new(), &snapshot, start);
                let lit = shapes.iter().any(|shape| {
                    matches!(&shape.shape, Shape::Text(text)
                    if text.galley.text() == MICROPHONE
                    && text.galley.job.sections.iter().any(|section| section.format.color == red))
                });
                assert_eq!(lit, light != Light::Off, "{state:?} {light:?}");
            }
        }
    }

    /// The sum has the name of the whole latency only with the time to encode in it, and where that is
    /// unknown, the tab says so, also for a target that does not say it.
    #[gtest]
    fn the_latency_is_end_to_end_only_with_all_its_parts() {
        let start = Instant::now();
        for (state, known, target_encodes, left_out) in [
            (State::Normal, true, true, ""),
            (State::WithoutJetkvm, true, true, ""),
            (State::ThroughJetkvm, true, true, "+ JetKVM"),
            (State::OlderService, false, true, "+ encode + JetKVM"),
            (State::OlderServiceDirect, false, true, "+ encode"),
            (State::Overheating, false, false, "+ encode"),
        ] {
            let snapshot = preview::snapshot(state, start);
            let texts = texts_of(&snapshot, Tab::Metrics, start + preview::HISTORY);
            let said: String = texts
                .iter()
                .map(String::as_str)
                .filter(|text| text.starts_with('+'))
                .collect();
            expect_that!(said, eq(left_out), "{state:?}");
            for (text, expected) in [
                ("End-to-end latency", known),
                ("Latency", !known),
                ("Encode unknown", !known),
                (
                    "OS Services does not say how long it takes. Version 1.0.0 never does.",
                    target_encodes && !known,
                ),
            ] {
                let said = texts.iter().any(|said| said == text);
                expect_that!(said, eq(expected), "{text} in {state:?}");
            }
            // The diagram names the computer, and so do a section with its numbers and the menu at the top.
            let names = texts.iter().filter(|text| *text == "office").count();
            let expected = 1 + usize::from(target_encodes) + usize::from(HEADER != 0);
            expect_that!(names, eq(expected), "{state:?}");
        }
    }

    /// The whole latency decides what the tab says of it, and only a bad one makes the text red: a slow round
    /// trip or a slow part does not by itself.
    #[gtest]
    fn red_is_how_the_latency_feels() {
        let start = Instant::now();
        for (state, says, red) in [
            (State::Normal, "Normal", vec![]),
            (State::Far, "Normal", vec![]),
            (State::Slow(Part::Network), "Slow network", vec![]),
            (State::Slow(Part::Encode), "Slow encoder", vec![]),
            // The number of that part in its section
            (
                State::Bad(Part::Encode),
                "Slow encoder",
                vec!["Slow encoder", "122 ms"],
            ),
        ] {
            let snapshot = preview::snapshot(state, start);
            let shapes = shapes_in(&mut View::new(), &snapshot, start + preview::HISTORY);
            let texts: Vec<_> = shapes.iter().filter_map(text_in_sight).collect();
            expect_that!(texts, contains(eq(says)), "{state:?}");
            expect_that!(red_texts(&shapes), eq(&red), "{state:?}");
        }
    }

    /// The picture can arrive before the first round trip gives us a latency.
    #[gtest]
    fn only_temperature_can_warn_before_the_first_latency() {
        let mut now = Instant::now();
        let mut snapshot = preview::snapshot(State::Overheating, now);
        snapshot.history = History::default();
        let mut view = View::new();
        // The counter still shows 77 °C when the third hot reading arrives.
        for (temperature, red) in [
            (Some(77.0), vec![]),
            (Some(84.0), vec![]),
            (Some(84.0), vec![]),
            (Some(84.0), vec!["High JetKVM temperature", "77°C"]),
            (None, vec![]),
        ] {
            now += Duration::from_secs(1);
            snapshot.history.push(
                now,
                Values {
                    temperature,
                    ..Values::default()
                },
            );
            let shapes = shapes_in(&mut view, &snapshot, now);
            let texts: Vec<_> = shapes.iter().filter_map(text_in_sight).collect();
            expect_that!(texts, not(contains(eq("Normal"))));
            expect_that!(red_texts(&shapes), eq(&red));
        }
    }

    /// Only a confirmed loss of the picture turns the headline red.
    #[gtest]
    fn a_missing_picture_is_red_while_waiting_is_neutral() {
        let start = Instant::now();
        let mut red = Vec::new();
        for (_, snapshot) in preview::paths(start) {
            let Stream::Absent(absence) = &snapshot.stream else {
                continue;
            };
            let shapes = shapes_in(&mut View::new(), &snapshot, start + preview::HISTORY);
            let texts: Vec<_> = shapes.iter().filter_map(text_in_sight).collect();
            expect_that!(texts, contains(eq(absence.headline)));
            red.extend(red_texts(&shapes));
        }
        expect_that!(
            red,
            unordered_elements_are![eq("No signal"), eq("No picture")]
        );
    }

    /// Every fourth reading lacks an encode time.
    /// The total and the warning must regain it together on the third complete reading.
    #[gtest]
    fn the_large_number_and_verdict_count_the_same_readings() {
        let mut now = Instant::now();
        let mut snapshot = preview::snapshot(State::Normal, now);
        snapshot.history = History::default();
        let mut view = View::new();
        let known = Some(120.0);
        for (encode, total, verdict) in [
            // Even a small change in the average reaches the counter with the next reading.
            (Some(119.0), "134", "Normal"),
            (Some(121.0), "135", "Normal"),
            (known, "135", "Slow encoder"),
            (None, "15", "Normal"),
            (known, "15", "Normal"),
            (known, "15", "Normal"),
            (known, "135", "Slow encoder"),
            (None, "15", "Normal"),
        ] {
            now += Duration::from_secs(1);
            snapshot.history.push(
                now,
                Values {
                    latency: Some(Latency {
                        encode,
                        network: 5.0,
                        decode: 10.0,
                    }),
                    ..Values::default()
                },
            );
            let texts = texts_in(&mut view, &snapshot, now);
            expect_that!(texts, contains(eq(total)));
            expect_that!(texts, contains(eq(verdict)));
            let omitted = texts.iter().any(|text| text == "+ encode");
            expect_that!(omitted, eq(total == "15"));
            let unknown = texts
                .iter()
                .any(|text| text.starts_with("OS Services does not say"));
            expect_that!(unknown, eq(omitted));
        }
    }

    /// The remote CPU and screen refresh rate can each be missing independently.
    #[gtest]
    fn only_what_the_computer_tells_is_there() {
        let start = Instant::now();
        let now = start + preview::HISTORY;
        for (state, loads, rate) in [
            (State::Normal, 2, "60 of 60 fps"),
            (State::WithoutJetkvm, 2, "60 fps"),
            (State::ThroughJetkvm, 1, "60 of 60 fps"),
            (State::OlderServiceDirect, 1, "60 fps"),
        ] {
            let texts = texts_of(&preview::snapshot(state, start), Tab::Metrics, now);
            let said = texts.iter().filter(|text| *text == "CPU").count();
            expect_that!(said, eq(loads), "{state:?}");
            expect_that!(texts, contains(eq(rate)), "{state:?}");
        }
    }

    /// Both averages cross their limits and back while the counters hold their first values.
    #[gtest]
    fn cpu_colors_stay_with_the_numbers() {
        let mut now = Instant::now();
        let mut snapshot = preview::snapshot(State::Normal, now);
        snapshot.history = History::default();
        let mut view = View::new();
        for (cpu, target_load) in [(45.0, 92.0), (59.0, 85.0), (39.0, 98.0)] {
            now += Duration::from_secs(1);
            snapshot.history.push(
                now,
                Values {
                    cpu: Some(cpu),
                    target_load: Some(target_load),
                    ..Values::default()
                },
            );
            let shapes = shapes_in(&mut view, &snapshot, now);
            let texts: Vec<_> = shapes.iter().filter_map(text_in_sight).collect();
            expect_that!(texts, contains(eq("45%")));
            expect_that!(red_texts(&shapes), elements_are![eq("92%")]);
        }
    }

    /// A new session shows its first CPU reading without counting down from the previous one.
    #[gtest]
    fn the_load_starts_afresh_after_reconnecting() {
        let start = Instant::now();
        let mut view = View::new();
        let mut snapshot = preview::snapshot(State::Normal, start);
        snapshot.history = History::default();
        let record = |snapshot: &mut Snapshot, load: Option<f64>| {
            snapshot.tells_load = load.is_some();
            snapshot.history.push(
                start,
                Values {
                    target_load: load,
                    ..Values::default()
                },
            );
        };
        let mut show = |snapshot: &Snapshot| texts_in(&mut view, snapshot, start);
        record(&mut snapshot, Some(97.0));
        expect_that!(show(&snapshot), contains(eq("97%")));
        record(&mut snapshot, None);
        expect_that!(show(&snapshot), not(contains(eq("97%"))));
        record(&mut snapshot, Some(7.0));
        expect_that!(show(&snapshot), contains(eq("7%")));

        // Metrics never draws the next gap.
        view.select(Tab::Settings);
        record(&mut snapshot, None);
        record(&mut snapshot, Some(81.0));
        view.select(Tab::Metrics);
        expect_that!(texts_in(&mut view, &snapshot, start), contains(eq("81%")));
    }

    /// Once the time to encode is not known any more, the number without it stands there at once, and does
    /// not count down from the one with it.
    #[gtest]
    fn the_number_never_has_the_name_of_the_other() {
        let start = Instant::now();
        let now = start + preview::HISTORY;
        let known = preview::snapshot(State::Normal, start);
        let unknown = preview::snapshot(State::OlderService, start);
        let expected = texts_of(&unknown, Tab::Metrics, now);
        let mut view = View::new();
        expect_that!(texts_in(&mut view, &known, now), not(eq(&expected)));
        let said = texts_in(&mut view, &unknown, now);
        expect_that!(said.get(..6), eq(expected.get(..6)));
    }

    #[gtest]
    fn the_remaining_display_fits_beside_its_label() -> googletest::Result<()> {
        use jetkvm_desktop_client::display::GuestDisplay;

        let now = Instant::now();
        let mut snapshot = preview::snapshot(State::WithoutJetkvm, now);
        let name = "A monitor with a name wider than the settings window";
        snapshot.displays.push(GuestDisplay {
            name: name.into(),
            shown: true,
            ..GuestDisplay::default()
        });
        expect_that!(
            texts_of(&snapshot, Tab::Settings, now),
            not(contains(eq("Display")))
        );
        snapshot.missing_display = Some("External".into());
        let mut view = View {
            tab: Tab::Settings,
            ..View::new()
        };
        let shapes = shapes_in(&mut view, &snapshot, now);
        let texts = |label| {
            shapes.iter().filter_map(move |shape| match &shape.shape {
                Shape::Text(text) if text.galley.text() == label => {
                    Some(text.visual_bounding_rect())
                }
                _ => None,
            })
        };
        let label = texts("Display").next().or_fail()?;
        let in_row = |rect: &Rect| rect.y_range().contains(label.center().y);
        let value = texts(name).find(in_row).or_fail()?;
        let icon = texts(crate::side::theme::CHOICES).find(in_row).or_fail()?;
        expect_that!(value.left(), gt(label.right()));
        expect_that!(value.right(), lt(icon.left()));
        Ok(())
    }

    /// The names in the diagram leave each other their room: a long one of the computer is cut, and is whole
    /// in the section below, and the address of a JetKVM whose computer has no name is between the two others.
    #[gtest]
    fn a_long_name_leaves_the_others_their_room() {
        let start = Instant::now();
        let mut snapshot = preview::snapshot(State::ThroughJetkvm, start);
        let mut look = |computer: Option<&str>, address: &str, names: [&str; 3], are_cut| {
            preview::rename(&mut snapshot, computer.ok_or(address));
            snapshot.address = address.into();
            let shapes = shapes_in(&mut View::new(), &snapshot, start + preview::HISTORY);
            // Each text that says this below the menu, from the top, of which the diagram has the first
            let texts = |said: &str| {
                let texts = shapes.iter().filter_map(|shape| match &shape.shape {
                    Shape::Text(text)
                        if text.galley.text() == said && text.pos.y >= f32::from(HEADER) =>
                    {
                        Some((text.visual_bounding_rect(), text.galley.elided))
                    }
                    _ => None,
                });
                let mut texts: Vec<_> = texts.collect();
                texts.sort_by(|(one, _), (other, _)| one.top().total_cmp(&other.top()));
                texts
            };
            let mut before = MARGIN - 4.0;
            for (name, is_cut) in names.into_iter().zip(are_cut) {
                let texts = texts(name);
                expect_that!(texts.first(), some(anything()), "{name}");
                if let Some((place, elided)) = texts.first() {
                    expect_that!(place.left(), gt(before + 3.0), "{name}");
                    expect_that!(*elided, eq(is_cut), "{name}");
                    before = place.right();
                }
            }
            expect_that!(before, lt(312.0 - MARGIN + 1.0));
            let computer = texts(names[0]);
            expect_that!(computer.last(), some((anything(), eq(&false))));
        };
        let here = crate::side::diagram::HERE;
        for (name, is_cut) in [
            ("lab.east", false),
            ("192.0.2.21", false),
            ("build-server-frankfurt", true),
        ] {
            let names = [name, "JetKVM", here];
            look(Some(name), "192.0.2.50", names, [is_cut, false, false]);
        }
        for (address, is_cut) in [
            ("192.0.2.50", false),
            ("192.0.2.150:8080", false),
            ("jetkvm-in-the-basement.example.internal", true),
        ] {
            let names = ["Computer", address, here];
            look(None, address, names, [false, is_cut, false]);
        }
    }

    /// What follows Tailscale's way hears of each change to the first tab and from it, and of no other.
    #[gtest]
    fn only_the_first_tab_is_looked_at_for_the_way() {
        let start = Instant::now();
        let snapshot = preview::snapshot(State::Normal, start);
        let context = egui::Context::default();
        crate::side::theme::dress(&context);
        let mut view = View::new();
        let mut heard = Vec::new();
        let click = |at| {
            [true, false].map(|pressed| Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            })
        };
        let [metrics, power, settings] =
            [60.0, 156.0, 250.0].map(|left| pos2(left, f32::from(HEADER) + 22.0));
        for at in [metrics, power, settings, metrics] {
            for events in [vec![Event::PointerMoved(at)], click(at).to_vec()] {
                let input = RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        egui::Pos2::ZERO,
                        vec2(312.0, 834.0 + f32::from(HEADER)),
                    )),
                    events,
                    ..RawInput::default()
                };
                let mut output = context.run_ui(input, |ui| {
                    heard.extend(view.show(ui, &snapshot, start));
                });
                output.textures_delta.clear();
            }
        }
        expect_that!(
            heard,
            elements_are![
                matches_pattern!(Action::LookAtMetrics(eq(&false))),
                matches_pattern!(Action::LookAtMetrics(eq(&true)))
            ]
        );
    }

    /// What the tab says as of `now`.
    fn texts_of(snapshot: &Snapshot, tab: Tab, now: Instant) -> Vec<String> {
        texts_in(&mut View { tab, ..View::new() }, snapshot, now)
    }

    fn texts_in(view: &mut View, snapshot: &Snapshot, now: Instant) -> Vec<String> {
        let shapes = shapes_in(view, snapshot, now);
        shapes.iter().filter_map(text_in_sight).collect()
    }

    fn shapes_in(view: &mut View, snapshot: &Snapshot, now: Instant) -> Vec<ClippedShape> {
        let context = egui::Context::default();
        crate::side::theme::dress(&context);
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(
                egui::Pos2::ZERO,
                vec2(312.0, 834.0 + f32::from(HEADER)),
            )),
            ..RawInput::default()
        };
        let mut output = context.run_ui(input, |ui| {
            view.show(ui, snapshot, now);
        });
        output.textures_delta.clear();
        output.shapes
    }

    fn red_texts(shapes: &[ClippedShape]) -> Vec<String> {
        let trouble = Palette::of(egui::Context::default().theme()).trouble_ink;
        let is_red = |shape: &&ClippedShape| match &shape.shape {
            Shape::Text(text) => {
                let sections = &text.galley.job.sections;
                sections
                    .iter()
                    .any(|section| section.format.color == trouble)
            }
            _ => false,
        };
        shapes
            .iter()
            .filter(is_red)
            .filter_map(text_in_sight)
            .collect()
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
