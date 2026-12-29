//! The Power tab shows the controls of the computer and of its JetKVM.

use egui::text::LayoutJob;
use egui::{Align2, Id, Rect, Sense, Ui, pos2, vec2};
use jetkvm_desktop_client::power::{Action as PowerAction, Offer};

use super::snapshot::{Action, Snapshot};
use super::theme::{self, Face, Palette};
use super::view::{MARGIN, TEXT, button, fade, write};
use crate::machine::{Direct, Offer as Choice};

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
    if let Some(direct) = controls.direct {
        heading(ui, snapshot.computers.title(), "", palette);
        let mut offers = direct.offers().peekable();
        if offers.peek().is_some() {
            ui.add_space(12.0);
            let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::hover());
            let row = row.shrink2(vec2(MARGIN, 0.0));
            let width = (row.width() - 2.0 * TILE_GAP) / 3.0;
            let mut left = row.left();
            for offer in offers {
                let rect = Rect::from_min_size(pos2(left, row.top()), vec2(width, row.height()));
                left += width + TILE_GAP;
                let label = offer.label();
                let id = Id::unique(&label);
                if button(ui, rect, id, &label, 10, controls.enabled, palette).clicked() {
                    actions.push(Action::Ask(offer));
                }
                write(
                    ui,
                    rect.center(),
                    Align2::CENTER_CENTER,
                    &label,
                    Face::Regular,
                    12.0,
                    fade(palette.ink, controls.enabled),
                );
            }
        }
        let hint = match direct {
            Direct::Connected(Some(_)) => {
                "After sleep, choose Wake here if the computer allows Wake-on-LAN."
            }
            Direct::Disconnected(Some(_)) => "The computer needs Wake-on-LAN turned on.",
            _ => {
                "Wake needs a local connection. Over Tailscale, an awake computer on the same network as the sleeping one must send the packet."
            }
        };
        note(ui, hint, palette);
    }
    if snapshot.has_jetkvm {
        hardware(ui, snapshot, palette, actions);
    }
    if let Some(last) = &controls.last {
        note(ui, last, palette);
    }
}

fn hardware(ui: &mut Ui, snapshot: &Snapshot, palette: &Palette, actions: &mut Vec<Action>) {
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
            let id = Id::unique(name);
            if button(ui, rect, id, name, 10, controls.enabled, palette).clicked() {
                actions.push(Action::Ask(Choice::JetKvm(offer.clone())));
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
    let machines = offers.iter().filter_map(|offer| match offer.action() {
        PowerAction::Wake(device) => Some((offer, device)),
        _ => None,
    });
    for (index, (offer, device)) in machines.enumerate() {
        if index == 0 {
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
        let id = Id::unique(("wake", index));
        let label = format_args!("Wake {}", device.name);
        if button(ui, wake, id, label, 7, controls.enabled, palette).clicked() {
            actions.push(Action::Ask(Choice::JetKvm(offer.clone())));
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
    let state = ui.painter().layout_job(LayoutJob::single_section(
        state.to_owned(),
        Face::Regular.format(TEXT, palette.quiet),
    ));
    let mut job =
        LayoutJob::single_section(title.to_owned(), Face::Medium.format(TEXT, palette.ink));
    job.wrap.max_width = ui.available_width() - 2.0 * MARGIN - state.size().x - TILE_GAP;
    let title = ui.painter().layout_job(job);
    let size = vec2(ui.available_width(), title.size().y.max(26.0));
    let (row, response) = ui.allocate_exact_size(size, Sense::hover());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::Role::Heading,
            true,
            format!("{} {}", title.text(), state.text()).trim_end(),
        )
    });
    let row = row.shrink2(vec2(MARGIN, 0.0));
    ui.painter().galley(
        row.left_bottom() - vec2(0.0, title.size().y),
        title,
        palette.ink,
    );
    ui.painter()
        .galley(row.right_bottom() - state.size(), state, palette.quiet);
}

fn note(ui: &mut Ui, text: &str, palette: &Palette) {
    egui::Frame::new()
        .inner_margin(egui::Margin::symmetric(22, 8))
        .show(ui, |ui| {
            let job = LayoutJob::single_section(
                text.to_owned(),
                Face::Regular.format(12.0, palette.quiet),
            );
            ui.add(egui::Label::new(job).selectable(false).wrap());
        });
}
