//! The side window offers the computer menu and full screen where there is no menu bar.

use egui::text::{LayoutJob, TextWrapping};
use egui::{Align2, CornerRadius, Id, Rect, RectAlign, Response, Sense, Stroke, Ui, vec2};

use super::theme::{self, Face, Palette};
use super::view::{MARGIN, TEXT, after_arrow, floating, write};
use crate::computers::{ADD, Computers, DISCONNECT, Go, Known};

const NAME_HEIGHT: f32 = 30.0;
const NAME_SIZE: f32 = 15.0;

/// The space between the edges of the button and the name, and between that and the icon.
const NAME_PADDING: f32 = 8.0;
const GAP: f32 = 4.0;
const ICON: f32 = 16.0;

const MENU_WIDTH: f32 = 284.0;
const MENU_PADDING: i8 = 5;
const ROW_HEIGHT: f32 = 26.0;

/// The space before the text of a row, which the check mark is in.
const MARK_WIDTH: f32 = 24.0;

/// Height of the header in points, or zero where the menu bar offers both actions.
pub const HEADER: u16 = if cfg!(target_os = "macos") { 0 } else { 38 };

/// Draws the name of the current computer in `header`; returns what the user picked in its menu.
pub fn show(ui: &mut Ui, header: Rect, computers: &Computers, palette: &Palette) -> Option<Go> {
    let left = header.left() + MARGIN - NAME_PADDING;
    let most = header.width() - 2.0 * (MARGIN - NAME_PADDING) - NAME_HEIGHT - GAP;
    let mut name = LayoutJob::single_section(
        computers.title().to_owned(),
        Face::Medium.format(NAME_SIZE, palette.ink),
    );
    name.wrap = TextWrapping::truncate_at_width(most - 2.0 * NAME_PADDING - GAP - ICON);
    let name = ui.painter().layout_job(name);
    let width = name.size().x + 2.0 * NAME_PADDING + GAP + ICON;
    let button = Rect::from_min_size(
        egui::pos2(left, header.top() + 4.0),
        vec2(width, NAME_HEIGHT),
    );
    let response = ui.interact(button, Id::unique("computers"), Sense::click());
    if response.hovered() || response.has_focus() || egui::Popup::is_id_open(ui.ctx(), menu_id()) {
        ui.painter()
            .rect_filled(button, CornerRadius::same(8), palette.raised);
    }
    let at = button.left_center() + vec2(NAME_PADDING, -0.5 * name.size().y);
    ui.painter().galley(at, name, palette.ink);
    write(
        ui,
        button.right_center() - vec2(NAME_PADDING, 0.0),
        Align2::RIGHT_CENTER,
        theme::CHOICES,
        Face::Icon,
        ICON,
        palette.quiet,
    );
    menu(ui, &response, computers, palette)
}

/// Returns whether the user clicked the full screen button at the right edge of `header`.
///
/// The direction is part of its identity, so a press is no click if that has changed by the release.
pub fn full_screen(ui: &Ui, header: Rect, is_full: bool, palette: &Palette) -> bool {
    let side = NAME_HEIGHT;
    let right = header.right() - MARGIN + NAME_PADDING;
    let button = Rect::from_min_size(
        egui::pos2(right - side, header.top() + 4.0),
        vec2(side, side),
    );
    let response = ui.interact(button, Id::unique(("full screen", is_full)), Sense::click());
    let name = super::full_screen_label(is_full);
    let icon = if is_full {
        theme::EXIT_FULL_SCREEN
    } else {
        theme::FULL_SCREEN
    };
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
    let ink = if response.hovered() || response.has_focus() {
        ui.painter()
            .rect_filled(button, CornerRadius::same(8), palette.raised);
        palette.ink
    } else {
        palette.quiet
    };
    let (center, align) = (button.center(), Align2::CENTER_CENTER);
    write(ui, center, align, icon, Face::Icon, 18.0, ink);
    response.clicked()
}

fn menu_id() -> Id {
    Id::unique("menu of the computers")
}

