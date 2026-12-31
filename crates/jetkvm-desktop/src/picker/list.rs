//! The list of the computers there are to connect to, and the field for the address of another.

use std::f32::consts::TAU;
use std::sync::Arc;
use std::time::Duration;

use egui::{Align2, CornerRadius, Id, Key, Rect, Sense, Stroke, Ui, Vec2, pos2, vec2};

use crate::side::theme::{Face, Palette, mix};
use crate::side::view::{INSET, PADDING, TEXT, after_arrow, announce, list, write, write_short};

/// The height of the part with the field for an address, below the computers.
const FOOTER_HEIGHT: f32 = 68.0;

/// What the app says of a computer that does not answer.
pub const NOT_REACHABLE: &str = "Not reachable";

/// The corners of a group of computers, as [`list`] draws them.
const GROUP_RADIUS: u8 = 10;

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
    /// The one that was connected last, where it is none of the others.
    pub recent: Option<Computer>,
    /// Those that the user or a code made known to this viewer.
    pub saved: Vec<Computer>,
    /// What was found besides.
    pub found: Vec<Computer>,
    /// Whether the first search is under way.
    pub searching: bool,
    /// Whether they are for the menu of the computers, which has the others.
    pub adds: bool,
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
    pub(super) report: Option<Arc<super::Report>>,
    /// What is wrong with the last one.
    pub problem: Option<String>,
    /// What of that the list has scrolled to.
    pub shown: Option<String>,
    /// The computer that Enter chooses, or none for what the field says.
    ///
    /// What the user did last decides: typing, an arrow key, or the Tab key, which gives a computer the
    /// keyboard.
    pub chosen: Option<RowId>,
}

impl View {
    /// Draws the list in the whole window, and returns what the user did in it.
    pub fn show(&mut self, ui: &mut Ui, computers: &Computers) -> Option<Pick> {
        let palette = Palette::of(ui.ctx().theme());
        let window = ui.max_rect();
        ui.painter()
            .rect_filled(window, CornerRadius::ZERO, palette.surface);
        let (above, footer) = window.split_top_bottom_at_y(window.bottom() - FOOTER_HEIGHT);
        let moved = self.choose(ui, computers);
        let chosen = self.chosen.map(|row| Chosen { row, moved });
        let mut picked = None;
        ui.scope_builder(egui::UiBuilder::new().max_rect(above), |ui| {
            ui.set_clip_rect(above);
            egui::ScrollArea::vertical()
                .auto_shrink(false)
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                .show(ui, |ui| {
                    if let Some(report) = &self.report {
                        trouble(ui, "Unfinished work", report.text(), &palette);
                    }
                    // What is wrong with the address scrolls with the list, as it can take many lines.
                    if let Some(problem) = &self.problem {
                        let place = trouble(ui, "Cannot connect", problem, &palette);
                        if self.shown.as_ref() != Some(problem) {
                            ui.scroll_to_rect(place, Some(egui::Align::TOP));
                        }
                    }
                    self.shown.clone_from(&self.problem);
                    picked = show(ui, computers, chosen, &palette);
                });
        });
        let focused = ui.memory(egui::Memory::focused);
        let mut rows = computers.rows().map(|computer| computer.row);
        let focused = rows.find(|row| {
            let id = row_id(*row);
            focused.is_some_and(|focused| focused == id || focused == forget_id(id))
        });
        self.chosen = focused.or(self.chosen);
        let entered = self.address(ui, footer, &palette);
        picked.or_else(|| {
            let text = entered?;
            let mut rows = computers.rows();
            match rows.find(|computer| Some(computer.row) == self.chosen) {
                Some(chosen) => Some(chosen.pick()),
                None => (!text.trim().is_empty()).then_some(Pick::Typed(text)),
            }
        })
    }

    /// Lets the arrow keys go from one computer to the next; returns whether they did.
    fn choose(&mut self, ui: &Ui, computers: &Computers) -> bool {
        let rows: Vec<_> = computers.rows().map(|computer| computer.row).collect();
        let Some(row) = after_arrow(ui, &rows, self.chosen.as_ref()) else {
            return false;
        };
        self.chosen = Some(*row);
        // The field has the keyboard, also where the Tab key had given it to a computer.
        ui.memory_mut(|memory| {
            memory.request_focus(field_id());
            memory.move_focus(egui::FocusDirection::None);
        });
        true
    }

