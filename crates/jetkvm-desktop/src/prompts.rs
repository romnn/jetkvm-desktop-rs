//! What the viewer shows besides the picture: why there is none and what helps, that the target
//! takes no input, that the microphone is on, the password prompt, and the files on their way to the
//! target.

use egui::{Align2, Color32, Id, LayerId, Order, Rect, Ui, vec2};

use jetkvm_desktop_client::guest::Progress;
use jetkvm_desktop_client::state::GuestInput;

use crate::audio::microphone::Light;
use crate::guest::Transfer;
use crate::side::snapshot::Absence;
use crate::side::theme::{Face, Palette, ink_on};

/// How close to the viewer's top edge the pointer calls for the button that opens the side
/// window, and how far away it lets go of it, in points.
const CALL: f32 = 2.0;
const LET_GO: f32 = 48.0;

/// Says why there is no picture, with the button that helps, if `remedy` names one; returns whether
/// it was clicked.
pub fn absence(context: &egui::Context, absence: &Absence, remedy: Option<&str>) -> bool {
    let palette = Palette::of(egui::Theme::Dark);
    let screen = context.content_rect();
    let mut clicked = false;
    egui::Area::new(Id::unique("absence"))
        .order(Order::Middle)
        .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
        .show(context, |ui| {
            ui.set_max_width((screen.width() - 48.0).clamp(120.0, 420.0));
            ui.vertical_centered(|ui| {
                line(ui, absence.headline, Face::Medium, 20.0, palette.ink);
                line(ui, &absence.text, Face::Regular, 13.0, palette.quiet);
                if let Some(remedy) = remedy {
                    ui.add_space(10.0);
                    let text = egui::text::LayoutJob::single_section(
                        remedy.to_owned(),
                        Face::Regular.format(13.0, palette.accent),
                    );
                    clicked = ui.add(egui::Button::new(text).frame(false)).clicked();
                }
            });
        });
    clicked
}

/// Says below the picture that the target does not take all input, and what helps; returns the
/// height that takes at the bottom edge, in points.
pub fn missing_input(context: &egui::Context, input: GuestInput) -> f32 {
    let (problem, remedy) = match input {
        GuestInput {
            keyboard: true,
            mouse: true,
        } => return 0.0,
        GuestInput { keyboard: true, .. } => (
            "The mouse does not work on this display.",
            "On Linux, OS Services cannot move it on one that is rotated.",
        ),
        GuestInput {
            keyboard: false, ..
        } => (
            "The target takes no keyboard or mouse yet.",
            "On Linux, run OS Services there with sudo and --install-linux-input-access, then \
             sign in again. On a Mac, allow it under Privacy & Security: System & App Protection \
             Override, which is Device Control and Data Access before macOS 27.3 and \
             Accessibility before macOS 27.",
        ),
    };
    let palette = Palette::of(egui::Theme::Dark);
    let screen = context.content_rect();
    let mut job = egui::text::LayoutJob::default();
    job.append(problem, 0.0, Face::Medium.format(13.0, palette.ink));
    job.append(remedy, 8.0, Face::Regular.format(13.0, palette.quiet));
    job.halign = egui::Align::Center;
    job.wrap.max_width = screen.width() - 32.0;
    let painter = context.layer_painter(egui::LayerId::background());
    let galley = painter.layout_job(job);
    let height = galley.size().y + 16.0;
    let strip = screen.with_min_y(screen.bottom() - height);
    painter.rect_filled(strip, 0.0, palette.raised);
    painter.galley(strip.center_top() + vec2(0.0, 8.0), galley, palette.ink);
    height
}

/// Says in a corner that the microphone is on, for as long as it may record.
pub fn microphone(context: &egui::Context, light: Light) {
    let Some(text) = light.text() else {
        return;
    };
    let fill = Palette::of(egui::Theme::Dark).trouble;
    let ink = ink_on(fill);
    let layer = LayerId::new(Order::Foreground, Id::unique("microphone"));
    let painter = context.layer_painter(layer);
    let format = Face::Medium.format(13.0, ink);
    let galley = painter.layout_job(egui::text::LayoutJob::single_section(text.into(), format));
    let corner = context.content_rect().left_top() + vec2(8.0, 8.0);
    let label = Rect::from_min_size(corner, galley.size() + vec2(20.0, 10.0));
    painter.rect_filled(label, 8.0, fill);
    painter.galley(corner + vec2(10.0, 5.0), galley, ink);
}

