//! The window without a screen: for tests, and drawn in its states to image files, to look at without a
//! computer to connect to.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use color_eyre::eyre;
use egui::{Event, Id, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, Theme, Ui, pos2, vec2};
use jetkvm_desktop_client::pairing::KeyPair;
use jetkvm_desktop_offscreen::Gpu;

use super::list::{Access, Computer, Computers, NOT_REACHABLE, RowId, View};
use crate::connection::Request;
use crate::notices::{Message, Notices};
use crate::pairing::{Before, KnownBy, PairFailure, Partner, Reason, StaysLocked};
use crate::prompts;
use crate::question::{Forgetting, Gate, Password, Question, Unlocking};
use crate::side::snapshot::Absence;
use crate::side::theme::Palette;
use crate::side::{hero, preview, theme};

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

/// The user presses `key`.
pub fn press(key: Key) -> Event {
    Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    }
}

fn computer(name: &str, access: Access, reachable: bool) -> Computer {
    Computer {
        name: name.into(),
        row: RowId(name.bytes().map(u32::from).sum()),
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
        ..Computers::default()
    }
}

fn settings_file() -> PathBuf {
    let folder = std::env::home_dir().unwrap_or_default();
    folder.join(".config/jetkvm-desktop/config.toml")
}

/// Whom a question in a test is about.
pub fn partner() -> Partner {
    Partner {
        addresses: Vec::new(),
        before: Before::Nothing,
    }
}

fn another_key(by: KnownBy) -> Question {
    Question::AnotherKey {
        by,
        partner: partner(),
    }
}

/// What the start window asks, with the text typed there.
fn asked_at_the_start() -> [(&'static str, Question, &'static str); 9] {
    let mut failed = Question::pair(partner(), None);
    let text = "the computer cannot save this viewer, as its disk is full";
    failed.fail(PairFailure::Other(text.into()));
    let forget = Question::Forget {
        key: KeyPair::generate().public(),
        state: Forgetting::Asked,
    };
    [
        ("code", Question::pair(partner(), None), ""),
        ("code-typing", Question::pair(partner(), None), "48215"),
        (
            "code-connecting",
            Question::pair(partner(), None),
            "4821 5093",
        ),
        (
            "code-wrong",
            Question::pair(partner(), Some(Reason::Wrong)),
            "",
        ),
        (
            "code-none",
            Question::pair(partner(), Some(Reason::NoneShown)),
            "",
        ),
        (
            "code-no-answer",
            Question::pair(partner(), Some(Reason::NoAnswer)),
            "",
        ),
        ("code-failed", failed, ""),
        ("forget", forget, ""),
        (
            "forget-declared",
            Question::Declared {
                file: settings_file(),
            },
            "",
        ),
    ]
}

/// What the viewer asks where there is no picture yet, and what the user has typed.
fn asked_in_the_viewer() -> [(&'static str, Question, &'static str); 9] {
    let by = "laptop".to_owned();
    let password = |was_wrong| Question::of(&Request::Password { was_wrong });
    let until = Instant::now() + Duration::from_secs(40);
    [
        ("code", Question::pair(partner(), None), ""),
        (
            "code-forgotten",
            Question::pair(partner(), Some(Reason::Forgotten)),
            "",
        ),
        ("take-over", Question::TakeOver { by }, ""),
        ("computer-password", password(false), ""),
        ("computer-password-typing", password(false), "open sesame"),
        ("computer-password-wrong", password(true), ""),
        ("computer-password-wait", Question::Wait { until }, ""),
        ("another-key", another_key(KnownBy::Code), ""),
        (
            "another-key-declared",
            another_key(KnownBy::Settings {
                file: settings_file(),
            }),
            "",
        ),
    ]
}

