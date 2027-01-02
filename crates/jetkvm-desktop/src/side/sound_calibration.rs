//! The test in the panel with the TVs that says how far one puts its sound behind its picture.

use egui::{Align2, Id, Rect, Ui, vec2};
use jetkvm_desktop_cast::Playing;
use jetkvm_desktop_cast_calibration::SoundLag;

use super::snapshot::{Action, Setting, Snapshot};
use super::theme::{Face, Palette};
use super::view::{TEXT, button, link, note, read, rows, write, write_short};
use crate::config::{self, TvSoundLag};

/// How many milliseconds a press moves the beep.
const STEP: i16 = 10;

/// Shows the test below the list of the TVs, for the one that is `playing`.
pub fn show(
    ui: &mut Ui,
    playing: &Playing,
    snapshot: &Snapshot,
    palette: &Palette,
    actions: &mut Vec<Action>,
) {
    let (tv, beep) = (&playing.tv, snapshot.beep);
    ui.add_space(8.0);
    if !playing.is_test {
        for row in rows(ui, 1, palette) {
            name(ui, row, "Sound calibration", palette);
            if offer(ui, row, "Start", palette) {
                actions.push(Action::TestTv(tv.clone()));
            }
        }
        note(
            ui,
            "Flashes and beeps on the TV, to find out how late its sound is.",
            palette,
        );
        return;
    }
    let lines = config::sound_lag_lines(&tv.name, beep);
    let mut rows = rows(ui, 4, palette).into_iter();
    if let Some(row) = rows.next() {
        name(ui, row, "Sound calibration", palette);
        if offer(ui, row, "End", palette) {
            actions.push(Action::PlayOnTv(tv.clone()));
        }
    }
    if let Some(row) = rows.next() {
        name(ui, row, "Late by", palette);
        actions.extend(steps(ui, row, beep, palette).map(Action::MoveBeep));
    }
    if let Some(row) = rows.next() {
        name(ui, row, "Save to settings", palette);
        if snapshot.sound_lag == Some(beep) && snapshot.settings_unsaved.is_none() {
            read(ui, row, "saved", || "Save to settings, Saved");
            let (at, align) = (row.right_center(), Align2::RIGHT_CENTER);
            write_short(ui, at, align, "Saved", row.width() * 0.3, palette.quiet);
        } else if offer(ui, row, "Save", palette) {
            actions.push(Action::Change(Setting::SoundLag(TvSoundLag {
                tv: tv.name.clone(),
                sound_lag: beep,
            })));
        }
    }
    if let Some(row) = rows.next() {
        name(ui, row, "Lines for a settings file", palette);
        if offer(ui, row, "Copy", palette) {
            ui.ctx().copy_text(lines.clone());
        }
    }
    if let Some(unsaved) = &snapshot.settings_unsaved {
        note(ui, &format!("It is not saved in {unsaved}."), palette);
    }
    note(
        ui,
        "Press − or + until each beep comes with its flash, and then Save.",
        palette,
    );
    if cfg!(feature = "calibration") {
        note(
            ui,
            "Or film it: set your phone to 60 fps, have the whole TV in the picture, and hold still for 20 seconds. \
             Then run jetkvm-desktop measure-tv with the video.",
            palette,
        );
    }
}

/// Draws − and + with the number between them at the right edge of `row`; returns what a press makes of it.
fn steps(ui: &Ui, row: Rect, now: SoundLag, palette: &Palette) -> Option<SoundLag> {
    let size = vec2(28.0, 24.0);
    let more = Align2::RIGHT_CENTER.anchor_size(row.right_center(), size);
    let less = more.translate(vec2(-100.0, 0.0));
    let middle = more.center().lerp(less.center(), 0.5);
    let text = format!("{now} ms");
    write(
        ui,
        middle,
        Align2::CENTER_CENTER,
        &text,
        Face::Regular,
        TEXT,
        palette.ink,
    );
    read(
        ui,
        Rect::from_center_size(middle, size),
        "sound lag",
        || text.clone(),
    );
    let mut moved = None;
    for (rect, sign, spoken, by) in [
        (less, "−", "Beep later", -STEP),
        (more, "+", "Beep sooner", STEP),
    ] {
        let next = now.moved(by);
        let id = Id::unique(("sound lag", spoken));
        let response = button(ui, rect, id, spoken, 6, next != now, palette);
        write(
            ui,
            rect.center(),
            Align2::CENTER_CENTER,
            sign,
            Face::Regular,
            16.0,
            palette.accent,
        );
        if response.clicked() {
            moved = Some(next);
        }
    }
    moved
}

fn name(ui: &Ui, row: Rect, name: &str, palette: &Palette) {
    let (at, align) = (row.left_center(), Align2::LEFT_CENTER);
    write_short(ui, at, align, name, row.width() * 0.7, palette.ink);
}

fn offer(ui: &Ui, row: Rect, label: &str, palette: &Palette) -> bool {
    let id = Id::unique(("sound calibration", label));
    let response = link(ui, row, id, label, palette);
    ui.ctx().accesskit_node_builder(id, |node| {
        node.set_role(egui::Role::Button);
        node.set_label(format!("{label}, sound of the TV"));
    });
    response.clicked()
}