/// Opens the menu below its `button` with a click on that; returns what the user picked.
fn menu(ui: &Ui, button: &Response, computers: &Computers, palette: &Palette) -> Option<Go> {
    let room = ui.ctx().content_rect().bottom() - button.rect.bottom();
    let mut picked = None;
    egui::Popup::menu(button)
        .id(menu_id())
        .align(RectAlign::BOTTOM_START)
        .frame(
            floating(palette)
                .corner_radius(10)
                .inner_margin(MENU_PADDING),
        )
        .show(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.set_width(MENU_WIDTH - 2.0 * f32::from(MENU_PADDING));
            egui::ScrollArea::vertical()
                .max_height(room - 40.0)
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                .show(ui, |ui| picked = rows(ui, computers, palette));
        });
    // egui closes it by itself only after a click.
    if picked.is_some() {
        egui::Popup::close_id(ui.ctx(), menu_id());
    }
    picked
}

/// Draws the rows of the menu, and returns what the user picked.
fn rows(ui: &mut Ui, computers: &Computers, palette: &Palette) -> Option<Go> {
    let mut picked = None;
    let mut ids = Vec::new();
    let mut row = |ui: &mut Ui, text: &str, go: Go| {
        let is_marked = matches!(&go, Go::To(identity) if computers.is_current(identity));
        // Two computers can have one name, and one can come in between while a button is held.
        let id = match &go {
            Go::To(identity) => Id::unique(("entry", identity)),
            Go::Add | Go::ToList | Go::Quit => Id::unique(("entry", text)),
        };
        if entry(ui, id, text, is_marked, palette).clicked() {
            picked = Some(go);
        }
        ids.push(id);
    };
    if let Some(Known { identity, name, .. }) = computers.unsaved() {
        row(ui, name, Go::To(identity.clone()));
        line(ui, palette);
    }
    for Known { identity, name, .. } in &computers.saved {
        row(ui, name, Go::To(identity.clone()));
    }
    if !computers.saved.is_empty() {
        line(ui, palette);
    }
    row(ui, ADD, Go::Add);
    line(ui, palette);
    row(ui, DISCONNECT, Go::ToList);
    follow_arrows(ui, &ids);
    picked
}

/// Lets the arrow keys go through the rows with these `ids`, from the first or the last one on.
fn follow_arrows(ui: &Ui, ids: &[Id]) {
    let focused = ui.memory(egui::Memory::focused);
    if let Some(id) = after_arrow(ui, ids, focused.as_ref()) {
        ui.memory_mut(|memory| {
            memory.request_focus(*id);
            // egui would go on from there by itself.
            memory.move_focus(egui::FocusDirection::None);
        });
    }
}

/// Draws a row of the menu.
fn entry(ui: &mut Ui, id: Id, text: &str, is_marked: bool, palette: &Palette) -> Response {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_HEIGHT), Sense::hover());
    let response = ui.interact(rect, id, Sense::click());
    if response.gained_focus() {
        response.scroll_to_me(None);
    }
    let ink = if response.hovered() || response.has_focus() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(6), palette.accent);
        palette.on_accent
    } else {
        palette.ink
    };
    if is_marked {
        let tick = rect.left_center() + vec2(8.0, 0.0);
        let points = [vec2(0.0, 0.5), vec2(3.0, 3.5), vec2(8.5, -3.5)].map(|to| tick + to);
        ui.painter().line(points.to_vec(), Stroke::new(1.5, ink));
    }
    let mut job = LayoutJob::single_section(text.to_owned(), Face::Regular.format(TEXT, ink));
    job.wrap = TextWrapping::truncate_at_width(rect.width() - MARK_WIDTH - 10.0);
    let text = ui.painter().layout_job(job);
    let at = rect.left_center() + vec2(MARK_WIDTH, -0.5 * text.size().y);
    ui.painter().galley(at, text, ink);
    response
}