    /// Draws the field for a name or an address in `footer`; returns what is in it once the user pressed
    /// Enter.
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
            write_short(
                ui,
                at,
                Align2::LEFT_CENTER,
                "Name or address",
                inside.width(),
                ink,
            );
            // The caret stands before these words, where one on their edge would touch them.
            inside.min.x -= 3.0;
        }
        let field = egui::TextEdit::singleline(&mut self.typed)
            .id(field_id())
            .frame(egui::Frame::NONE)
            .font(egui::FontId::proportional(TEXT))
            .text_color(palette.ink)
            .align(Align2::LEFT_CENTER);
        let response = ui
            .new_child(egui::UiBuilder::new().max_rect(inside))
            .add_sized(inside.size(), field);
        ui.ctx()
            .accesskit_node_builder(response.id, |node| node.set_label("Name or address"));
        if response.changed() {
            self.report.take_if(|report| report.is_shown());
            self.problem = None;
            self.chosen = None;
        }
        let entered = response.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter));
        // It has the keyboard unless Tab gave that to a computer, so one can type at any time.
        if ui.memory(|memory| memory.focused().is_none()) {
            response.request_focus();
        }
        entered.then(|| self.typed.clone())
    }
}

fn field_id() -> Id {
    Id::unique("address")
}

fn row_id(row: RowId) -> Id {
    Id::unique(("computer", row))
}

/// Returns the ID of the cross in the row with this `id`.
fn forget_id(id: Id) -> Id {
    id.with("forget")
}

/// The computer that the arrow keys chose, and whether they just did.
#[derive(Debug, Clone, Copy)]
struct Chosen {
    row: RowId,
    moved: bool,
}

impl Computers {
    /// Returns them without those that the menu of the computers has.
    pub fn without_known(self) -> Self {
        Self {
            recent: None,
            saved: Vec::new(),
            adds: true,
            ..self
        }
    }

    /// Returns all of them, from the top to the bottom.
    fn rows(&self) -> impl Iterator<Item = &Computer> {
        self.recent.iter().chain(&self.saved).chain(&self.found)
    }
}

/// Draws the computers, and returns what the user did with one.
fn show(
    ui: &mut Ui,
    computers: &Computers,
    chosen: Option<Chosen>,
    palette: &Palette,
) -> Option<Pick> {
    let Computers {
        recent,
        saved,
        found,
        searching,
        problem,
        ..
    } = computers;
    if computers.rows().next().is_none() {
        match problem {
            Some(problem) => explain(ui, "The list cannot be read", problem, palette),
            None => nothing(ui, computers, palette),
        }
        return None;
    }
    if let Some(problem) = problem {
        trouble(ui, "Some computers are missing", problem, palette);
    }
    let mut picked = None;
    for (title, computers) in [
        ("Recent", recent.as_slice()),
        ("Saved", saved),
        ("Found", found),
    ] {
        if computers.is_empty() {
            continue;
        }
        let frames = list(ui, title, computers.len(), palette);
        for (index, (computer, frame)) in computers.iter().zip(frames).enumerate() {
            let place = Place {
                frame,
                is_first: index == 0,
                is_last: index + 1 == computers.len(),
            };
            let chosen = chosen.filter(|chosen| chosen.row == computer.row);
            picked = computer.show(ui, place, chosen, palette).or(picked);
        }
    }
    if *searching {
        let (_, line) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::hover());
        looking(ui, &line, "Looking for more…", palette);
    }
    picked
}

/// Says in the middle that there is no computer, and what helps once all were asked.
fn nothing(ui: &mut Ui, computers: &Computers, palette: &Palette) {
    if computers.searching {
        let (_, area) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
        looking(ui, &area, "Looking for computers…", palette);
        return;
    }
    let help = "A computer with OS Services, or a JetKVM, appears here once it is in the same network. \
                Or enter its name below.";
    let title = if computers.adds {
        "No other computer found"
    } else {
        "No computer found"
    };
    explain(ui, title, help, palette);
}