fn line(ui: &mut Ui, text: &str, face: Face, size: f32, color: Color32) {
    let mut job = egui::text::LayoutJob::single_section(text.to_owned(), face.format(size, color));
    job.halign = egui::Align::Center;
    job.wrap.max_width = ui.available_width();
    ui.add(egui::Label::new(job).selectable(false));
}

/// Offers to open the side window again while the pointer is at the viewer's top edge, where
/// the platform has no menu bar for it; `offered` keeps whether the button shows.
///
/// Returns whether it was clicked.
pub fn side_window_button(context: &egui::Context, offered: &mut bool) -> bool {
    let height = context.input(|input| input.pointer.latest_pos().map(|position| position.y));
    *offered = height.is_some_and(|y| y <= if *offered { LET_GO } else { CALL });
    if !*offered {
        return false;
    }
    let palette = Palette::of(egui::Theme::Dark);
    egui::Area::new(Id::unique("side window button"))
        .order(Order::Foreground)
        .anchor(Align2::CENTER_TOP, vec2(0.0, 8.0))
        .show(context, |ui| {
            let text = egui::text::LayoutJob::single_section(
                "Statistics".to_owned(),
                Face::Regular.format(13.0, palette.ink),
            );
            ui.add_sized(
                vec2(96.0, 28.0),
                egui::Button::new(text)
                    .fill(palette.raised)
                    .corner_radius(8),
            )
            .clicked()
        })
        .inner
}

/// What the user does with the prompt for the password.
pub enum LogIn {
    With(String),
    Cancel,
}

/// Asks for the device's password in a window of its own, and returns what the user did.
///
/// While the device refuses logins, `enabled` is false and only `reason` explains why.
/// Where the prompt covers a picture, it is `optional`, and the user can cancel it.
pub fn password(
    context: &egui::Context,
    reason: Option<&str>,
    enabled: bool,
    optional: bool,
    password: &mut String,
) -> Option<LogIn> {
    let mut done = None;
    egui::Window::new("Password")
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .show(context, |ui| {
            ui.label("The JetKVM requires a password.");
            if let Some(reason) = reason {
                ui.colored_label(ui.visuals().warn_fg_color, reason);
            }
            let field = egui::TextEdit::singleline(password)
                .password(true)
                .hint_text("password");
            let field = ui.add_enabled(enabled, field);
            let entered =
                field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            ui.horizontal(|ui| {
                let log_in = ui.add_enabled(enabled, egui::Button::new("Log in"));
                if (entered || log_in.clicked()) && !password.is_empty() {
                    done = Some(LogIn::With(std::mem::take(password)));
                }
                if optional && ui.button("Cancel").clicked() {
                    password.clear();
                    done = Some(LogIn::Cancel);
                }
            });
            if done.is_some() {
                // The field's undo history holds what was typed, in plain text.
                ui.data_mut(|data| data.remove::<egui::text_edit::TextEditState>(field.id));
            } else if ui.memory(|memory| memory.focused().is_none()) {
                field.request_focus();
            }
        });
    done
}

/// Shows the dropped files while any exist; returns whether the user cleared the finished ones.
pub fn files(context: &egui::Context, transfers: &[Transfer]) -> bool {
    if transfers.is_empty() {
        return false;
    }
    let mut clear = false;
    egui::Window::new("Files")
        .resizable(false)
        .anchor(egui::Align2::LEFT_BOTTOM, [8.0, -8.0])
        .show(context, |ui| {
            for transfer in transfers {
                match &transfer.outcome {
                    None => {
                        let Progress { sent, size } = transfer.progress;
                        #[expect(
                            clippy::cast_precision_loss,
                            reason = "a progress bar needs no exact byte counts"
                        )]
                        let progress = sent as f32 / size.max(1) as f32;
                        ui.add(egui::ProgressBar::new(progress).text(transfer.name.as_str()));
                    }
                    Some(Ok(path)) => {
                        ui.label(format!("{} saved to {path}", transfer.name));
                    }
                    Some(Err(reason)) => {
                        ui.label(format!("{} failed: {reason}", transfer.name));
                    }
                }
            }
            let finished = transfers.iter().any(|transfer| transfer.outcome.is_some());
            if finished && ui.button("Clear").clicked() {
                clear = true;
            }
        });
    clear
}