/// Why the last password of this viewer did not open its key, with the text typed after that and whether it
/// was sent.
fn asked_before_the_start() -> [(&'static str, Option<StaysLocked>, &'static str, bool); 6] {
    let broken = "the key of this viewer in /home/you/.local/share/jetkvm-desktop/key does not work: it is \
                  damaged";
    let broken = StaysLocked::Damaged(broken.into());
    [
        ("unlock", None, "", false),
        ("unlock-typing", None, "open sesame", false),
        ("unlock-checking", None, "open sesame", true),
        ("unlock-wrong", Some(StaysLocked::NotOpened), "", false),
        ("unlock-damaged", Some(broken), "", false),
        (
            "unlock-too-much",
            Some(StaysLocked::TooMuchMemory),
            "",
            false,
        ),
    ]
}

struct Album {
    gpu: Gpu,
    directory: PathBuf,
}

fn theme_name(theme: Theme) -> &'static str {
    match theme {
        Theme::Light => "light",
        Theme::Dark => "dark",
    }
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
        let theme_name = theme_name(theme);
        let file = self.directory.join(format!("{theme_name}-{name}.png"));
        preview::draw(&self.gpu, &file, size, theme, clicks, |ui, _| show(ui))
    }
}

/// Writes the pictures of the guides, to `docs/screenshots`.
#[test]
#[ignore = "changes the pictures of the documentation"]
fn draw_the_guides() -> eyre::Result<()> {
    /// A viewer's window with little more than what it asks.
    const SMALL_VIEWER: [u16; 2] = [480, 300];

    let gpu = Gpu::new(wgpu::Features::empty())?;
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/screenshots");
    // The site and the README take the plain name for dark.
    for (theme, suffix) in [(Theme::Light, "-light"), (Theme::Dark, "")] {
        let mut code = Question::pair(partner(), None);
        let file = directory.join(format!("pairing-code{suffix}.png"));
        let [(size, _), _] = SIZES;
        preview::draw(&gpu, &file, size, theme, &[], |ui, _| {
            let palette = Palette::of(theme);
            ui.painter().rect_filled(ui.max_rect(), 0, palette.surface);
            code.show(ui.ctx(), Id::unique("question"), "office", &palette);
        })?;
        let mut unlock = Unlocking::new();
        let file = directory.join(format!("viewer-password{suffix}.png"));
        preview::draw(&gpu, &file, size, theme, &[], |ui, _| {
            let palette = Palette::of(theme);
            ui.painter().rect_filled(ui.max_rect(), 0, palette.surface);
            unlock.show(ui.ctx(), &palette);
        })?;
        let take_over = Question::TakeOver {
            by: "laptop".into(),
        };
        let password = Question::of(&Request::Password { was_wrong: false });
        for (name, mut question) in [("take-over", take_over), ("password", password)] {
            let file = directory.join(format!("{name}{suffix}.png"));
            preview::draw(&gpu, &file, SMALL_VIEWER, theme, &[], |ui, _| {
                ui.painter()
                    .rect_filled(ui.max_rect(), 0, egui::Color32::BLACK);
                question.show(
                    ui.ctx(),
                    Id::unique("question"),
                    "office",
                    &Palette::of(Theme::Dark),
                );
            })?;
        }
    }
    Ok(())
}