/// Draws the line between two parts of the menu.
fn line(ui: &mut Ui, palette: &Palette) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 11.0), Sense::hover());
    ui.painter().hline(
        rect.x_range().shrink(10.0),
        rect.center().y,
        Stroke::new(1.0, palette.line),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Identity;
    use crate::picker::preview::{Pages, press};
    use egui::{Key, pos2};
    use googletest::prelude::*;

    /// Shows the menu of `computers`, open, and returns what the user picked with `keys` or a click at
    /// this height.
    fn picks(computers: &Computers, keys: &[Key], click: Option<f32>) -> Option<Go> {
        let pages = Pages::new();
        let palette = Palette::of(egui::Theme::Light);
        let header = Rect::from_min_size(egui::Pos2::ZERO, vec2(312.0, 38.0));
        let draw = |ui: &mut Ui| show(ui, header, computers, &palette);
        let mut picked = pages.click(pos2(40.0, 19.0), draw);
        for key in keys {
            picked = pages.show(vec![press(*key)], draw).or(picked);
            picked = pages.show(vec![], draw).or(picked);
        }
        if let Some(y) = click {
            picked = pages.click(pos2(100.0, y), draw).or(picked);
        }
        let is_open = pages.show(vec![], |ui| {
            Some(egui::Popup::is_id_open(ui.ctx(), menu_id()))
        });
        expect_that!(is_open, some(eq(false)), "after {keys:?} {click:?}");
        picked
    }

    /// The menu leads to every computer, to the way to more of them, and out.
    #[gtest]
    fn the_menu_leads_to_the_others() {
        use Key::{ArrowDown, ArrowUp, Enter};

        let computers = Computers::for_test(&["attic", "office"], "office");
        let [attic, office] =
            ["attic", "office"].map(|name| Go::To(Identity::Address(name.into())));
        for (keys, picked) in [
            (&[ArrowDown, Enter][..], Some(attic.clone())),
            (&[ArrowDown, ArrowDown, Enter], Some(office.clone())),
            (&[ArrowUp, Enter], Some(Go::ToList)),
            (&[ArrowUp, ArrowUp, Enter], Some(Go::Add)),
        ] {
            expect_that!(picks(&computers, keys, None), eq(&picked), "{keys:?}");
        }
        expect_that!(picks(&computers, &[], Some(55.0)), some(eq(&attic)));

        // The address that the user typed stands above the saved ones.
        let typed = Computers::for_test(&["attic"], "192.0.2.90");
        let current = Go::To(Identity::Address("192.0.2.90".into()));
        expect_that!(picks(&typed, &[ArrowDown, Enter], None), some(eq(&current)));
        let second = picks(&typed, &[ArrowDown, ArrowDown, Enter], None);
        expect_that!(second, some(eq(&attic)));
    }

    /// A press on one computer picks that one, also where another has come to its place by the release.
    #[gtest]
    fn a_press_stays_with_its_computer() {
        let pages = Pages::new();
        let palette = Palette::of(egui::Theme::Light);
        let header = Rect::from_min_size(egui::Pos2::ZERO, vec2(312.0, 38.0));
        let button = |pressed| egui::Event::PointerButton {
            pos: pos2(100.0, 55.0),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let before = Computers::for_test(&["office", "studio"], "studio");
        let after = Computers::for_test(&["attic", "office", "studio"], "studio");
        let show = |events, computers: &Computers| {
            pages.show(events, |ui| super::show(ui, header, computers, &palette))
        };
        pages.click(pos2(40.0, 19.0), |ui| {
            super::show(ui, header, &before, &palette)
        });
        show(vec![egui::Event::PointerMoved(pos2(100.0, 55.0))], &before);
        expect_that!(show(vec![button(true)], &before), none());
        show(vec![], &after);
        let [_, office, _] = &*after.saved else {
            return;
        };
        let picked = Go::To(office.identity.clone());
        expect_that!(show(vec![button(false)], &after), some(eq(&picked)));
    }

    /// The button at the right edge is for full screen, beside a name that fills the rest.
    #[gtest]
    fn the_button_beside_the_name_is_for_full_screen() {
        let pages = Pages::new();
        let palette = Palette::of(egui::Theme::Light);
        let header = Rect::from_min_size(egui::Pos2::ZERO, vec2(312.0, 38.0));
        let long = "a computer with a name wider than the whole header";
        let computers = Computers::for_test(&[long], long);
        for (x, clicked) in [(285.0, true), (240.0, false)] {
            let draw = |ui: &mut Ui| {
                show(ui, header, &computers, &palette);
                full_screen(ui, header, false, &palette).then_some(())
            };
            expect_that!(
                pages.click(pos2(x, 19.0), draw).is_some(),
                eq(clicked),
                "at {x}"
            );
        }
    }
}