/// Lays out `text` around its position.
fn centered(text: &str, ink: egui::Color32) -> egui::text::LayoutJob {
    let format = Face::Regular.format(TEXT, ink);
    let mut job = egui::text::LayoutJob::single_section(text.to_owned(), format);
    job.halign = egui::Align::Center;
    job
}

/// Says above the computers what is wrong, in as many lines as it takes, and returns where.
fn trouble(ui: &mut Ui, summary: &'static str, problem: &str, palette: &Palette) -> Rect {
    let mut text = centered(problem, palette.trouble_ink);
    text.wrap.max_width = ui.available_width() - 2.0 * (INSET + PADDING);
    let text = ui.painter().layout_job(text);
    let room = vec2(ui.available_width(), text.size().y + 24.0);
    let (place, response) = ui.allocate_exact_size(room, Sense::hover());
    announce(ui, place, Id::unique(summary), summary);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, problem));
    let top = place.center_top() + vec2(0.0, 12.0);
    ui.painter().galley(top, text, palette.trouble_ink);
    place
}

/// Says in the middle why there is no list, in `text` below a `title`.
fn explain(ui: &mut Ui, title: &str, text: &str, palette: &Palette) {
    let (rect, response) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::Role::Label, true, format!("{title}. {text}"))
    });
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
fn looking(ui: &Ui, area: &egui::Response, text: &str, palette: &Palette) {
    area.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, text));
    let at = area.rect.center();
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

/// Where a computer stands in its group.
#[derive(Debug, Clone, Copy)]
struct Place {
    frame: Rect,
    is_first: bool,
    is_last: bool,
}

impl Place {
    /// Fills it to the edges of the group, whose corners are round.
    fn fill(&self, ui: &Ui, color: egui::Color32) {
        let corner = |is_outer| if is_outer { GROUP_RADIUS } else { 0 };
        let (top, bottom) = (corner(self.is_first), corner(self.is_last));
        let radius = CornerRadius {
            nw: top,
            ne: top,
            sw: bottom,
            se: bottom,
        };
        // Over the lines between it and its neighbours
        let mut whole = self.frame.expand2(vec2(PADDING, 0.0));
        if !self.is_first {
            whole.min.y -= 0.5;
        }
        if !self.is_last {
            whole.max.y += 0.5;
        }
        ui.painter().rect_filled(whole, radius, color);
    }
}

impl Computer {
    /// Returns what a click on it is.
    fn pick(&self) -> Pick {
        match self.access {
            Access::Unknown => Pick::Pair(self.row),
            Access::Open | Access::JetKvm | Access::Known => Pick::Connect(self.row),
        }
    }