/// Draws what the window asks before there is a list, and in its place.
fn draw_questions(album: &Album, theme: Theme, size: [u16; 2], suffix: &str) -> eyre::Result<()> {
    for (name, refused, typed, is_sent) in asked_before_the_start() {
        let mut question = Unlocking::new();
        if let Some(why) = refused {
            question.refuse(&why);
        }
        let mut frame = 0;
        album.draw(&format!("{name}{suffix}"), theme, size, &[], |ui| {
            frame += 1;
            let event = match frame {
                5 => Some(Event::Text(typed.to_owned())),
                7 if is_sent => Some(press(Key::Enter)),
                _ => None,
            };
            ui.input_mut(|input| input.events.extend(event));
            let palette = Palette::of(theme);
            ui.painter().rect_filled(ui.max_rect(), 0, palette.surface);
            question.show(ui.ctx(), &palette);
        })?;
    }
    for (name, mut question, typed) in asked_at_the_start() {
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
            question.show(ui.ctx(), Id::unique("question"), about, &palette);
        })?;
    }
    Ok(())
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
    let broken = Computers {
        problem: Some(
            "Reading the paired computers in /home/you/.local/share/jetkvm-desktop/paired.toml failed: \
             TOML parse error at line 7, column 8."
                .into(),
        ),
        ..Computers::default()
    };
    let half_broken = Computers {
        problem: broken.problem.clone(),
        ..mixed()
    };
    let refused = View {
        typed: "https://office".into(),
        problem: Some("Leave out https://.".into()),
        ..View::default()
    };
    let recent = Computers {
        recent: Some(computer("192.0.2.90", Access::Open, true)),
        ..mixed()
    };
    let to_add = mixed().without_known();
    let nothing_to_add = Computers::default().without_known();
    let chosen = |name: &str| View {
        chosen: Some(computer(name, Access::Open, true).row),
        ..View::default()
    };
    let ambiguous = View {
        typed: "laptop".into(),
        problem: Some(
            "\"laptop\" is ambiguous: start the connection `attic`, or start the paired \
             computer `192.0.2.31`."
                .into(),
        ),
        ..View::default()
    };
    let on_second_row = [pos2(150.0, 34.0 + 1.5 * 38.0)];
    for theme in [Theme::Light, Theme::Dark] {
        for (size, suffix) in SIZES {
            for (name, view, computers, clicks) in [
                ("searching", View::default(), &searching, [].as_slice()),
                ("nothing", View::default(), &nothing, &[]),
                ("broken", View::default(), &broken, &[]),
                ("half-broken", View::default(), &half_broken, &[]),
                ("first", View::default(), &first, &[]),
                ("more", View::default(), &more, &[]),
                ("all", View::default(), &mixed(), &[]),
                ("pointed-at", View::default(), &mixed(), &on_second_row),
                ("refused", refused.clone(), &mixed(), &[]),
                ("ambiguous", ambiguous.clone(), &mixed(), &[]),
                ("left-off", chosen("laptop"), &mixed(), &[]),
                ("left-recent", chosen("192.0.2.90"), &recent, &[]),
                ("chosen-to-pair", chosen("living-room"), &mixed(), &[]),
                ("add", View::default(), &to_add, &[]),
                ("add-nothing", View::default(), &nothing_to_add, &[]),
            ] {
                let mut view = view;
                album.draw(&format!("{name}{suffix}"), theme, size, clicks, |ui| {
                    view.show(ui, computers);
                })?;
            }
            draw_questions(&album, theme, size, suffix)?;
        }
    }
    Ok(())
}

/// Writes a turn of what the window shows while it looks for computers, light and dark, as the frames of
/// 50 ms each, to `target/picker/looking`.
#[test]
#[ignore = "draws on a GPU, for a person to look at"]
fn draw_the_search() -> eyre::Result<()> {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/picker/looking");
    std::fs::create_dir_all(&directory)?;
    let gpu = Gpu::new(wgpu::Features::empty())?;
    let nothing = Computers {
        searching: true,
        ..Computers::default()
    };
    let more = Computers {
        searching: true,
        ..mixed()
    };
    let [(size, _), _] = SIZES;
    for theme in [Theme::Light, Theme::Dark] {
        for (name, computers) in [("searching", &nothing), ("more", &more)] {
            for step in 0..16_u32 {
                let mut view = View::default();
                let theme_name = theme_name(theme);
                let file = directory.join(format!("{theme_name}-{name}-{step:02}.png"));
                let frame = 120 + 3 * step;
                preview::draw_frame(&gpu, &file, size, theme, &[], frame, |ui, _| {
                    view.show(ui, computers);
                })?;
            }
        }
    }
    Ok(())
}

