//! The list of the computers there are to connect to, and the field for the address of another.

use std::f32::consts::TAU;
use std::time::Duration;

use egui::{Align2, CornerRadius, Id, Key, Rect, Sense, Stroke, Ui, Vec2, pos2, vec2};

use crate::side::theme::{Face, Palette, mix};
use crate::side::view::{INSET, PADDING, TEXT, list, write, write_short};

/// The height of the part with the field for an address, below the computers.
const FOOTER_HEIGHT: f32 = 68.0;

/// The size of the button that forgets a computer, and of the cross in it.
const FORGET: f32 = 24.0;
const CROSS: f32 = 7.0;

/// The spokes beside the words while the search goes on: from where to where they reach, and the space to
/// the words.
const SPOKES: u8 = 8;
const SPOKE_START: f32 = 2.5;
const SPOKE_END: f32 = 5.5;
const BESIDE_SPOKES: f32 = 7.0;
/// How long a turn takes, and how often it is drawn, which is twice for each spoke.
const TURN: Duration = Duration::from_millis(800);
const STEP: Duration = Duration::from_millis(50);

/// The computers to choose from.
#[derive(Debug, Clone, Default)]
pub struct Computers {
    /// Those that the user or a code made known to this viewer.
    pub saved: Vec<Computer>,
    /// What was found besides.
    pub found: Vec<Computer>,
    /// Whether the first search is under way.
    pub searching: bool,
    /// Why some of those that are saved may be missing.
    pub problem: Option<String>,
}

/// A computer to choose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Computer {
    /// What the user reads, which says nothing of where a click leads.
    pub name: String,
    pub row: RowId,
    pub access: Access,
    /// Whether it answers, as far as is known.
    pub reachable: bool,
}

/// Tells a row of the list from every other one that there was, whatever their names are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RowId(pub u32);

/// What a click on a computer leads to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// A connection.
    Open,
    /// A JetKVM.
    JetKvm,
    /// A connection, as this viewer knows the key of the computer until the user has that forgotten.
    Known,
    /// The question for the code of the computer.
    Unknown,
}

/// What the user did in the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pick {
    /// Chose the computer of this row.
    Connect(RowId),
    /// Chose the computer of this row, which has to be paired first.
    Pair(RowId),
    /// Wants the computer of this row forgotten.
    Forget(RowId),
    /// Entered this name or address.
    Typed(String),
}

/// What the list remembers between frames.
#[derive(Debug, Clone, Default)]
pub struct View {
    /// The address the user typed.
    pub typed: String,
    /// What is wrong with the last one.
    pub problem: Option<String>,
    /// Whether the field was given the keyboard as the window opened.
    opened: bool,
}

impl View {
    /// Draws the list in the whole window, and returns what the user did in it.
    pub fn show(&mut self, ui: &mut Ui, computers: &Computers) -> Option<Pick> {
        let palette = Palette::of(ui.ctx().theme());
        let window = ui.max_rect();
        ui.painter()
            .rect_filled(window, CornerRadius::ZERO, palette.surface);
        // What is wrong with the address stands below it in as many lines as it takes, and the footer grows
        // by all but the first.
        let problem = self.problem.as_ref().map(|problem| {
            let format = Face::Regular.format(TEXT, palette.trouble_ink);
            let mut job = egui::text::LayoutJob::single_section(problem.clone(), format);
            job.wrap.max_width = window.width() - 2.0 * INSET - PADDING;
            ui.painter().layout_job(job)
        });
        #[expect(
            clippy::cast_precision_loss,
            reason = "a message has a few lines, which a float holds exactly"
        )]
        let line = |text: &egui::Galley| text.size().y / text.rows.len().max(1) as f32;
        let more = problem
            .as_ref()
            .map_or(0.0, |text| text.size().y - line(text));
        let footer = window.bottom() - FOOTER_HEIGHT - more;
        let (above, footer) = window.split_top_bottom_at_y(footer);
        let mut picked = None;
        ui.scope_builder(egui::UiBuilder::new().max_rect(above), |ui| {
            ui.set_clip_rect(above);
            egui::ScrollArea::vertical()
                .auto_shrink(false)
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                .show(ui, |ui| picked = choose(ui, computers, &palette));
        });
        let address = self.address(ui, footer, &palette);
        if let Some(problem) = problem {
            let below =
                footer.min + vec2(INSET + PADDING, 8.0 + 34.0 + 12.0 - 0.5 * line(&problem));
            ui.painter().galley(below, problem, palette.trouble_ink);
        }
        picked.or_else(|| address.map(Pick::Typed))
    }

    /// Draws the field for an address in `footer`; returns the address once the user entered it.
    fn address(&mut self, ui: &mut Ui, footer: Rect, palette: &Palette) -> Option<String> {
        let rect = Rect::from_min_size(
            footer.min + vec2(INSET, 8.0),
            vec2(footer.width() - 2.0 * INSET, 34.0),
        );
        ui.painter()
            .rect_filled(rect, CornerRadius::same(10), palette.raised);
        let mut inside = rect.shrink2(vec2(PADDING, 0.0));
        if self.typed.is_empty() {
            let (at, ink) = (inside.left_center(), ui.visuals().weak_text_color());
            write_short(ui, at, "Name or address", inside.width(), ink);
            // The caret stands before these words, where one on their edge would touch them.
            inside.min.x -= 3.0;
        }
        let field = egui::TextEdit::singleline(&mut self.typed)
            .id(Id::unique("address"))
            .frame(egui::Frame::NONE)
            .font(egui::FontId::proportional(TEXT))
            .text_color(palette.ink)
            .align(Align2::LEFT_CENTER);
        let response = ui
            .new_child(egui::UiBuilder::new().max_rect(inside))
            .add_sized(inside.size(), field);
        if response.changed() {
            self.problem = None;
        }
        let entered = response.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter));
        // It keeps the keyboard after an address, to correct one that is wrong.
        if entered || !std::mem::replace(&mut self.opened, true) {
            response.request_focus();
        }
        (entered && !self.typed.trim().is_empty()).then(|| self.typed.trim().to_owned())
    }
}