    /// Draws the computer in its `place`, on the accent's color if it is the `chosen` one; returns what
    /// the user did with it.
    fn show(
        &self,
        ui: &Ui,
        place: Place,
        chosen: Option<Chosen>,
        palette: &Palette,
    ) -> Option<Pick> {
        let Place { frame, .. } = place;
        let id = row_id(self.row);
        let whole = frame.expand2(vec2(PADDING, 0.0));
        let response = ui.interact(whole, id, Sense::click());
        ui.ctx().accesskit_node_builder(id, |node| {
            let action = if self.access == Access::Unknown {
                "Pair with"
            } else {
                "Connect to"
            };
            node.set_role(egui::Role::Button);
            node.set_label(format!("{action} {}", self.name));
            if chosen.is_some() {
                node.set_aria_current(egui::accesskit::AriaCurrent::True);
            }
            if !self.reachable {
                node.set_description(NOT_REACHABLE);
            } else if self.access == Access::JetKvm {
                node.set_description("JetKVM");
            }
        });
        if response.gained_focus() || chosen.is_some_and(|chosen| chosen.moved) {
            response.scroll_to_me(None);
        }
        let palette = &if chosen.is_some() {
            place.fill(ui, palette.accent);
            on_accent(palette)
        } else {
            *palette
        };
        let forget = (self.access == Access::Known).then(|| {
            let at = frame.right_center() + vec2(0.5 * (FORGET - CROSS), 0.0);
            let at = Align2::RIGHT_CENTER.anchor_size(at, vec2(FORGET, FORGET));
            let response = ui.interact(at, forget_id(id), Sense::click());
            response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::Role::Button, true, format!("Forget {}", self.name))
            });
            response
        });
        let forget_chosen = forget
            .as_ref()
            .is_some_and(|forget| forget.hovered() || forget.has_focus());
        let pointed_at = response.hovered() || response.has_focus() || forget_chosen;
        let shade = ui.ctx().animate_bool_with_time(id, pointed_at, 0.12);
        if chosen.is_none() {
            let highlight = whole.shrink2(vec2(4.0, 3.0));
            let fill = mix(palette.raised, palette.hovered, shade);
            ui.painter()
                .rect_filled(highlight, CornerRadius::same(7), fill);
        }

        let ink = if self.reachable {
            palette.ink
        } else {
            palette.quiet
        };
        write_short(
            ui,
            frame.left_center(),
            Align2::LEFT_CENTER,
            &self.name,
            frame.width() * 0.68,
            ink,
        );
        if let Some(forget) = &forget
            && pointed_at
        {
            cross(ui, forget.rect, forget_chosen, palette);
        } else {
            self.state(ui, frame, palette);
        }
        if forget.is_some_and(|forget| forget.clicked()) {
            return Some(Pick::Forget(self.row));
        }
        response.clicked().then(|| self.pick())
    }

    /// Writes what is worth knowing before a click, which is nothing where that connects.
    fn state(&self, ui: &Ui, frame: Rect, palette: &Palette) {
        let (state, ink) = match self.access {
            _ if !self.reachable => (NOT_REACHABLE, palette.quiet),
            Access::Unknown => ("Pair", palette.accent),
            Access::JetKvm => ("JetKVM", palette.quiet),
            Access::Open | Access::Known => return,
        };
        let (at, anchor) = (frame.right_center(), Align2::RIGHT_CENTER);
        write(ui, at, anchor, state, Face::Regular, TEXT, ink);
    }
}

