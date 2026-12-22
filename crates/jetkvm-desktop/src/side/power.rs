//! The Power tab: the target's power controls and the machines to wake.

use egui::{Align2, Id, Rect, Sense, Ui, pos2, vec2};
use jetkvm_desktop_client::power::{Action as PowerAction, Offer};

use super::snapshot::{Action, Snapshot};
use super::theme::{self, Face, Palette};
use super::view::{MARGIN, TEXT, button, fade, write};

const TILE_HEIGHT: f32 = 58.0;
const TILE_GAP: f32 = 8.0;

/// A power action as a tile: its place in the row, its icon and its name.
fn tile(offer: &Offer) -> Option<(u8, &'static str, &'static str)> {
    match offer.action() {
        PowerAction::PowerButton => Some((0, theme::POWER, "Power")),
        PowerAction::Reset => Some((1, theme::RESET, "Reset")),
        PowerAction::ForceOff => Some((2, theme::FORCE_OFF, "Force Off")),
        PowerAction::DcOn => Some((0, theme::POWER, "Power On")),
        PowerAction::DcOff => Some((1, theme::FORCE_OFF, "Power Off")),
        PowerAction::Wake(_) => None,
    }
}

pub fn show(ui: &mut Ui, snapshot: &Snapshot, palette: &Palette, actions: &mut Vec<Action>) {
    let controls = &snapshot.machine;
    let Some(offers) = &controls.offers else {
        heading(ui, &snapshot.address, "", palette);
        note(ui, "Waiting for the JetKVM.", palette);
        return;
    };
    let mut tiles: Vec<_> = offers
        .iter()
        .filter_map(|offer| tile(offer).map(|tile| (tile, offer)))
        .collect();
    tiles.sort_by_key(|((place, _, _), _)| *place);

    heading(ui, &snapshot.address, controls.state, palette);
    if tiles.is_empty() {
        note(
            ui,
            "No ATX or DC power extension is connected to the JetKVM.",
            palette,
        );
    } else {
        ui.add_space(12.0);
        let (row, _) =
            ui.allocate_exact_size(vec2(ui.available_width(), TILE_HEIGHT), Sense::hover());
        let row = row.shrink2(vec2(MARGIN, 0.0));
        let width = (row.width() - 2.0 * TILE_GAP) / 3.0;
        let mut left = row.left();
        for ((place, icon, name), offer) in tiles {
            let rect = Rect::from_min_size(pos2(left, row.top()), vec2(width, TILE_HEIGHT));
            left += width + TILE_GAP;
            if button(ui, rect, Id::unique(name), 10, controls.enabled, palette).clicked() {
                actions.push(Action::Ask(offer.clone()));
            }
            // The power button shows whether the target is on, as the words above it do.
            let ink = match controls.power {
                Some(true) if place == 0 => palette.lit,
                Some(false) if place == 0 => palette.quiet,
                _ => palette.ink,
            };
            let center = rect.center();
            write(
                ui,
                center - vec2(0.0, 11.0),
                Align2::CENTER_CENTER,
                icon,
                Face::Icon,
                18.0,
                fade(ink, controls.enabled),
            );
            write(
                ui,
                center + vec2(0.0, 11.0),
                Align2::CENTER_CENTER,
                name,
                Face::Regular,
                12.0,
                fade(palette.ink, controls.enabled),
            );
        }
    }
    if let Some(last) = &controls.last {
        note(ui, last, palette);
    }

    let machines = offers.iter().filter_map(|offer| match offer.action() {
        PowerAction::Wake(device) => Some((offer, device)),
        _ => None,
    });
    let mut first = true;
    for (offer, device) in machines {
        if std::mem::take(&mut first) {
            ui.add_space(22.0);
            heading(ui, "Wake-on-LAN", "", palette);
        }
        ui.add_space(8.0);
        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
        let row = row.shrink2(vec2(MARGIN, 0.0));
        write(
            ui,
            row.left_center(),
            Align2::LEFT_CENTER,
            &device.name,
            Face::Regular,
            TEXT,
            palette.quiet,
        );
        let wake = Rect::from_min_max(pos2(row.right() - 55.0, row.top()), row.max);
        let id = Id::unique(("wake", &device.mac_address));
        if button(ui, wake, id, 7, controls.enabled, palette).clicked() {
            actions.push(Action::Ask(offer.clone()));
        }
        write(
            ui,
            wake.center(),
            Align2::CENTER_CENTER,
            "Wake",
            Face::Regular,
            12.0,
            fade(palette.ink, controls.enabled),
        );
    }
}

/// A heading with its state at the right edge.
fn heading(ui: &mut Ui, title: &str, state: &str, palette: &Palette) {
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
    let row = row.shrink2(vec2(MARGIN, 0.0));
    write(
        ui,
        row.left_bottom(),
        Align2::LEFT_BOTTOM,
        title,
        Face::Medium,
        TEXT,
        palette.ink,
    );
    write(
        ui,
        row.right_bottom(),
        Align2::RIGHT_BOTTOM,
        state,
        Face::Regular,
        TEXT,
        palette.quiet,
    );
}

fn note(ui: &mut Ui, text: &str, palette: &Palette) {
    egui::Frame::new()
        .inner_margin(egui::Margin::symmetric(22, 8))
        .show(ui, |ui| {
            let job = egui::text::LayoutJob::single_section(
                text.to_owned(),
                Face::Regular.format(12.0, palette.quiet),
            );
            ui.add(egui::Label::new(job).selectable(false).wrap());
        });
}