/// Draws the computers, and returns what the user did with one.
fn choose(ui: &mut Ui, computers: &Computers, palette: &Palette) -> Option<Pick> {
    let Computers {
        saved,
        found,
        searching,
        problem,
    } = computers;
    if saved.is_empty() && found.is_empty() {
        match problem {
            Some(problem) => explain(ui, "The list cannot be read", problem, palette),
            None => nothing(ui, *searching, palette),
        }
        return None;
    }
    if let Some(problem) = problem {
        let mut text = centered(problem, palette.trouble_ink);
        text.wrap.max_width = ui.available_width() - 2.0 * (INSET + PADDING);
        let text = ui.painter().layout_job(text);
        let room = vec2(ui.available_width(), text.size().y + 24.0);
        let (place, _) = ui.allocate_exact_size(room, Sense::hover());
        let top = place.center_top() + vec2(0.0, 12.0);
        ui.painter().galley(top, text, palette.trouble_ink);
    }
    let mut picked = None;
    for (title, computers) in [("Saved", saved), ("Found", found)] {
        if computers.is_empty() {
            continue;
        }
        let frames = list(ui, title, computers.len(), palette);
        for (computer, frame) in computers.iter().zip(frames) {
            picked = computer.show(ui, frame, palette).or(picked);
        }
    }
    if *searching {
        let (line, _) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::hover());
        looking(ui, line.center(), "Looking for more…", palette);
    }
    picked
}

/// Says in the middle that there is no computer, and what helps once all were asked.
fn nothing(ui: &mut Ui, searching: bool, palette: &Palette) {
    if searching {
        let (rect, _) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
        looking(ui, rect.center(), "Looking for computers…", palette);
        return;
    }
    let help = "A computer with OS Services, or a JetKVM, appears here once it is in the same network. \
                Or enter its name below.";
    explain(ui, "No computer found", help, palette);
}

/// Lays out `text` around its position.
fn centered(text: &str, ink: egui::Color32) -> egui::text::LayoutJob {
    let format = Face::Regular.format(TEXT, ink);
    let mut job = egui::text::LayoutJob::single_section(text.to_owned(), format);
    job.halign = egui::Align::Center;
    job
}

/// Says in the middle why there is no list, in `text` below a `title`.
fn explain(ui: &mut Ui, title: &str, text: &str, palette: &Palette) {
    let (rect, _) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
    let middle = rect.center();
    let (at, anchor) = (middle - vec2(0.0, 14.0), Align2::CENTER_BOTTOM);
    write(ui, at, anchor, title, Face::Medium, 15.0, palette.ink);
    let mut text = centered(text, palette.quiet);
    text.wrap.max_width = rect.width().min(300.0) - 2.0 * INSET;
    let text = ui.painter().layout_job(text);
    ui.painter()
        .galley(middle - vec2(0.0, 6.0), text, palette.quiet);
}

/// Writes `text` around `at`, after spokes that light up one after the other as long as this is drawn.
fn looking(ui: &Ui, at: egui::Pos2, text: &str, palette: &Palette) {
    let aside = vec2(SPOKE_END + 0.5 * BESIDE_SPOKES, 0.0);
    let anchor = Align2::CENTER_CENTER;
    let text = write(
        ui,
        at + aside,
        anchor,
        text,
        Face::Regular,
        12.0,
        palette.quiet,
    );
    let hub = pos2(text.left() - BESIDE_SPOKES - SPOKE_END, at.y);
    let time = ui.input(|input| input.time);
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a part of one turn needs no more"
    )]
    let turned = (time / TURN.as_secs_f64()).fract() as f32;
    for spoke in 0..SPOKES {
        let place = f32::from(spoke) / f32::from(SPOKES);
        // How much of a turn ago it was lit
        let ago = (turned - place).rem_euclid(1.0);
        let ink = palette.quiet.gamma_multiply(1.0 - 0.8 * ago);
        let direction = Vec2::angled((place - 0.25) * TAU);
        let ends = [SPOKE_START, SPOKE_END].map(|far| hub + far * direction);
        ui.painter().line_segment(ends, Stroke::new(1.5, ink));
    }
    ui.ctx().request_repaint_after(STEP);
}

