//! The window without a screen: for tests, and drawn in its states to image files, to look at without a
//! computer to connect to.

use std::path::{Path, PathBuf};
use std::time::Instant;

use color_eyre::eyre;
use egui::{Event, Modifiers, PointerButton, Pos2, RawInput, Rect, Theme, Ui, pos2, vec2};
use jetkvm_desktop_offscreen::Gpu;

use super::list::{Access, Computer, Computers, View};
use super::question::{Origin, Pairing, Question, Reason};
use crate::notices::Message;
use crate::side::snapshot::Absence;
use crate::side::theme::Palette;
use crate::side::{hero, preview, theme};
use crate::{notices, prompts};

/// The window's sizes in points, and what stands for them in a file's name.
const SIZES: [([u16; 2], &str); 2] = [([340, 480], ""), ([300, 340], "-small")];

/// The size of the viewer around a picture, and the one that it opens with.
const VIEWER: [u16; 2] = [960, 540];
const FIRST_VIEWER: [u16; 2] = [800, 600];

/// The window from one frame to the next, in its first size.
pub struct Pages {
    context: egui::Context,
}

impl Pages {
    pub fn new() -> Self {
        let context = egui::Context::default();
        theme::dress(&context);
        Self { context }
    }

    /// Returns what `show` returned in a frame with these `events`.
    pub fn show<T>(
        &self,
        events: Vec<Event>,
        mut show: impl FnMut(&mut Ui) -> Option<T>,
    ) -> Option<T> {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(340.0, 480.0))),
            events,
            ..RawInput::default()
        };
        let mut shown = None;
        // egui may call it more than once for a frame.
        let mut output = self.context.run_ui(input, |ui| {
            let again = show(ui);
            shown = again.or(shown.take());
        });
        output.textures_delta.clear();
        shown
    }

    /// Returns what `show` returned as the user clicked at `position`.
    pub fn click<T>(
        &self,
        position: Pos2,
        mut show: impl FnMut(&mut Ui) -> Option<T>,
    ) -> Option<T> {
        let event = |pressed| Event::PointerButton {
            pos: position,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        self.show(vec![Event::PointerMoved(position)], &mut show);
        self.show(vec![event(true), event(false)], show)
    }
}

fn computer(name: &str, access: Access, reachable: bool) -> Computer {
    Computer {
        name: name.into(),
        target: name.into(),
        access,
        reachable,
    }
}

/// Computers of each kind, one of which is off.
fn mixed() -> Computers {
    Computers {
        saved: vec![
            computer("office", Access::Known, true),
            computer("laptop", Access::Known, false),
            computer("studio", Access::Open, true),
        ],
        found: vec![
            computer("living-room", Access::Unknown, true),
            computer("192.0.2.77", Access::JetKvm, true),
        ],
        searching: false,
    }
}

/// The states of the questions about a computer, with the text typed in each.
fn questions() -> Vec<(&'static str, Question, &'static str)> {
    let again = |reason| {
        let mut pairing = Pairing::new();
        pairing.ask_again(reason);
        Question::Pair(pairing)
    };
    let settings = || Origin::Settings {
        file: "~/.config/jetkvm-desktop/config.toml".into(),
    };
    let pair = || Question::Pair(Pairing::new());
    vec![
        ("code", pair(), ""),
        ("code-typing", pair(), "48215"),
        ("code-connecting", pair(), "4821 5093"),
        ("code-forgotten", again(Reason::Forgotten), ""),
        ("code-wrong", again(Reason::Wrong), ""),
        ("code-none", again(Reason::NoneShown), ""),
        (
            "take-over",
            Question::TakeOver {
                by: "laptop".into(),
            },
            "",
        ),
        ("another-key", Question::AnotherKey(Origin::Code), ""),
        ("another-key-declared", Question::AnotherKey(settings()), ""),
        ("forget", Question::Forget(Origin::Code), ""),
        ("forget-declared", Question::Forget(settings()), ""),
    ]
}

struct Album {
    gpu: Gpu,
    directory: PathBuf,
}

impl Album {
    fn draw(
        &self,
        name: &str,
        theme: Theme,
        size: [u16; 2],
        clicks: &[Pos2],
        mut show: impl FnMut(&mut Ui),
    ) -> eyre::Result<()> {
        let theme_name = match theme {
            Theme::Light => "light",
            Theme::Dark => "dark",
        };
        let file = self.directory.join(format!("{theme_name}-{name}.png"));
        preview::draw(&self.gpu, &file, size, theme, clicks, |ui, _| show(ui))
    }
}