/// Draws what the viewer says and offers while no connection comes about.
fn draw_absences(album: &Album, theme: Theme) -> eyre::Result<()> {
    let another = "Choose Another Computer";
    let unknown =
        "Nothing called attic was found. Check the name, whether it is on, and your network.";
    for (name, headline, text, offers) in [
        (
            "viewer-taken-over",
            "Disconnected",
            "laptop took over.",
            &["Take Back", another][..],
        ),
        (
            "viewer-cancelled",
            "Disconnected",
            "laptop is connected.",
            &["Reconnect", another],
        ),
        (
            "viewer-locked",
            "Locked",
            "The computer requires a password.",
            &["Enter Password", another],
        ),
        ("viewer-unknown-name", NOT_REACHABLE, unknown, &[another]),
    ] {
        let absence = Absence {
            headline,
            text: text.into(),
        };
        album.draw(name, theme, FIRST_VIEWER, &[], |ui| {
            ui.painter()
                .rect_filled(ui.max_rect(), 0, egui::Color32::BLACK);
            prompts::absence(ui.ctx(), &absence, offers.iter().copied(), |offer| offer);
        })?;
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
        let mut paired = Notices::default();
        paired.say(Message::PAIRED, start);
        let mut not_paired = Notices::default();
        not_paired.not_paired("office", start);
        for (name, mut notices) in [("viewer-paired", paired), ("viewer-not-paired", not_paired)] {
            let mut frames = 0;
            album.draw(name, theme, VIEWER, &[], |ui| {
                let screen = Rect::from_min_size(Pos2::ZERO, VIEWER.map(f32::from).into());
                desktop.show(ui, screen);
                frames += 1;
                let now = start + std::time::Duration::from_millis(16) * frames;
                notices.paint(ui.ctx(), now, true);
            })?;
        }
        draw_absences(&album, theme)?;
        let too_many = "too many failed attempts. Try again in 40 s.";
        let refused = "the password file did not work: wrong password.";
        let unread = "reading the password in /home/you/.config/jetkvm-desktop/jetkvm-password failed: \
                      other users may read it, which `chmod 600` ends.";
        let open = |reason: Option<&str>| Gate::Open {
            reason: reason.map(Into::into),
        };
        let shut = Gate::Shut {
            reason: too_many.into(),
        };
        for (name, gate, typed) in [
            ("password", open(None), ""),
            ("password-typing", open(None), "open sesame"),
            ("password-before", open(None), "open sesame"),
            ("password-checking", open(None), "open sesame"),
            ("password-wrong", open(Some("wrong password")), ""),
            ("password-shut", shut, ""),
            ("password-file", open(Some(refused)), ""),
            ("password-unread", open(Some(unread)), ""),
        ] {
            let mut password = Password::default();
            let mut frame = 0;
            let mut sent = false;
            album.draw(&format!("viewer-{name}"), theme, FIRST_VIEWER, &[], |ui| {
                frame += 1;
                if frame == 5 {
                    let typed = Event::Text(typed.to_owned());
                    ui.input_mut(|input| input.events.push(typed));
                }
                ui.painter()
                    .rect_filled(ui.max_rect(), 0, egui::Color32::BLACK);
                if frame == 7 && name == "password-checking" {
                    ui.input_mut(|input| input.events.push(press(Key::Enter)));
                }
                let gate = if sent {
                    &Gate::Checking {
                        meanwhile: "Connecting…",
                    }
                } else {
                    &gate
                };
                let palette = Palette::of(Theme::Dark);
                sent |= password
                    .show(ui.ctx(), gate, name == "password-before", &palette)
                    .is_some();
            })?;
        }
        // The viewer is dark in either theme, as all that it says besides the picture.
        for (name, mut question, typed) in asked_in_the_viewer() {
            let mut frame = 0;
            album.draw(&format!("viewer-{name}"), theme, FIRST_VIEWER, &[], |ui| {
                frame += 1;
                if frame == 5 {
                    let typed = Event::Text(typed.to_owned());
                    ui.input_mut(|input| input.events.push(typed));
                }
                ui.painter()
                    .rect_filled(ui.max_rect(), 0, egui::Color32::BLACK);
                question.show(
                    ui.ctx(),
                    Id::unique("question"),
                    "office",
                    &Palette::of(Theme::Dark),
                );
            })?;
        }
    }
    Ok(())
}