impl Computer {
    /// Draws the computer in `frame`; returns what the user did with it.
    fn show(&self, ui: &Ui, frame: Rect, palette: &Palette) -> Option<Pick> {
        let id = Id::unique(("computer", self.row));
        let whole = frame.expand2(vec2(PADDING, 0.0));
        let response = ui.interact(whole, id, Sense::click());
        if response.gained_focus() {
            response.scroll_to_me(None);
        }
        let forget = (self.access == Access::Known).then(|| {
            let at = frame.right_center() + vec2(0.5 * (FORGET - CROSS), 0.0);
            let at = Align2::RIGHT_CENTER.anchor_size(at, vec2(FORGET, FORGET));
            ui.interact(at, id.with("forget"), Sense::click())
        });
        let forget_chosen = forget
            .as_ref()
            .is_some_and(|forget| forget.hovered() || forget.has_focus());
        let chosen = response.hovered() || response.has_focus() || forget_chosen;
        let shade = ui.ctx().animate_bool_with_time(id, chosen, 0.12);
        let highlight = whole.shrink2(vec2(4.0, 3.0));
        let fill = mix(palette.raised, palette.hovered, shade);
        ui.painter()
            .rect_filled(highlight, CornerRadius::same(7), fill);

        let ink = if self.reachable {
            palette.ink
        } else {
            palette.quiet
        };
        write_short(
            ui,
            frame.left_center(),
            &self.name,
            frame.width() * 0.68,
            ink,
        );
        match forget {
            Some(forget) if chosen => {
                cross(ui, forget.rect, forget_chosen, palette);
                if forget.clicked() {
                    return Some(Pick::Forget(self.row));
                }
            }
            _ => self.state(ui, frame, palette),
        }
        let target = || self.row;
        response.clicked().then(|| match self.access {
            Access::Unknown => Pick::Pair(target()),
            Access::Open | Access::JetKvm | Access::Known => Pick::Connect(target()),
        })
    }

    /// Writes what is worth knowing before a click, which is nothing where that connects.
    fn state(&self, ui: &Ui, frame: Rect, palette: &Palette) {
        let (state, ink) = match self.access {
            _ if !self.reachable => ("Not reachable", palette.quiet),
            Access::Unknown => ("Pair", palette.accent),
            Access::JetKvm => ("JetKVM", palette.quiet),
            Access::Open | Access::Known => return,
        };
        let (at, anchor) = (frame.right_center(), Align2::RIGHT_CENTER);
        write(ui, at, anchor, state, Face::Regular, TEXT, ink);
    }
}

/// Draws the button that forgets a computer.
fn cross(ui: &Ui, rect: Rect, chosen: bool, palette: &Palette) {
    let ink = if chosen { palette.ink } else { palette.quiet };
    let arms = Rect::from_center_size(rect.center(), vec2(CROSS, CROSS));
    let stroke = Stroke::new(1.25, ink);
    for ends in [
        [arms.left_top(), arms.right_bottom()],
        [arms.right_top(), arms.left_bottom()],
    ] {
        ui.painter().line_segment(ends, stroke);
    }
}

#[cfg(test)]
mod tests {
    use googletest::prelude::*;

    use super::*;
    use crate::picker::preview::Pages;

    /// A click on the right edge forgets a computer that this viewer knows, and is one on the computer
    /// everywhere else.
    #[gtest]
    fn only_a_known_computer_has_the_cross() {
        const ROW: RowId = RowId(7);
        for (access, x, picked) in [
            (Access::Known, 306.0, Pick::Forget(ROW)),
            (Access::Known, 150.0, Pick::Connect(ROW)),
            (Access::Open, 306.0, Pick::Connect(ROW)),
            (Access::JetKvm, 306.0, Pick::Connect(ROW)),
            (Access::Unknown, 306.0, Pick::Pair(ROW)),
        ] {
            let computers = Computers {
                saved: vec![Computer {
                    name: "office".into(),
                    row: ROW,
                    access,
                    reachable: true,
                }],
                ..Computers::default()
            };
            let mut view = View::default();
            let pick = Pages::new().click(pos2(x, 53.0), |ui| view.show(ui, &computers));
            expect_that!(pick, some(eq(&picked)), "{access:?} at {x}");
        }
    }

    /// The computers that are there can be chosen also where the list of the paired ones is broken.
    #[gtest]
    fn a_broken_list_hides_no_computer() {
        const ROW: RowId = RowId(7);
        let computers = Computers {
            found: vec![Computer {
                name: "192.0.2.77".into(),
                row: ROW,
                access: Access::JetKvm,
                reachable: true,
            }],
            problem: Some("Reading the paired computers failed.".into()),
            ..Computers::default()
        };
        let picks = (0..40).filter_map(|step: u8| {
            let mut view = View::default();
            let position = pos2(150.0, f32::from(step) * 10.0);
            Pages::new().click(position, |ui| view.show(ui, &computers))
        });
        let picks: Vec<_> = picks.collect();
        expect_that!(picks, all![not(is_empty()), each(eq(&Pick::Connect(ROW)))]);
    }
}