/// Writes the window's states, light and dark, in its first and its least size, to `target/picker`.
#[test]
#[ignore = "draws on a GPU, for a person to look at"]
fn draw_the_picker() -> eyre::Result<()> {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/picker");
    std::fs::create_dir_all(&directory)?;
    let album = Album {
        gpu: Gpu::new(wgpu::Features::empty())?,
        directory,
    };
    let nothing = Computers::default();
    let searching = Computers {
        searching: true,
        ..Computers::default()
    };
    let first = Computers {
        found: vec![computer("office", Access::Unknown, true)],
        ..Computers::default()
    };
    let more = Computers {
        searching: true,
        ..mixed()
    };
    let mut refused = View::default();
    refused.typed = "https://office".into();
    refused.problem = Some("Leave out https://.".into());
    let on_second_row = [pos2(150.0, 34.0 + 1.5 * 38.0)];
    for theme in [Theme::Light, Theme::Dark] {
        for (size, suffix) in SIZES {
            for (name, view, computers, clicks) in [
                ("searching", View::default(), &searching, [].as_slice()),
                ("nothing", View::default(), &nothing, &[]),
                ("first", View::default(), &first, &[]),
                ("more", View::default(), &more, &[]),
                ("all", View::default(), &mixed(), &[]),
                ("pointed-at", View::default(), &mixed(), &on_second_row),
                ("refused", refused.clone(), &mixed(), &[]),
            ] {
                let mut view = view;
                album.draw(&format!("{name}{suffix}"), theme, size, clicks, |ui| {
                    view.show(ui, computers);
                })?;
            }
            for (name, mut question, typed) in questions() {
                let mut frame = 0;
                album.draw(&format!("{name}{suffix}"), theme, size, &[], |ui| {
                    frame += 1;
                    // The field has the keyboard by then.
                    if frame == 5 {
                        let typed = Event::Text(typed.to_owned());
                        ui.input_mut(|input| input.events.push(typed));
                    }
                    let about = match name {
                        "forget" | "forget-declared" => "laptop",
                        _ => "office",
                    };
                    let palette = Palette::of(theme);
                    ui.painter().rect_filled(ui.max_rect(), 0, palette.surface);
                    question.show(ui.ctx(), about, &palette);
                })?;
            }
        }
    }
    Ok(())
}

/// Writes what the viewer shows as the first picture after a pairing comes, once another one has taken
/// its place, and where it asks something itself, to `target/picker`.
#[test]
#[ignore = "draws on a GPU, for a person to look at"]
fn draw_the_picker_in_the_viewer() -> eyre::Result<()> {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/picker");
    std::fs::create_dir_all(&directory)?;
    let album = Album {
        gpu: Gpu::new(wgpu::Features::empty())?,
        directory,
    };
    let desktops = [(Theme::Light, hero::LIGHT), (Theme::Dark, hero::DARK)];
    for (theme, desktop) in desktops {
        let start = Instant::now();
        let mut notices = notices::Notices::default();
        notices.say(Message::PAIRED, start);
        let mut frames = 0;
        album.draw("viewer-paired", theme, VIEWER, &[], |ui| {
            let screen = Rect::from_min_size(Pos2::ZERO, VIEWER.map(f32::from).into());
            desktop.show(ui, screen);
            frames += 1;
            let now = start + std::time::Duration::from_millis(16) * frames;
            notices.paint(ui.ctx(), now, true);
        })?;
        for (name, size, text, remedy) in [
            (
                "viewer-taken-over",
                VIEWER,
                "laptop took over.",
                "Take Back",
            ),
            (
                "viewer-cancelled",
                FIRST_VIEWER,
                "laptop is connected to office.",
                "Reconnect",
            ),
        ] {
            let absence = Absence {
                headline: "Disconnected",
                text: text.into(),
            };
            album.draw(name, theme, size, &[], |ui| {
                ui.painter()
                    .rect_filled(ui.max_rect(), 0, egui::Color32::BLACK);
                prompts::absence(ui.ctx(), &absence, Some(remedy));
            })?;
        }
        // The viewer is dark in either theme, as all that it says besides the picture.
        for (name, mut question, _) in questions() {
            if !["code", "take-over", "another-key"].contains(&name) {
                continue;
            }
            album.draw(&format!("viewer-{name}"), theme, FIRST_VIEWER, &[], |ui| {
                ui.painter()
                    .rect_filled(ui.max_rect(), 0, egui::Color32::BLACK);
                question.show(ui.ctx(), "office", &Palette::of(Theme::Dark));
            })?;
        }
    }
    Ok(())
}