/// The colors for what stands on the accent's.
fn on_accent(palette: &Palette) -> Palette {
    Palette {
        ink: palette.on_accent,
        quiet: palette.on_accent.gamma_multiply(0.75),
        accent: palette.on_accent.gamma_multiply(0.75),
        ..*palette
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
    use crate::picker::preview::{Pages, press};

    #[gtest]
    fn a_reader_can_forget_a_computer_without_pointing_at_it() -> googletest::Result<()> {
        use egui::accesskit::{Action, ActionRequest, Role, TreeId};

        let saved = RowId(1);
        let computers = Computers {
            saved: vec![Computer {
                name: "Desktop".into(),
                row: saved,
                access: Access::Known,
                reachable: true,
            }],
            found: vec![Computer {
                name: "Laptop".into(),
                row: RowId(2),
                access: Access::Unknown,
                reachable: true,
            }],
            ..Computers::default()
        };
        let context = egui::Context::default();
        crate::side::theme::dress(&context);
        let mut view = View {
            problem: Some("Two computers match the address you entered.".into()),
            chosen: Some(saved),
            ..View::default()
        };
        let mut draw = |events| {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(340.0, 480.0))),
                events,
                ..egui::RawInput::default()
            };
            let mut pick = None;
            let mut output = context.run_ui(input, |ui| {
                pick = view.show(ui, &computers).or(pick.take());
            });
            output.textures_delta.clear();
            (output.platform_output.accesskit_update, pick)
        };
        let (without_reader, _) = draw(vec![]);
        expect_that!(without_reader, none());
        context.enable_accesskit();
        let (tree, _) = draw(vec![]);
        let tree = tree.or_fail()?;
        let named = |role, name| {
            tree.nodes
                .iter()
                .find(|(_, node)| node.role() == role && node.label() == Some(name))
        };
        let (field, _) = named(Role::TextInput, "Name or address").or_fail()?;
        expect_that!(tree.focus, eq(*field));
        for name in ["Connect to Desktop", "Pair with Laptop"] {
            let (_, button) = named(Role::Button, name).or_fail()?;
            expect_that!(button.supports_action(Action::Click), eq(true));
            expect_that!(button.is_selected(), none());
        }
        let (_, status) = named(Role::Status, "Cannot connect").or_fail()?;
        expect_that!(status.live(), some(eq(egui::accesskit::Live::Polite)));
        let (_, details) = tree
            .nodes
            .iter()
            .find(|(_, node)| node.value() == Some("Two computers match the address you entered."))
            .or_fail()?;
        expect_that!(details.live(), none());
        let (forget, _) = named(Role::Button, "Forget Desktop").or_fail()?;
        let click = egui::Event::AccessKitActionRequest(ActionRequest {
            action: Action::Click,
            target_tree: TreeId::ROOT,
            target_node: *forget,
            data: None,
        });
        let (_, pick) = draw(vec![click]);
        expect_that!(pick, some(eq(&Pick::Forget(saved))));
        Ok(())
    }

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

    fn row(name: &str, row: u32, access: Access) -> Computer {
        Computer {
            name: name.into(),
            row: RowId(row),
            access,
            reachable: true,
        }
    }

    /// The arrow keys go through all the groups and stop at both ends, and Enter does what a click on the
    /// chosen computer does.
    #[gtest]
    fn the_keyboard_chooses_a_computer() {
        use Key::{ArrowDown, ArrowUp, Enter, Tab};

        let computers = Computers {
            recent: Some(row("192.0.2.90", 1, Access::Open)),
            saved: vec![row("office", 2, Access::Known)],
            found: vec![row("living-room", 3, Access::Unknown)],
            ..Computers::default()
        };
        let office = Some(RowId(2));
        for (chosen, keys, picked) in [
            (office, &[Enter][..], Some(Pick::Connect(RowId(2)))),
            (office, &[ArrowDown, Enter], Some(Pick::Pair(RowId(3)))),
            (
                office,
                &[ArrowDown, ArrowDown, Enter],
                Some(Pick::Pair(RowId(3))),
            ),
            (
                office,
                &[ArrowUp, ArrowUp, Enter],
                Some(Pick::Connect(RowId(1))),
            ),
            (None, &[ArrowDown, Enter], Some(Pick::Connect(RowId(1)))),
            (None, &[ArrowUp, Enter], Some(Pick::Pair(RowId(3)))),
            (None, &[Enter], None),
        ] {
            let pages = Pages::new();
            let mut view = View {
                chosen,
                ..View::default()
            };
            let mut show = |events| pages.show(events, |ui| view.show(ui, &computers));
            // The field gets the keyboard in the first frame.
            show(vec![]);
            let picks = keys.iter().filter_map(|key| show(vec![press(*key)]));
            expect_that!(picks.last(), eq(&picked), "{chosen:?} {keys:?}");
        }

        // What the user did last counts, whatever the field says.
        let attic = || egui::Event::Text("attic".into());
        let typed = Some(Pick::Typed("attic".into()));
        for (events, picked) in [
            (vec![attic()], typed.clone()),
            (
                vec![attic(), press(ArrowDown)],
                Some(Pick::Connect(RowId(1))),
            ),
            (vec![press(ArrowDown), attic()], typed),
            (vec![attic(), press(Tab)], Some(Pick::Connect(RowId(1)))),
            (
                vec![attic(), press(Tab), press(ArrowDown)],
                Some(Pick::Connect(RowId(2))),
            ),
        ] {
            let pages = Pages::new();
            let mut view = View {
                chosen: office,
                ..View::default()
            };
            let mut show = |events| pages.show(events, |ui| view.show(ui, &computers));
            show(vec![]);
            for event in &events {
                show(vec![event.clone()]);
                show(vec![]);
            }
            expect_that!(show(vec![press(Enter)]), eq(&picked), "{events:?}");
        }
    }

    #[gtest]
    fn forgetting_a_different_computer_keeps_the_recent_one_selected() {
        let pages = Pages::new();
        let mut computers = Computers {
            recent: Some(row("recent", 1, Access::Open)),
            saved: vec![row("saved", 2, Access::Known)],
            ..Computers::default()
        };
        let mut view = View {
            chosen: Some(RowId(1)),
            ..View::default()
        };
        let pick = pages.click(pos2(306.0, 125.0), |ui| view.show(ui, &computers));
        expect_that!(pick, some(eq(&Pick::Forget(RowId(2)))));
        computers.saved.clear();
        pages.show(vec![], |ui| view.show(ui, &computers));
        let pick = pages.show(vec![press(Key::Enter)], |ui| view.show(ui, &computers));
        expect_that!(pick, some(eq(&Pick::Connect(RowId(1)))));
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
